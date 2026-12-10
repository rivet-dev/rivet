//! Explicitly owned singleton lifecycle and the per-process signing/verifying cache.
use crate::key_ring_machine::{
	KeyRingStateMachine, event::Event, executor::RingExecutor, state::State, types::Settings,
};
use crate::store::SigningKeyRingKey;
use crate::*;
use anyhow::{Context, Result, ensure};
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

struct Snapshot {
	ring: SigningKeyRing,
	etag: String,
	read_boot_ms: u64,
	refresh_boot_ms: u64,
}
#[derive(Default)]
struct CacheState {
	snapshot: Option<Snapshot>,
	last_attempt_boot_ms: Option<u64>,
	last_unknown_boot_ms: Option<u64>,
}
/// A token whose signature already verified, with the key and ring parameters it was decoded
/// against. Signature verification is a pure function of the token and the public key, so a hit
/// for the same public key, issuer and audience only re-runs the time- and ring-dependent checks.
struct VerifiedSignature {
	public_key: [u8; crate::keys::PUBLIC_KEY_BYTES],
	issuer: String,
	audience: String,
	token: DecodedToken,
}

/// Bound on remembered verified tokens. Clients reuse one token for many requests, so a few
/// thousand entries cover every live client.
const VERIFIED_SIGNATURES_CAPACITY: usize = 4096;

/// Tokens whose Ed25519 signature verified, by SHA-256 of the token text. When full, each new
/// token evicts the oldest one, so no insertion drops more than one entry under the lock.
#[derive(Default)]
struct VerifiedSignatures {
	entries: std::collections::HashMap<[u8; 32], VerifiedSignature>,
	order: std::collections::VecDeque<[u8; 32]>,
}

impl VerifiedSignatures {
	/// The decoded token, when this text verified against the same public key, issuer and
	/// audience.
	fn get(
		&self,
		digest: &[u8; 32],
		public_key: &[u8; crate::keys::PUBLIC_KEY_BYTES],
		issuer: &str,
		audience: &str,
	) -> Option<DecodedToken> {
		self.entries
			.get(digest)
			.filter(|hit| {
				&hit.public_key == public_key && hit.issuer == issuer && hit.audience == audience
			})
			.map(|hit| hit.token.clone())
	}

	/// Remembers `verified`, and returns the entry it evicted, for the caller to drop after it
	/// releases the lock.
	fn insert(
		&mut self,
		digest: [u8; 32],
		verified: VerifiedSignature,
	) -> Option<VerifiedSignature> {
		if let Some(entry) = self.entries.get_mut(&digest) {
			*entry = verified;
			return None;
		}
		let evicted = if self.entries.len() >= VERIFIED_SIGNATURES_CAPACITY {
			self.order
				.pop_front()
				.and_then(|oldest| self.entries.remove(&oldest))
		} else {
			None
		};
		self.order.push_back(digest);
		self.entries.insert(digest, verified);
		evicted
	}
}

/// The checks `decode` makes against the current time, which a remembered token runs again.
fn check_token_times(claims: &Claims, now_seconds: u64) -> Result<(), TokenError> {
	if claims.iat > now_seconds.saturating_add(PROTOCOL_CLOCK_SKEW) {
		return Err(TokenError::IssuedInFuture);
	}
	if now_seconds >= claims.exp.saturating_add(PROTOCOL_CLOCK_SKEW) {
		return Err(TokenError::Expired);
	}
	Ok(())
}

/// Verifies `token`, signed with key `kid`, against `ring` at `now` (Unix ms): the key must be in
/// the ring and not past its retiring deadline, the signature must verify (or have verified
/// before against the same public key, issuer and audience), and the time and lifecycle checks
/// run every time.
fn verify_against_ring(
	verified: &parking_lot::Mutex<VerifiedSignatures>,
	ring: &SigningKeyRing,
	token: &str,
	kid: KeyId,
	now: i64,
) -> Result<DecodedToken> {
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
	let now_seconds: u64 = now.div_euclid(1000).try_into()?;
	let issuer = &ring.issuer_state.active.issuer;
	let digest: [u8; 32] = {
		use sha2::Digest;
		sha2::Sha256::digest(token.as_bytes()).into()
	};
	let cached = verified
		.lock()
		.get(&digest, &key.public_key, issuer, &ring.audience);
	let decoded = match cached {
		Some(cached) => {
			check_token_times(&cached.claims, now_seconds)?;
			cached
		}
		None => {
			let decoded = decode(
				token,
				&key.verification_key(),
				DecodeOptions {
					issuer,
					audience: &ring.audience,
					now: now_seconds,
				},
			)?;
			let evicted = verified.lock().insert(
				digest,
				VerifiedSignature {
					public_key: key.public_key,
					issuer: issuer.clone(),
					audience: ring.audience.clone(),
					token: decoded.clone(),
				},
			);
			drop(evicted);
			decoded
		}
	};
	crate::validation::validate_lifecycle(&decoded, ring, kid, now_seconds)?;
	Ok(decoded)
}

