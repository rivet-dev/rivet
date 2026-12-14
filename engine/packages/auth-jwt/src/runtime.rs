//! Explicitly owned singleton lifecycle and the per-process signing/verifying cache.
use crate::key_ring_machine::{
	KeyRingStateMachine, event::Event, executor::RingExecutor, state::State, types::Settings,
};
use crate::store::SigningKeyRingKey;
use crate::*;
use anyhow::{Context, Result, ensure};
use arc_swap::ArcSwapOption;
use object_store::{GetOptions, ObjectStore};
use rivet_config::Config;
use rivet_env::Env;
use rivet_keys::keys::KeyAddress;
use rivet_singleton_coordinator::authority::Authority;
use rivet_state_machine_ephemeral::Runner;
use std::sync::Arc;
use tokio::sync::Mutex;

pub fn policy(config: &Config) -> Result<RotationPolicy> {
	let jwt = &config.auth_required()?.jwt;
	Ok(RotationPolicy {
		rotation_interval_ms: jwt.key_rotation_interval().as_millis().try_into()?,
		publish_lead_ms: jwt.key_publish_lead().as_millis().try_into()?,
		max_signing_lifetime_ms: jwt.key_max_signing_lifetime().as_millis().try_into()?,
		max_token_ttl_ms: jwt.max_duration().as_millis().try_into()?,
		clock_skew_ms: (PROTOCOL_CLOCK_SKEW * 1000) as i64,
	})
}
/// Own and join the key-ring runner inside the existing coordinator tenure.
/// Only the configured leader datacenter mutates the cluster-wide ring.
pub async fn run(
	env: Arc<dyn Env>,
	store: Arc<dyn ObjectStore>,
	config: Config,
	authority: Authority,
	stop: tokio_util::sync::CancellationToken,
	pubsub: universalpubsub::PubSub,
) -> Result<()> {
	if !config.auth_required()?.jwt.enabled() || !config.is_leader() {
		rivet_env::select_biased!("JWT stop", _ = stop.cancelled() => {}, _ = authority.revoked() => {},);
		return Ok(());
	}
	let state = State::new(Settings {
		epoch: authority.tenure().coordinator_generation,
		datacenter_id: config.dc_label(),
		issuer: rivet_config::config::auth::derive_issuer(&config)?,
		audience: config.auth_required()?.jwt.audience().into(),
		policy: policy(&config)?,
	})?;
	let tasks = env.task_scope();
	let replies = Arc::new(crate::rotation::Replies::default());
	let executor_replies = replies.clone();
	let mut executor = None;
	let mut runner = Runner::<KeyRingStateMachine>::spawn_with_executor(env, state, |snapshot| {
		let created = Arc::new(RingExecutor {
			store,
			authority: authority.clone(),
			snapshot,
			tasks,
			active: parking_lot::Mutex::new(None),
			replies: executor_replies,
		});
		executor = Some(created.clone());
		created
	});
	let executor = executor.expect("executor constructed synchronously");
	let transport = crate::rotation::serve(
		pubsub,
		authority.clone(),
		runner.inbox.clone(),
		replies.clone(),
		config.clone(),
	);
	let cancelled = async {
		rivet_env::select_biased!("JWT authority revocation precedes shutdown",
			_ = authority.revoked() => (),
			_ = stop.cancelled() => (),
		)
	};
	let result = rivet_env::select_biased!("JWT tenure stops before further maintenance",
		_ = cancelled => Ok(()),
		_ = runner.snapshot.wait_for(|view| view.stopped) => Ok(()),
		result = transport => result,
	);
	let _ = runner.inbox.send(Event::StopRequest).await;
	let _ = runner.snapshot.wait_for(|view| view.stopped).await;
	replies.close();
	executor.shutdown().await;
	drop(runner.inbox);
	runner.stopped.await.context("JWT key-ring runner failed")?;
	result
}

/// A successful read of the key ring. Immutable once published; a refresh publishes a new one.
struct Snapshot {
	ring: Arc<SigningKeyRing>,
	etag: String,
	read_boot_ms: u64,
	refresh_boot_ms: u64,
}

