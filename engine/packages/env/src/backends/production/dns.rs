//! Wraps `tokio::net::lookup_host` (`libc::getaddrinfo`) behind a short-lived, single-flight
//! `moka` cache for outbound HTTP and WebSocket connections, preventing reconnect storms from
//! saturating Tokio's blocking thread pool.
//!
//! Wrapping the host's native OS resolver instead of adopting an independent DNS stack such as
//! `hickory-resolver` preserves `/etc/resolv.conf` reloading, `nsswitch.conf`, `/etc/hosts`, and
//! custom split-DNS parity across Kubernetes and self-hosted environments, while adding
//! in-process positive and negative caching, single-flight coalescing, and bounded blocking-pool
//! concurrency. Because resolution goes through C (`libc::getaddrinfo`), whose `addrinfo` result
//! does not expose DNS record TTLs, we cannot honor upstream record TTLs and instead expire
//! entries using the configured fixed TTLs (`runtime.dns.cache_ttl_ms` and
//! `runtime.dns.negative_cache_ttl_ms`).

use anyhow::Result;
use moka::future::Cache;
use rivet_metrics::GaugeGuardExt;
use std::{
	borrow::Cow,
	future::Future,
	net::{IpAddr, SocketAddr},
	pin::Pin,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	time::Duration,
};
use tokio::sync::Semaphore;

/// Default TTL for cached DNS responses. Matches Kubernetes headless service endpoint churn while
/// collapsing reconnect storms to one lookup per host per 5-second window.
pub const DEFAULT_DNS_CACHE_TTL: Duration = Duration::from_secs(5);

/// Default TTL for negatively cached DNS lookup failures (such as NXDOMAIN or empty responses),
/// preventing invalid-hostname bursts from repeatedly hitting the system resolver.
pub const DEFAULT_DNS_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(1);

/// Default maximum distinct hostnames retained in one client's DNS cache.
pub const DEFAULT_DNS_CACHE_CAPACITY: u64 = 1_024;

/// Default maximum concurrent uncached host resolutions per client, bounding blocking-pool
/// pressure even when many distinct hostnames are resolved at once.
pub const DEFAULT_MAX_CONCURRENT_DNS_LOOKUPS: usize = 64;

/// Runtime configuration for [`CachedDnsResolver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DnsCacheConfig {
	pub ttl: Duration,
	pub negative_ttl: Duration,
	pub capacity: u64,
	pub max_concurrent_lookups: usize,
}

impl Default for DnsCacheConfig {
	fn default() -> Self {
		Self {
			ttl: DEFAULT_DNS_CACHE_TTL,
			negative_ttl: DEFAULT_DNS_NEGATIVE_CACHE_TTL,
			capacity: DEFAULT_DNS_CACHE_CAPACITY,
			max_concurrent_lookups: DEFAULT_MAX_CONCURRENT_DNS_LOOKUPS,
		}
	}
}

lazy_static::lazy_static! {
	static ref EXTERNAL_DNS_LOOKUPS_TOTAL: rivet_metrics::prometheus::IntCounterVec =
		rivet_metrics::prometheus::register_int_counter_vec_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"external_dns_lookups_total",
				"External HTTP and WebSocket DNS resolutions by outcome: cache_hit, negative_cache_hit, resolved, error, or literal.",
			),
			&["result"],
			*rivet_metrics::REGISTRY
		)
		.unwrap();
	static ref EXTERNAL_DNS_LOOKUP_DURATION_SECONDS: rivet_metrics::prometheus::Histogram =
		rivet_metrics::prometheus::register_histogram_with_registry!(
			rivet_metrics::prometheus::HistogramOpts::new(
				"external_dns_lookup_duration_seconds",
				"Duration of uncached external DNS lookups executed on cache misses.",
			)
			.buckets(rivet_metrics::BUCKETS.to_vec()),
			*rivet_metrics::REGISTRY
		)
		.unwrap();
	static ref EXTERNAL_DNS_IN_FLIGHT: rivet_metrics::prometheus::IntGauge =
		rivet_metrics::prometheus::register_int_gauge_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"external_dns_in_flight",
				"Uncached external DNS lookups currently executing.",
			),
			*rivet_metrics::REGISTRY
		)
		.unwrap();
	static ref EXTERNAL_DNS_CACHE_ENTRIES: rivet_metrics::prometheus::IntGauge =
		rivet_metrics::prometheus::register_int_gauge_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"external_dns_cache_entries",
				"Cached hostname entries held in the external DNS resolver cache.",
			),
			*rivet_metrics::REGISTRY
		)
		.unwrap();
}