/// Shared by EngineContext clones. Construction performs no I/O or task spawning.
/// Concurrent misses coalesce under this mutex; successful verification needs only memory.
pub struct Cache {
	env: Arc<dyn Env>,
	store: Arc<dyn ObjectStore>,
	config: Config,
	state: Mutex<CacheState>,
	/// Tokens whose Ed25519 signature verified, by SHA-256 of the token text. Ed25519
	/// verification dominates per-request auth cost (~60 us); a hit skips only that.
	verified: parking_lot::Mutex<VerifiedSignatures>,
}
impl Cache {
	pub fn new(env: Arc<dyn Env>, store: Arc<dyn ObjectStore>, config: Config) -> Self {
		Self {
			env,
			store,
			config,
			state: Mutex::new(CacheState::default()),
			verified: parking_lot::Mutex::new(VerifiedSignatures::default()),
		}
	}
	async fn ring(&self, signing: bool, kid: Option<KeyId>) -> Result<SigningKeyRing> {
		let jwt = &self.config.auth_required()?.jwt;
		ensure!(jwt.enabled(), "JWT authentication disabled");
		let mut state = self.state.lock().await;
		let now = self.env.clock().observe()?;
		let max_age = if signing {
			SIGNING_CACHE_LEASE.as_millis() as u64
		} else {
			jwt.verifier_max_stale().as_millis().min(300_000) as u64
		};
		let cooldown = jwt.unknown_kid_refresh_cooldown().as_millis() as u64;
		let unknown = kid.is_some_and(|kid| {
			state
				.snapshot
				.as_ref()
				.is_some_and(|s| !s.ring.all_public_keys().any(|key| key.kid == kid))
		});
		let unknown_due = unknown
			&& state
				.last_unknown_boot_ms
				.is_none_or(|last| now.boot_ms.saturating_sub(last) >= cooldown);
		let expired = state
			.snapshot
			.as_ref()
			.is_none_or(|s| now.boot_ms.saturating_sub(s.read_boot_ms) >= max_age);
		let refresh_due = !signing
			&& state
				.snapshot
				.as_ref()
				.is_some_and(|s| now.boot_ms >= s.refresh_boot_ms);
		// Coalesce failed reads too. A cold/expired cache fails closed throughout this backoff.
		let retry_due = state
			.last_attempt_boot_ms
			.is_none_or(|last| now.boot_ms.saturating_sub(last) >= 1_000);
		if (expired || refresh_due || unknown_due) && retry_due {
			state.last_attempt_boot_ms = Some(now.boot_ms);
			if unknown_due {
				state.last_unknown_boot_ms = Some(now.boot_ms);
			}
			let etag = state.snapshot.as_ref().map(|s| s.etag.clone());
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
			let result = match fetched {
				Err(object_store::Error::NotModified { .. }) => {
					let snapshot = state.snapshot.as_mut().context("missing cached JWT ring")?;
					snapshot.read_boot_ms = now.boot_ms;
					snapshot.refresh_boot_ms = refresh_deadline(&snapshot.ring, &self.config, now)?;
					Ok(())
				}
				Ok(result) => match crate::store::decode_result(result).await {
					Ok(stored) => {
						let ring = decode_signing_key_ring(&stored.bytes)?;
						ensure!(
							ring.issuer_state.active.issuer
								== rivet_config::config::auth::derive_issuer(&self.config)?
								&& ring.audience == jwt.audience(),
							"JWT ring does not belong to this cluster"
						);
						if let Some(previous) = &state.snapshot {
							ensure!(
								ring.generation >= previous.ring.generation,
								"JWT ring generation regressed"
							);
							ensure!(
								ring.generation != previous.ring.generation
									|| ring == previous.ring,
								"JWT ring changed without advancing its generation"
							);
						}
						let refresh_boot_ms = refresh_deadline(&ring, &self.config, now)?;
						state.snapshot = Some(Snapshot {
							ring,
							etag: stored.etag,
							read_boot_ms: now.boot_ms,
							refresh_boot_ms,
						});
						Ok(())
					}
					Err(error) => Err(error),
				},
				Err(error) => Err(error.into()),
			};
			if result.is_ok() {
				state.last_attempt_boot_ms = None;
			}
			if let Err(error) = result {
				// Neither an error nor an unknown-kid request renews the successful-read lease.
				if signing || state.snapshot.is_none() {
					return Err(error);
				}
			}
		}
		let snapshot = state.snapshot.as_ref().context("JWT ring unavailable")?;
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
		let token = verify_against_ring(&self.verified, &ring, token, kid, now)?;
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
			iss: ring.issuer_state.active.issuer,
			aud: ring.audience,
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
/// A successful read leases the verifier for at most five minutes. Known lifecycle deadlines
/// bring a refresh forward, with a small margin for the singleton's conditional publication.
fn refresh_deadline(ring: &SigningKeyRing, config: &Config, now: rivet_env::Clocks) -> Result<u64> {
	let jwt = &config.auth_required()?.jwt;
	let lease = jwt.verifier_cache_ttl().as_millis().min(300_000) as u64;
	let lifecycle = next_wake_ts(ring, policy(config)?)?.saturating_add(1_000);
	let delay = if lifecycle > now.unix_ms {
		lease.min((lifecycle - now.unix_ms) as u64)
	} else {
		lease
	};
	Ok(now.boot_ms.saturating_add(delay))
}

#[cfg(test)]
mod verified_signature_tests {
	use super::*;
	use rivet_auth_policy::{OperationKind, OwnedGrant, ResourceKind, Scope};

	const ISSUER: &str = "https://issuer.test";
	const AUDIENCE: &str = "rivet";
	const NOW_SECONDS: u64 = 1_800_000_000;
	const NOW: i64 = NOW_SECONDS as i64 * 1000;

	fn ring(active: SigningKeyRecord, retiring: Vec<RetiringKey>) -> SigningKeyRing {
		SigningKeyRing {
			claims_version: CLAIMS_VERSION,
			issuer_state: IssuerState {
				active: ActiveIssuer {
					issuer: ISSUER.into(),
					activated_ts: 0,
					config_generation: 1,
				},
				retiring: Vec::new(),
				history: Vec::new(),
			},
			audience: AUDIENCE.into(),
			leader_datacenter_id: 1,
			leader_epoch: 1,
			leader_config_generation: 1,
			generation: 1,
			active: ActiveKey {
				key: active,
				activated_ts: 0,
				sign_until_ts: i64::MAX / 2,
			},
			pending: None,
			retiring,
			last_emergency_receipt: None,
		}
	}

	fn sign(key: &SigningKey, iat: u64, exp: u64) -> String {
		let grants = ValidatedGrantSet::new(
			"ns".to_string(),
			[OwnedGrant {
				namespace: Scope::Id("ns".to_string()),
				resource: ResourceKind::Actor,
				target: Scope::Any,
				operations: vec![OperationKind::Read],
			}],
		)
		.unwrap();
		let claims = Claims {
			rivet_ver: CLAIMS_VERSION,
			iss: ISSUER.into(),
			aud: AUDIENCE.into(),
			sub: None,
			iat,
			exp,
			jti: TokenId::from_bytes([7; 16]).to_string(),
			rivet_ns: "ns".into(),
			rivet_grants: encode_grants(&grants).unwrap(),
		};
		encode(key, &claims).unwrap()
	}

	fn verify(
		cache: &parking_lot::Mutex<VerifiedSignatures>,
		ring: &SigningKeyRing,
		token: &str,
		now: i64,
	) -> Result<DecodedToken> {
		verify_against_ring(cache, ring, token, peek_header(token).unwrap().kid, now)
	}

	fn token_error(result: Result<DecodedToken>) -> TokenError {
		result.unwrap_err().downcast::<TokenError>().unwrap()
	}

	fn remembered(cache: &parking_lot::Mutex<VerifiedSignatures>) -> usize {
		cache.lock().entries.len()
	}

	#[test]
	fn a_verified_token_is_remembered_and_then_accepted_from_memory() {
		let active = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&active.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let ring = ring(active, Vec::new());
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());

		let first = verify(&cache, &ring, &token, NOW).unwrap();
		assert_eq!(remembered(&cache), 1);
		let second = verify(&cache, &ring, &token, NOW + 1_000).unwrap();
		assert_eq!(first.claims, second.claims);
		assert_eq!(remembered(&cache), 1);
	}

	#[test]
	fn a_remembered_token_still_expires_and_still_refuses_a_future_issue_time() {
		let active = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&active.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let ring = ring(active, Vec::new());
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		verify(&cache, &ring, &token, NOW).unwrap();

		let expired = NOW + ((600 + PROTOCOL_CLOCK_SKEW) as i64) * 1000;
		assert!(matches!(
			token_error(verify(&cache, &ring, &token, expired)),
			TokenError::Expired
		));
		let before_issue = NOW - ((PROTOCOL_CLOCK_SKEW + 1) as i64) * 1000;
		assert!(matches!(
			token_error(verify(&cache, &ring, &token, before_issue)),
			TokenError::IssuedInFuture
		));
	}

	#[test]
	fn a_remembered_token_is_refused_once_its_key_leaves_the_ring() {
		let revoked = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&revoked.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		verify(&cache, &ring(revoked, Vec::new()), &token, NOW).unwrap();

		// An emergency rotation replaces the active key without keeping it as retiring.
		let replacement = ring(SigningKeyRecord::generate(0).unwrap(), Vec::new());
		assert!(matches!(
			token_error(verify(&cache, &replacement, &token, NOW)),
			TokenError::InvalidKeyId
		));
	}

	#[test]
	fn a_remembered_token_is_refused_past_its_retiring_keys_verify_deadline() {
		let old = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&old.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		let retiring = RetiringKey {
			key: old.public.clone(),
			retired_ts: NOW,
			max_token_exp_ts: NOW + 600_000,
			verify_until_ts: NOW + 60_000,
		};
		let rotated = ring(SigningKeyRecord::generate(0).unwrap(), vec![retiring]);
		verify(&cache, &ring(old, Vec::new()), &token, NOW).unwrap();
		verify(&cache, &rotated, &token, NOW + 1_000).unwrap();

		assert!(matches!(
			token_error(verify(&cache, &rotated, &token, NOW + 60_000)),
			TokenError::Expired
		));
	}

	#[test]
	fn the_same_key_id_with_other_key_material_is_not_a_hit() {
		let original = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&original.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		verify(&cache, &ring(original.clone(), Vec::new()), &token, NOW).unwrap();

		let impostor =
			SigningKey::from_seed(original.public.kid, [9; crate::keys::PRIVATE_KEY_BYTES]);
		assert_ne!(impostor.public_key(), original.public.public_key);
		let reused_kid = ring(
			SigningKeyRecord {
				public: PublicKeyRecord {
					kid: original.public.kid,
					algorithm: Algorithm::Ed25519,
					public_key: impostor.public_key(),
					created_ts: 0,
				},
				signing_key: impostor,
			},
			Vec::new(),
		);
		assert!(matches!(
			token_error(verify(&cache, &reused_kid, &token, NOW)),
			TokenError::InvalidSignature
		));
	}

	#[test]
	fn a_changed_issuer_or_audience_is_not_a_hit() {
		let active = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&active.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let ring = ring(active, Vec::new());
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		verify(&cache, &ring, &token, NOW).unwrap();

		let mut other_issuer = ring.clone();
		other_issuer.issuer_state.active.issuer = "https://other.test".into();
		assert!(matches!(
			token_error(verify(&cache, &other_issuer, &token, NOW)),
			TokenError::InvalidClaims
		));
		let mut other_audience = ring.clone();
		other_audience.audience = "other".into();
		assert!(matches!(
			token_error(verify(&cache, &other_audience, &token, NOW)),
			TokenError::InvalidClaims
		));
	}

	#[test]
	fn a_full_cache_evicts_its_oldest_token_one_at_a_time() {
		let active = SigningKeyRecord::generate(0).unwrap();
		let token = sign(&active.signing_key, NOW_SECONDS, NOW_SECONDS + 600);
		let ring = ring(active, Vec::new());
		let cache = parking_lot::Mutex::new(VerifiedSignatures::default());
		let decoded = verify(&cache, &ring, &token, NOW).unwrap();
		let entry = || VerifiedSignature {
			public_key: ring.active.key.public.public_key,
			issuer: ISSUER.into(),
			audience: AUDIENCE.into(),
			token: decoded.clone(),
		};
		let mut guard = cache.lock();
		for i in 1..VERIFIED_SIGNATURES_CAPACITY {
			let mut digest = [0; 32];
			digest[..8].copy_from_slice(&(i as u64).to_le_bytes());
			assert!(guard.insert(digest, entry()).is_none());
		}
		assert_eq!(guard.entries.len(), VERIFIED_SIGNATURES_CAPACITY);
		assert!(guard.insert([0xff; 32], entry()).is_some());
		assert_eq!(guard.entries.len(), VERIFIED_SIGNATURES_CAPACITY);
		drop(guard);
		// The oldest entry was the real token, so it verifies again from scratch.
		verify(&cache, &ring, &token, NOW).unwrap();
	}
}