/// Bookkeeping for object-store reads, only touched by the caller holding the refresh lock.
#[derive(Default)]
struct RefreshState {
	last_attempt_boot_ms: Option<u64>,
	last_unknown_boot_ms: Option<u64>,
}

/// Shared by EngineContext clones. Construction performs no I/O or task spawning.
///
/// Verification reads the published snapshot without locking. Object-store reads run under the
/// refresh lock so concurrent misses coalesce. A refresh that comes due while the snapshot is
/// still within its lease is done by the one caller that wins the lock, and every other caller
/// keeps verifying against the current snapshot meanwhile. Only a cold or expired snapshot, or a
/// token naming an unknown kid, makes a caller wait for the read.
pub struct Cache {
	env: Arc<dyn Env>,
	store: Arc<dyn ObjectStore>,
	config: Config,
	snapshot: ArcSwapOption<Snapshot>,
	refresh: Mutex<RefreshState>,
}

impl Cache {
	pub fn new(env: Arc<dyn Env>, store: Arc<dyn ObjectStore>, config: Config) -> Self {
		Self {
			env,
			store,
			config,
			snapshot: ArcSwapOption::empty(),
			refresh: Mutex::new(RefreshState::default()),
		}
	}

	/// The key ring to sign with (`signing`) or to verify a token naming `kid` with. Fails closed
	/// when no successful read lies within the lease.
	async fn ring(&self, signing: bool, kid: Option<KeyId>) -> Result<Arc<SigningKeyRing>> {
		let jwt = &self.config.auth_required()?.jwt;
		ensure!(jwt.enabled(), "JWT authentication disabled");
		let max_age = lease_ms(&self.config, signing)?;

		// Fast path: a snapshot within its lease that knows the kid needs no lock.
		let now = self.env.clock().observe()?;
		let current = self.snapshot.load_full();
		let usable = current
			.as_ref()
			.filter(|snapshot| now.boot_ms.saturating_sub(snapshot.read_boot_ms) < max_age);
		if let Some(snapshot) = usable {
			let kid_known = kid.is_none_or(|kid| has_kid(&snapshot.ring, kid));
			if kid_known {
				let refresh_due = !signing && now.boot_ms >= snapshot.refresh_boot_ms;
				if refresh_due {
					// Another caller already refreshing means this one serves the current ring.
					if let Ok(mut state) = self.refresh.try_lock() {
						self.refresh_locked(&mut state, signing, kid).await?;
					}
				}
				return self.leased_ring(max_age);
			}
		}

		// Cold, expired, or an unknown kid: wait for a read, coalesced with any in flight.
		let mut state = self.refresh.lock().await;
		self.refresh_locked(&mut state, signing, kid).await?;
		drop(state);
		self.leased_ring(max_age)
	}

	/// Reads the ring from the object store if the latest snapshot calls for it, and publishes
	/// the result. Callers hold the refresh lock, so the snapshot only changes here.
	///
	/// A failed read is an error only when signing or when there is no snapshot at all;
	/// otherwise the old snapshot keeps serving until its lease ends. Neither a failed read nor
	/// an unknown-kid read renews the lease.
	async fn refresh_locked(
		&self,
		state: &mut RefreshState,
		signing: bool,
		kid: Option<KeyId>,
	) -> Result<()> {
		let jwt = &self.config.auth_required()?.jwt;
		let max_age = lease_ms(&self.config, signing)?;
		let cooldown = jwt.unknown_kid_refresh_cooldown().as_millis() as u64;
		let now = self.env.clock().observe()?;
		let current = self.snapshot.load_full();

		// Re-check under the lock: a caller ahead of this one may have refreshed already.
		let unknown = kid.is_some_and(|kid| {
			current
				.as_ref()
				.is_some_and(|snapshot| !has_kid(&snapshot.ring, kid))
		});
		let unknown_due = unknown
			&& state
				.last_unknown_boot_ms
				.is_none_or(|last| now.boot_ms.saturating_sub(last) >= cooldown);
		let expired = current
			.as_ref()
			.is_none_or(|snapshot| now.boot_ms.saturating_sub(snapshot.read_boot_ms) >= max_age);
		let refresh_due = !signing
			&& current
				.as_ref()
				.is_some_and(|snapshot| now.boot_ms >= snapshot.refresh_boot_ms);
		// Coalesce failed reads too. A cold or expired cache fails closed throughout this backoff.
		let retry_due = state
			.last_attempt_boot_ms
			.is_none_or(|last| now.boot_ms.saturating_sub(last) >= 1_000);
		if !((expired || refresh_due || unknown_due) && retry_due) {
			return Ok(());
		}

		state.last_attempt_boot_ms = Some(now.boot_ms);
		if unknown_due {
			state.last_unknown_boot_ms = Some(now.boot_ms);
		}
		let result = self.read(current.as_deref(), now).await;
		match result {
			Ok(snapshot) => {
				state.last_attempt_boot_ms = None;
				self.snapshot.store(Some(Arc::new(snapshot)));
				Ok(())
			}
			Err(error) if signing || current.is_none() => Err(error),
			Err(error) => {
				tracing::warn!(
					?error,
					"failed to refresh JWT key ring, object store may be unavailable"
				);
				Ok(())
			}
		}
	}