type LookupFuture = Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>>;
type LookupFn = Arc<dyn Fn(String) -> LookupFuture + Send + Sync>;

enum CachedOutcome {
	Resolved(Arc<[IpAddr]>),
	Failed {
		kind: std::io::ErrorKind,
		message: String,
	},
}

impl CachedOutcome {
	fn to_io_result(&self) -> std::io::Result<Arc<[IpAddr]>> {
		match self {
			Self::Resolved(ips) => Ok(ips.clone()),
			Self::Failed { kind, message } => Err(std::io::Error::new(*kind, message.clone())),
		}
	}

	fn hit_label(&self) -> &'static str {
		match self {
			Self::Resolved(_) => "cache_hit",
			Self::Failed { .. } => "negative_cache_hit",
		}
	}
}

struct CachedEntry {
	outcome: CachedOutcome,
	_metric: rivet_metrics::IntGaugeGuard,
}

struct DnsCacheExpiry {
	positive_ttl: Duration,
	negative_ttl: Duration,
}

#[allow(
	clippy::disallowed_types,
	reason = "moka::Expiry trait signature requires std::time::Instant"
)]
impl moka::Expiry<String, Arc<CachedEntry>> for DnsCacheExpiry {
	fn expire_after_create(
		&self,
		_key: &String,
		value: &Arc<CachedEntry>,
		_current_time: std::time::Instant,
	) -> Option<Duration> {
		match &value.outcome {
			CachedOutcome::Resolved(_) => Some(self.positive_ttl),
			CachedOutcome::Failed { .. } => Some(self.negative_ttl),
		}
	}
}

struct DnsResolverInner {
	cache: Cache<String, Arc<CachedEntry>>,
	negative_ttl: Duration,
	in_flight_limit: Arc<Semaphore>,
	rotation: AtomicUsize,
	lookup: LookupFn,
}

/// Zero-allocation rotating iterator over cached IP addresses.
pub(crate) struct RotatedIps {
	ips: Arc<[IpAddr]>,
	start: usize,
	emitted: usize,
}

impl RotatedIps {
	fn new(ips: Arc<[IpAddr]>, offset: usize) -> Self {
		let start = if ips.len() > 1 { offset % ips.len() } else { 0 };
		Self {
			ips,
			start,
			emitted: 0,
		}
	}
}

impl Iterator for RotatedIps {
	type Item = IpAddr;

	fn next(&mut self) -> Option<Self::Item> {
		let len = self.ips.len();
		if self.emitted >= len {
			return None;
		}
		let index = (self.start + self.emitted) % len;
		self.emitted += 1;
		Some(self.ips[index])
	}

	fn size_hint(&self) -> (usize, Option<usize>) {
		let remaining = self.ips.len() - self.emitted;
		(remaining, Some(remaining))
	}
}

impl ExactSizeIterator for RotatedIps {}

struct RotatedSocketAddrs(RotatedIps);

impl Iterator for RotatedSocketAddrs {
	type Item = SocketAddr;

	fn next(&mut self) -> Option<Self::Item> {
		self.0.next().map(|ip| SocketAddr::new(ip, 0))
	}

	fn size_hint(&self) -> (usize, Option<usize>) {
		self.0.size_hint()
	}
}

/// Short-lived, single-flight DNS cache shared by HTTP and WebSocket connections on one
/// [`super::external_http::ExternalReqwestClient`].
#[derive(Clone)]
pub(crate) struct CachedDnsResolver {
	inner: Arc<DnsResolverInner>,
}

impl CachedDnsResolver {
	pub(crate) fn with_config(config: DnsCacheConfig) -> Self {
		Self::with_config_and_lookup(config, Arc::new(system_lookup))
	}

	pub(crate) fn with_config_and_lookup(config: DnsCacheConfig, lookup: LookupFn) -> Self {
		let cache = Cache::builder()
			.max_capacity(config.capacity.max(1))
			.expire_after(DnsCacheExpiry {
				positive_ttl: config.ttl,
				negative_ttl: config.negative_ttl,
			})
			.build();
		Self {
			inner: Arc::new(DnsResolverInner {
				cache,
				negative_ttl: config.negative_ttl,
				in_flight_limit: Arc::new(Semaphore::new(config.max_concurrent_lookups.max(1))),
				rotation: AtomicUsize::new(0),
				lookup,
			}),
		}
	}

	/// Resolves `host` to a zero-allocation rotating iterator over IP addresses, bypassing the
	/// cache for IP literals and coalescing concurrent misses per hostname. Multi-IP answers
	/// rotate across calls so outbound sockets spread across headless endpoints.
	pub(crate) async fn resolve_ips_rotated(&self, host: &str) -> Result<RotatedIps> {
		let ips = resolve_cached(&self.inner, host)
			.await
			.map_err(|error| anyhow::anyhow!("DNS lookup failed for {host}: {error}"))?;
		let offset = if ips.len() > 1 {
			self.inner.rotation.fetch_add(1, Ordering::Relaxed)
		} else {
			0
		};
		Ok(RotatedIps::new(ips, offset))
	}

	/// Resolves `host` to an owned `Vec<IpAddr>` in rotated order.
	pub(crate) async fn resolve_ips(&self, host: &str) -> Result<Vec<IpAddr>> {
		Ok(self.resolve_ips_rotated(host).await?.collect())
	}
}

fn normalized_host(trimmed: &str) -> Cow<'_, str> {
	if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
		Cow::Owned(trimmed.to_ascii_lowercase())
	} else {
		Cow::Borrowed(trimmed)
	}
}

#[allow(
	clippy::disallowed_methods,
	reason = "production DNS adapter detaches single-flight cache misses from caller cancellation"
)]
async fn resolve_cached(
	inner: &Arc<DnsResolverInner>,
	host: &str,
) -> std::io::Result<Arc<[IpAddr]>> {
	let trimmed = host.trim_matches(|ch| ch == '[' || ch == ']');
	if let Ok(ip) = trimmed.parse::<IpAddr>() {
		EXTERNAL_DNS_LOOKUPS_TOTAL
			.with_label_values(&["literal"])
			.inc();
		return Ok(Arc::from([ip]));
	}
	let key = normalized_host(trimmed);
	if let Some(entry) = inner.cache.get(key.as_ref()).await {
		EXTERNAL_DNS_LOOKUPS_TOTAL
			.with_label_values(&[entry.outcome.hit_label()])
			.inc();
		return entry.outcome.to_io_result();
	}
	let inner = inner.clone();
	let owned_key = key.into_owned();
	let missed = Arc::new(AtomicBool::new(false));
	let missed_flag = missed.clone();
	// Run single-flight population on a detached task so caller cancellation neither aborts
	// moka's initializer (avoiding moka's 200-retry panic) nor releases the concurrency permit
	// while `getaddrinfo` is still running on Tokio's blocking pool.
	let entry = tokio::spawn(async move {
		let limit = inner.in_flight_limit.clone();
		let lookup = inner.lookup.clone();
		let negative_ttl = inner.negative_ttl;
		inner
			.cache
			.try_get_with(owned_key.clone(), async move {
				missed_flag.store(true, Ordering::Release);
				let _permit = limit
					.acquire_owned()
					.await
					.map_err(|_| std::io::Error::other("DNS resolver closed"))?;
				let _in_flight = EXTERNAL_DNS_IN_FLIGHT.inc_guard();
				#[allow(clippy::disallowed_methods, reason = "metrics use real time")]
				let started = std::time::Instant::now();
				let resolved = lookup(owned_key).await;
				EXTERNAL_DNS_LOOKUP_DURATION_SECONDS.observe(started.elapsed().as_secs_f64());
				let error = match resolved {
					Ok(addrs) if !addrs.is_empty() => {
						EXTERNAL_DNS_LOOKUPS_TOTAL
							.with_label_values(&["resolved"])
							.inc();
						return Ok::<Arc<CachedEntry>, std::io::Error>(Arc::new(CachedEntry {
							outcome: CachedOutcome::Resolved(Arc::from(addrs)),
							_metric: EXTERNAL_DNS_CACHE_ENTRIES.inc_guard(),
						}));
					}
					Ok(_) => {
						EXTERNAL_DNS_LOOKUPS_TOTAL
							.with_label_values(&["error"])
							.inc();
						std::io::Error::new(
							std::io::ErrorKind::AddrNotAvailable,
							"DNS lookup returned no addresses",
						)
					}
					Err(error) => {
						EXTERNAL_DNS_LOOKUPS_TOTAL
							.with_label_values(&["error"])
							.inc();
						error
					}
				};
				if !negative_ttl.is_zero() {
					return Ok(Arc::new(CachedEntry {
						outcome: CachedOutcome::Failed {
							kind: error.kind(),
							message: error.to_string(),
						},
						_metric: EXTERNAL_DNS_CACHE_ENTRIES.inc_guard(),
					}));
				}
				Err(error)
			})
			.await
			.map_err(|error| std::io::Error::new(error.kind(), error.to_string()))
	})
	.await
	.map_err(|error| std::io::Error::other(format!("DNS lookup task failed: {error}")))??;
	if !missed.load(Ordering::Acquire) {
		EXTERNAL_DNS_LOOKUPS_TOTAL
			.with_label_values(&[entry.outcome.hit_label()])
			.inc();
	}
	entry.outcome.to_io_result()
}