	/// Reads the ring conditionally on `current`'s etag and returns the snapshot to publish.
	async fn read(&self, current: Option<&Snapshot>, now: rivet_env::Clocks) -> Result<Snapshot> {
		let jwt = &self.config.auth_required()?.jwt;
		let etag = current.map(|snapshot| snapshot.etag.clone());
		let fetched = self
			.store
			.get_opts(
				&SigningKeyRingKey::new().pack(),
				GetOptions {
					if_none_match: etag,
					..Default::default()
				},
			)
			.await;

		let fetched = match fetched {
			Err(object_store::Error::NotModified { .. }) => {
				let current = current.context("missing cached JWT ring")?;
				return Ok(Snapshot {
					ring: current.ring.clone(),
					etag: current.etag.clone(),
					read_boot_ms: now.boot_ms,
					refresh_boot_ms: refresh_deadline(&current.ring, &self.config, now)?,
				});
			}
			Err(error) => return Err(error.into()),
			Ok(fetched) => fetched,
		};

		let stored = crate::store::decode_result(fetched).await?;
		let ring = decode_signing_key_ring(&stored.bytes)?;
		ensure!(
			ring.issuer_state.active.issuer
				== rivet_config::config::auth::derive_issuer(&self.config)?
				&& ring.audience == jwt.audience(),
			"JWT ring does not belong to this cluster"
		);
		if let Some(previous) = current {
			ensure!(
				ring.generation >= previous.ring.generation,
				"JWT ring generation regressed"
			);
			ensure!(
				ring.generation != previous.ring.generation || ring == *previous.ring,
				"JWT ring changed without advancing its generation"
			);
		}
		let refresh_boot_ms = refresh_deadline(&ring, &self.config, now)?;
		Ok(Snapshot {
			ring: Arc::new(ring),
			etag: stored.etag,
			read_boot_ms: now.boot_ms,
			refresh_boot_ms,
		})
	}

	/// The published ring, if its successful read lies within `max_age`.
	fn leased_ring(&self, max_age: u64) -> Result<Arc<SigningKeyRing>> {
		let snapshot = self.snapshot.load_full().context("JWT ring unavailable")?;
		let age = self
			.env
			.clock()
			.boot_ms()?
			.saturating_sub(snapshot.read_boot_ms);
		ensure!(age < max_age, "JWT cache lease expired");
		Ok(snapshot.ring.clone())
	}