/// Deduplicates and interleaves IPv4 and IPv6 addresses (RFC 8305 section 4), preserving the OS's
/// first-choice family so dual-stack rotation always pairs IPv6 and IPv4 candidates consecutively.
fn interleave_ip_families(addrs: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
	let mut first_family = Vec::new();
	let mut second_family = Vec::new();
	let mut first_is_v6 = None;
	for ip in addrs {
		let is_v6 = ip.is_ipv6();
		let first = *first_is_v6.get_or_insert(is_v6);
		let bucket = if is_v6 == first {
			&mut first_family
		} else {
			&mut second_family
		};
		if !bucket.contains(&ip) {
			bucket.push(ip);
		}
	}
	if second_family.is_empty() {
		return first_family;
	}
	let mut interleaved = Vec::with_capacity(first_family.len() + second_family.len());
	let mut a = first_family.into_iter();
	let mut b = second_family.into_iter();
	loop {
		match (a.next(), b.next()) {
			(Some(x), Some(y)) => {
				interleaved.push(x);
				interleaved.push(y);
			}
			(Some(x), None) => {
				interleaved.push(x);
				interleaved.extend(a);
				break;
			}
			(None, Some(y)) => {
				interleaved.push(y);
				interleaved.extend(b);
				break;
			}
			(None, None) => break,
		}
	}
	interleaved
}

#[allow(
	clippy::disallowed_methods,
	reason = "production DNS adapter delegates cache misses to system lookup_host"
)]
fn system_lookup(host: String) -> LookupFuture {
	Box::pin(async move {
		let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
		Ok(interleave_ip_families(addrs.map(|addr| addr.ip())))
	})
}

impl reqwest::dns::Resolve for CachedDnsResolver {
	fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
		let inner = self.inner.clone();
		Box::pin(async move {
			let ips = resolve_cached(&inner, name.as_str())
				.await
				.map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?;
			let offset = if ips.len() > 1 {
				inner.rotation.fetch_add(1, Ordering::Relaxed)
			} else {
				0
			};
			let addrs: reqwest::dns::Addrs =
				Box::new(RotatedSocketAddrs(RotatedIps::new(ips, offset)));
			Ok(addrs)
		})
	}
}