	pub async fn verify(&self, token: &str) -> Result<VerifiedJwt> {
		if !self.config.auth_required()?.jwt.enabled() {
			return Err(TokenError::InvalidClaims.into());
		}
		let kid = peek_header(token)?.kid;
		let ring = self
			.ring(false, Some(kid))
			.await
			.map_err(|_| rivet_auth_policy::errors::Auth::VerificationUnavailable.build())?;
		let now = self.env.clock().observe()?.unix_ms;
		let key = ring
			.all_public_keys()
			.find(|key| key.kid == kid)
			.ok_or(TokenError::InvalidKeyId)?;
		if ring
			.retiring
			.iter()
			.any(|key| key.key.kid == kid && now >= key.verify_until_ts)
		{
			return Err(TokenError::Expired.into());
		}
		let token = decode(
			token,
			&key.verification_key(),
			DecodeOptions {
				issuer: &ring.issuer_state.active.issuer,
				audience: &ring.audience,
				now: now.div_euclid(1000).try_into()?,
			},
		)?;
		crate::validation::validate_lifecycle(
			&token,
			&ring,
			kid,
			now.div_euclid(1000).try_into()?,
		)?;
		let authorization_deadline = token.claims.exp.saturating_add(PROTOCOL_CLOCK_SKEW);
		Ok(VerifiedJwt {
			token,
			kid,
			authorization_deadline,
		})
	}
	pub async fn issue(
		&self,
		namespace: String,
		grants: ValidatedGrantSet,
		subject: Option<String>,
		duration: u64,
	) -> Result<(String, i64, i64)> {
		let jwt = &self.config.auth_required()?.jwt;
		ensure!(
			jwt.issuance_enabled() && duration > 0 && duration <= jwt.max_duration().as_secs(),
			"JWT issuance disabled or invalid duration"
		);
		ensure!(
			grants.grants().iter().all(
				|grant| matches!(&grant.namespace, rivet_auth_policy::Scope::Id(ns) if ns == &namespace)
			),
			"JWT grants belong to another namespace"
		);
		let ring = self.ring(true, None).await?;
		let now = self.env.clock().observe()?.unix_ms;
		ensure!(
			now < ring.active.sign_until_ts,
			"JWT signing key exceeded its hard deadline"
		);
		let iat = u64::try_from(now.div_euclid(1000))?;
		let exp = iat
			.checked_add(duration)
			.context("JWT expiration overflow")?;
		let mut jti = [0; 16];
		rivet_env::backends::production::secure_random(&mut jti)?;
		let claims = Claims {
			rivet_ver: CLAIMS_VERSION,
			iss: ring.issuer_state.active.issuer.clone(),
			aud: ring.audience.clone(),
			sub: subject,
			iat,
			exp,
			jti: TokenId::from_bytes(jti).to_string(),
			rivet_ns: namespace,
			rivet_grants: encode_grants(&grants)?,
		};
		Ok((
			encode(&ring.active.key.signing_key, &claims)?,
			(iat * 1000).try_into()?,
			(exp * 1000).try_into()?,
		))
	}
}
/// How long a successful read may be served: the signing lease, or the verifier's max staleness
/// capped at five minutes. Past it the cache fails closed.
fn lease_ms(config: &Config, signing: bool) -> Result<u64> {
	if signing {
		return Ok(SIGNING_CACHE_LEASE.as_millis() as u64);
	}
	let jwt = &config.auth_required()?.jwt;
	Ok(jwt.verifier_max_stale().as_millis().min(300_000) as u64)
}

fn has_kid(ring: &SigningKeyRing, kid: KeyId) -> bool {
	ring.all_public_keys().any(|key| key.kid == kid)
}

/// When a verifier should next read the ring: after the configured TTL, but no later than 80% of
/// its lease, so the read runs while the old snapshot still serves instead of after it expires
/// and every verifier waits on it. Known lifecycle deadlines bring a refresh forward, with a
/// small margin for the singleton's conditional publication.
fn refresh_deadline(ring: &SigningKeyRing, config: &Config, now: rivet_env::Clocks) -> Result<u64> {
	let jwt = &config.auth_required()?.jwt;
	let lease = lease_ms(config, false)?;
	let ttl = (jwt.verifier_cache_ttl().as_millis() as u64).min(lease - lease / 5);
	let lifecycle = next_wake_ts(ring, policy(config)?)?.saturating_add(1_000);
	let delay = if lifecycle > now.unix_ms {
		ttl.min((lifecycle - now.unix_ms) as u64)
	} else {
		ttl
	};
	Ok(now.boot_ms.saturating_add(delay))
}
