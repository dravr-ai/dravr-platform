// ABOUTME: The platform's keys for barrage: Keyed over the Index key (identity under its first version), and the checkpoint Signer
// ABOUTME: select_signer picks Cloud KMS, a local key seeded by an identity, or none; the key set published carries a kid per key
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Barrage's keys, held by the platform
//!
//! Barrage links no cryptography (carnet#1542, design Q3/Q11): it asks a
//! [`Keyed`] for its keyed digests and a [`Signer`] for checkpoint
//! signatures. The platform implements both over its one key system:
//!
//! - [`PlatformKeyed`]: an HMAC under the Index key, through
//!   [`pierre_database::keyed::index_mac`], the same helper the global import
//!   tombstones key with, so the domain-separation rule exists once. Its
//!   `identity` (keyed original names, keyed Apple ids) goes through
//!   [`pierre_database::keyed::index_identity`]: the raw MAC under the Index
//!   family's **first** version, never the primary, so an identity does not
//!   move when the primary rotates (version 1, never retired: carnet#1347).
//! - [`checkpoint_signer`]: the Cloud KMS `EC_SIGN_ED25519` key named by
//!   `PIERRE_CHECKPOINT_SIGNING_KEY` ([`KmsSigner`]); on a deployment that
//!   runs no KMS (local, tests), a ring key whose seed is an identity under
//!   the Index key ([`LocalSigner`]), so it survives a rotation of the
//!   primary. A deployment that runs KMS (`PIERRE_KMS_KEY_RESOURCE` set) and
//!   names no signing key gets **none**: it cuts no checkpoint rather than
//!   sign the deployed log with a key that would later change. On Cloud Run
//!   a local key is refused: the boot fails rather than sign the deployed log
//!   with a key no one can pin. The choice is `select_signer`'s, over the
//!   two variables' values and the deployment.
//!
//! ## The key set (carnet#1959)
//!
//! Checkpoints are cut in the v2 tree under [`CHECKPOINT_ORIGIN`], signed by
//! the Ed25519 key alone: that one key is the set in force
//! ([`CheckpointKeys::required`]). `PIERRE_CHECKPOINT_SIGNING_KEY_PQ` names
//! the Cloud KMS ML-DSA-44 key, whose public key is read at boot and put in
//! the set of keys a stored note may be signed by
//! ([`CheckpointKeys::known`]), never in the signer list: this process never
//! signs with it. Each key is published under a kid fragment of
//! `did:web:<host>` ([`checkpoint_key_id`]): `#checkpoint` for the KMS
//! Ed25519 key (inside every issued receipt, so never renamed),
//! `#checkpoint-local` for the local key, `#checkpoint-mldsa44-<v>` for the
//! ML-DSA-44 key's KMS version `<v>`. [`key_of_kid`] maps a kid back to its
//! C2SP key name and algorithm.
//!
//! C2SP tlog-checkpoint names a log's own key after the log's origin, for
//! the Ed25519 signature and the ML-DSA-44 cosignature alike, so both log
//! keys sign under the name [`CHECKPOINT_ORIGIN`]; their lines differ in key
//! id. The v1 tree's notes were signed by the same Ed25519 key under
//! [`V1_CHECKPOINT_KEY_NAME`], its origin then.

use std::env;
use std::fmt;
use std::iter;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use dravr_barrage::keyed::{Keyed, KeyedDigest, KeyedDomain, SignatureAlg, Signer};
use dravr_barrage::record_log::checkpoint::{self, KeySet, NoteKey};
use dravr_barrage::store::memory::MemoryActivityRecordStore;
use dravr_barrage::BarrageError;
use pierre_auth::gcp_kms_signer::{
    self, GcpKmsEd25519Signer, CHECKPOINT_SIGNING_KEY_ENV, CHECKPOINT_SIGNING_KEY_PQ_ENV,
};
use pierre_core::deployment;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::backends::factory::Database;
use pierre_database::backends::shared::encryption::HasEncryption;
use pierre_database::keyed::{index_identity, index_lookup, index_mac, KeyedDomain as IndexDomain};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use tracing::{info, warn};
use url::Url;
use uuid::Uuid;

/// The origin line of every checkpoint note: the v2 tree's.
///
/// It is also the C2SP key name both log keys sign under (the KMS Ed25519 key and the ML-DSA-44
/// key), as tlog-checkpoint names a log's own key after its origin.
pub const CHECKPOINT_ORIGIN: &str = "dravr.ai/barrage-log/v2";

/// The v1 tree's origin, and the key name the KMS Ed25519 key signed its
/// notes under: a v1 proof still names it.
pub const V1_CHECKPOINT_KEY_NAME: &str = "dravr.ai/barrage-log";

/// The kid fragment of the KMS Ed25519 checkpoint key: `did:web:<host>#checkpoint`.
/// It is inside every grant receipt issued, so it never names another key.
pub const CHECKPOINT_KID: &str = "checkpoint";

/// The kid fragment of the local checkpoint key, never published as
/// [`CHECKPOINT_KID`].
const LOCAL_CHECKPOINT_KID: &str = "checkpoint-local";

/// The kid fragment of an ML-DSA-44 checkpoint key, before its KMS version.
const MLDSA44_KID_PREFIX: &str = "checkpoint-mldsa44-";

/// The path segment of a Cloud KMS key version, before its number.
const KMS_VERSION_SEGMENT: &str = "/cryptoKeyVersions/";

/// What the local checkpoint key's seed is derived from. A persisted value:
/// a local deployment's key is derived from these bytes, so they never
/// change. They spell the v1 key name.
const LOCAL_SEED_MESSAGE: &[u8] = V1_CHECKPOINT_KEY_NAME.as_bytes();

/// The context a tool definition's `def_sig` message starts with: the
/// checkpoint key signs this text followed by the served `def_hash`
/// (`tool_def_sig`).
///
/// The checkpoint key signs three message families, each kept apart by its
/// form: a checkpoint note (first line [`CHECKPOINT_ORIGIN`], or
/// [`V1_CHECKPOINT_KEY_NAME`] in the v1 tree), a tool
/// definition (first line `dravr.ai/tool-def`), and a grant receipt's JWS
/// signing input (`grant_receipt_jws`), which starts with `eyJ` and holds
/// no newline.
pub const TOOL_DEF_SIG_CONTEXT: &str = "dravr.ai/tool-def\n";

/// The key name of a checkpoint signed by a local key: never mistaken for
/// the KMS key's.
pub const LOCAL_KEY_NAME: &str = "dravr.ai/barrage-log-local";

/// The environment variable a deployment that runs KMS sets.
const KMS_KEY_RESOURCE_ENV: &str = "PIERRE_KMS_KEY_RESOURCE";

/// What barrage's [`Keyed`] calls go through: one backend's encryption.
#[derive(Clone)]
enum IndexKeys {
    /// The platform database's backend, holding the Index key.
    Backend(Arc<dyn HasEncryption + Send + Sync>),
    /// A random per-process HMAC key, for a context with no database.
    Ephemeral(Arc<hmac::Key>),
}

/// Barrage's [`Keyed`] over the platform's Index key.
///
/// The backend handle shares its process keyring with every clone, so a
/// handle taken at boot keys under whatever Index primary is current.
/// [`Keyed::identity`] stays under the family's first version whatever the
/// primary: keyed names and ids must never move.
#[derive(Clone)]
pub struct PlatformKeyed {
    keys: IndexKeys,
}

impl fmt::Debug for PlatformKeyed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformKeyed").finish_non_exhaustive()
    }
}

impl PlatformKeyed {
    /// Keyed digests under `database`'s Index key. The handle shares the
    /// process keyring, so the keys the key manager installs later reach it.
    #[must_use]
    pub fn of(database: &Database) -> Self {
        Self {
            keys: IndexKeys::Backend(database.backend().encryption_keys()),
        }
    }

    /// Keyed digests under a random key that lives as long as the process:
    /// for stores in memory, which outlive nothing either. The key is two
    /// version-4 UUIDs (244 random bits from the OS source).
    #[must_use]
    pub fn ephemeral() -> Self {
        let mut key = Uuid::new_v4().as_bytes().to_vec();
        key.extend_from_slice(Uuid::new_v4().as_bytes());
        Self {
            keys: IndexKeys::Ephemeral(Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &key))),
        }
    }

    fn digest(&self, domain: IndexDomain, message: &[u8]) -> AppResult<String> {
        match &self.keys {
            IndexKeys::Backend(keys) => index_mac(keys.as_ref(), domain, message),
            IndexKeys::Ephemeral(key) => Ok(hex::encode(ephemeral_tag(key, domain, message))),
        }
    }

    /// The raw MAC under the Index family's first version. An ephemeral key
    /// is one version for its whole life, so it is its own first one.
    fn identity_of(&self, domain: IndexDomain, message: &[u8]) -> AppResult<[u8; 32]> {
        match &self.keys {
            IndexKeys::Backend(keys) => index_identity(keys.as_ref(), domain, message),
            IndexKeys::Ephemeral(key) => Ok(ephemeral_tag(key, domain, message)),
        }
    }

    fn lookup_digests(&self, domain: IndexDomain, message: &[u8]) -> AppResult<[String; 2]> {
        match &self.keys {
            IndexKeys::Backend(keys) => index_lookup(keys.as_ref(), domain, message),
            IndexKeys::Ephemeral(key) => {
                let mac = hex::encode(ephemeral_tag(key, domain, message));
                Ok([mac.clone(), mac])
            }
        }
    }

    /// The 32-byte seed of the local checkpoint signer.
    ///
    /// Derived from an identity under the Index key, so it is stable across
    /// restarts of one deployment and across a rotation of the Index primary.
    ///
    /// The HMAC is keyed by the identity's base64, which is the digest the
    /// seed was derived from before identities existed (the Index key is the
    /// blind-index key pinned to DEK v1 on main): a local deployment keeps its
    /// checkpoint key through this change.
    fn local_seed(&self) -> AppResult<[u8; 32]> {
        let identity = self.identity_of(IndexDomain::CheckpointSeed, LOCAL_SEED_MESSAGE)?;
        Ok(seed_of(&identity))
    }
}

/// The Ed25519 seed an identity derives.
fn seed_of(identity: &[u8; 32]) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, BASE64.encode(identity).as_bytes());
    let mut seed = [0_u8; 32];
    seed.copy_from_slice(hmac::sign(&key, b"ed25519 seed").as_ref());
    seed
}

fn ephemeral_tag(key: &hmac::Key, domain: IndexDomain, message: &[u8]) -> [u8; 32] {
    let mut context = hmac::Context::with_key(key);
    context.update(format!("{domain:?}").as_bytes());
    context.update(&[0]);
    context.update(message);
    let mut tag = [0_u8; 32];
    tag.copy_from_slice(context.sign().as_ref());
    tag
}

fn barrage_error(error: &AppError) -> BarrageError {
    BarrageError::invalid("index key", error.to_string())
}

impl Keyed for PlatformKeyed {
    fn mac(&self, domain: KeyedDomain, message: &[u8]) -> Result<KeyedDigest, BarrageError> {
        self.digest(IndexDomain::Barrage(domain.as_str()), message)
            .map(KeyedDigest)
            .map_err(|e| barrage_error(&e))
    }

    fn lookup(
        &self,
        domain: KeyedDomain,
        message: &[u8],
    ) -> Result<[KeyedDigest; 2], BarrageError> {
        let [a, b] = self
            .lookup_digests(IndexDomain::Barrage(domain.as_str()), message)
            .map_err(|e| barrage_error(&e))?;
        Ok([KeyedDigest(a), KeyedDigest(b)])
    }

    fn identity(&self, domain: KeyedDomain, message: &[u8]) -> Result<[u8; 32], BarrageError> {
        self.identity_of(IndexDomain::Barrage(domain.as_str()), message)
            .map_err(|e| barrage_error(&e))
    }
}

/// A record store in memory, keyed under a process-lifetime key: what a
/// context with no database keeps its activity records in.
#[must_use]
pub fn memory_records() -> MemoryActivityRecordStore {
    MemoryActivityRecordStore::new(Arc::new(PlatformKeyed::ephemeral()))
}

/// Barrage's [`Signer`] over Dravr's Cloud KMS Ed25519 checkpoint key,
/// published as [`CHECKPOINT_KID`] and signing under the key name
/// [`CHECKPOINT_ORIGIN`].
///
/// LIMITATION(registre#1959): `KmsSigner` signs every checkpoint and grant receipt with Ed25519 alone: the ML-DSA-44 key is published but signs nothing, so no proof outlives a forged Ed25519 signature.
#[derive(Debug)]
pub struct KmsSigner(GcpKmsEd25519Signer);

#[async_trait]
impl Signer for KmsSigner {
    fn key_name(&self) -> &str {
        CHECKPOINT_ORIGIN
    }

    fn alg(&self) -> SignatureAlg {
        SignatureAlg::Ed25519
    }

    fn public_key(&self) -> &[u8] {
        self.0.public_key()
    }

    async fn sign(&self, message: &[u8]) -> Result<Vec<u8>, BarrageError> {
        self.0
            .sign(message)
            .await
            .map(Vec::from)
            .map_err(|e| BarrageError::invalid("checkpoint signature", e.to_string()))
    }
}

/// Barrage's [`Signer`] over a ring Ed25519 key, for a deployment with no
/// KMS: it signs under [`LOCAL_KEY_NAME`] and is published as
/// `#checkpoint-local`, never as [`CHECKPOINT_KID`].
pub struct LocalSigner {
    pair: Ed25519KeyPair,
}

impl fmt::Debug for LocalSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSigner").finish_non_exhaustive()
    }
}

impl LocalSigner {
    /// The local signer whose seed `keyed` derives from the Index key.
    ///
    /// # Errors
    ///
    /// When the seed cannot be derived or is refused as a key.
    pub fn derived(keyed: &PlatformKeyed) -> AppResult<Self> {
        Self::from_seed(&keyed.local_seed()?)
    }

    /// The local signer of a fresh random seed.
    ///
    /// # Errors
    ///
    /// When the system's random source fails.
    pub fn random() -> AppResult<Self> {
        let mut seed = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| AppError::internal("Failed to generate a signing seed"))?;
        Self::from_seed(&seed)
    }

    fn from_seed(seed: &[u8; 32]) -> AppResult<Self> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed)
            .map_err(|e| AppError::internal(format!("Refused checkpoint signing seed: {e}")))?;
        Ok(Self { pair })
    }
}

#[async_trait]
impl Signer for LocalSigner {
    fn key_name(&self) -> &str {
        LOCAL_KEY_NAME
    }

    fn alg(&self) -> SignatureAlg {
        SignatureAlg::Ed25519
    }

    fn public_key(&self) -> &[u8] {
        self.pair.public_key().as_ref()
    }

    async fn sign(&self, message: &[u8]) -> Result<Vec<u8>, BarrageError> {
        Ok(self.pair.sign(message).as_ref().to_vec())
    }
}

/// One checkpoint key as `/.well-known/did.json` publishes it: the key a
/// note's line names, and its kid fragment under `did:web:<host>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedKey {
    /// The key: its C2SP name, algorithm and public key.
    pub key: NoteKey,
    /// Its kid fragment ([`checkpoint_key_id`]): [`CHECKPOINT_KID`],
    /// `checkpoint-local`, or `checkpoint-mldsa44-<v>` for the ML-DSA-44
    /// key's Cloud KMS version `<v>`.
    pub kid: String,
}

/// The checkpoint keys of this process, as an export's proof and
/// `/.well-known/did.json` need them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointKeys {
    /// The set in force: every checkpoint this process cuts is signed by
    /// each of its keys, and an export's proof names it. The Ed25519
    /// signer's key alone.
    pub required: KeySet,
    /// Every key a stored note may carry a line by: [`Self::required`], and the ML-DSA-44 key when
    /// one is configured.
    ///
    /// A line by a key outside it fails every proof over that note (barrage's `athlete_proof`), so
    /// it names every key that signs the v2 tree.
    pub known: KeySet,
    /// Every key of [`Self::known`] with its kid, the Ed25519 signer's first.
    pub published: Vec<PublishedKey>,
}

impl CheckpointKeys {
    /// The keys of `signer`, the Ed25519 key in force, and of `mldsa44`, the
    /// ML-DSA-44 key read from Cloud KMS when one is configured: known and
    /// published, never required.
    ///
    /// # Errors
    ///
    /// When `signer` is not an Ed25519 checkpoint key published under a kid.
    fn of(signer: &dyn Signer, mldsa44: Option<PublishedKey>) -> AppResult<Self> {
        let signing = PublishedKey {
            key: NoteKey::of(signer),
            kid: ed25519_kid_of(signer)?.to_owned(),
        };
        let required = KeySet::require_all(vec![signing.key.clone()]);
        let published: Vec<PublishedKey> = iter::once(signing).chain(mldsa44).collect();
        let known = KeySet::require_all(published.iter().map(|each| each.key.clone()).collect());
        Ok(Self {
            required,
            known,
            published,
        })
    }

    /// Each published key as its kid and C2SP key id, for an error message.
    fn describe(&self) -> String {
        let keys: Vec<String> = self
            .published
            .iter()
            .map(|each| {
                format!(
                    "#{} {}",
                    each.kid,
                    hex::encode(checkpoint::key_id(&each.key))
                )
            })
            .collect();
        keys.join(", ")
    }
}

/// The kid fragment the Ed25519 checkpoint key `signer` is published under:
/// [`CHECKPOINT_KID`] for the KMS key (its name is [`CHECKPOINT_ORIGIN`], or
/// [`V1_CHECKPOINT_KEY_NAME`] in the v1 tree), `checkpoint-local` for
/// the local key. What a grant receipt's JWS names as its `kid`.
///
/// # Errors
///
/// When `signer` is not Ed25519, or signs under a key name no checkpoint key
/// has.
pub(crate) fn ed25519_kid_of(signer: &dyn Signer) -> AppResult<&'static str> {
    if signer.alg() != SignatureAlg::Ed25519 {
        return Err(AppError::internal(format!(
            "the {} key `{}` is not an Ed25519 checkpoint key, which the key set in force \
             and every EdDSA grant receipt need",
            signer.alg(),
            signer.key_name()
        )));
    }
    match signer.key_name() {
        CHECKPOINT_ORIGIN | V1_CHECKPOINT_KEY_NAME => Ok(CHECKPOINT_KID),
        LOCAL_KEY_NAME => Ok(LOCAL_CHECKPOINT_KID),
        other => Err(AppError::internal(format!(
            "the Ed25519 key `{other}` is no checkpoint key published under a kid"
        ))),
    }
}

/// Whether `version` is a Cloud KMS key version number: decimal digits.
fn is_kms_version(version: &str) -> bool {
    !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
}

/// The kid fragment of the ML-DSA-44 key version `key_version`, a Cloud KMS
/// `…/cryptoKeyVersions/<v>` name: `checkpoint-mldsa44-<v>`.
///
/// # Errors
///
/// A configuration error when `key_version` does not end in a key version
/// number.
fn mldsa44_kid(key_version: &str) -> AppResult<String> {
    key_version
        .rsplit_once(KMS_VERSION_SEGMENT)
        .map(|(_, version)| version)
        .filter(|version| is_kms_version(version))
        .map(|version| format!("{MLDSA44_KID_PREFIX}{version}"))
        .ok_or_else(|| {
            AppError::config(format!(
                "{CHECKPOINT_SIGNING_KEY_PQ_ENV} names `{key_version}`, not a Cloud KMS key \
                 version (…{KMS_VERSION_SEGMENT}<n>)"
            ))
        })
}

/// The C2SP key name and algorithm of the checkpoint key published under
/// `kid`, for a note whose origin is `note_origin`.
///
/// `None` for a kid no checkpoint key has. `kid` is a fragment
/// (`checkpoint`) or a whole method id (`did:web:<host>#checkpoint`).
///
/// [`CHECKPOINT_KID`] is the KMS Ed25519 key, whose name is the note's origin
/// in both trees ([`CHECKPOINT_ORIGIN`], [`V1_CHECKPOINT_KEY_NAME`]), so
/// any other origin names no key; `checkpoint-local` is the local Ed25519
/// key ([`LOCAL_KEY_NAME`]); `checkpoint-mldsa44-<v>` is an ML-DSA-44 key,
/// named [`CHECKPOINT_ORIGIN`].
#[must_use]
pub fn key_of_kid(kid: &str, note_origin: &str) -> Option<(&'static str, SignatureAlg)> {
    let fragment = kid.rsplit_once('#').map_or(kid, |(_, fragment)| fragment);
    match fragment {
        CHECKPOINT_KID => [CHECKPOINT_ORIGIN, V1_CHECKPOINT_KEY_NAME]
            .into_iter()
            .find(|origin| *origin == note_origin)
            .map(|name| (name, SignatureAlg::Ed25519)),
        LOCAL_CHECKPOINT_KID => Some((LOCAL_KEY_NAME, SignatureAlg::Ed25519)),
        _ => fragment
            .strip_prefix(MLDSA44_KID_PREFIX)
            .filter(|version| is_kms_version(version))
            .map(|_| (CHECKPOINT_ORIGIN, SignatureAlg::MlDsa44)),
    }
}

/// The `did:web` identifier Dravr's checkpoint keys are published under for
/// `issuer_url`: its host, a port percent-encoded; `None` when the issuer URL
/// has no host.
#[must_use]
pub fn checkpoint_did(issuer_url: &str) -> Option<String> {
    let url = Url::parse(issuer_url).ok()?;
    let host = url.host_str()?;
    Some(url.port().map_or_else(
        || format!("did:web:{host}"),
        |port| format!("did:web:{host}%3A{port}"),
    ))
}

/// The verification method naming the checkpoint key of kid fragment `kid`
/// ([`PublishedKey::kid`]) under `issuer_url`.
///
/// `did:web:<host>#<kid>`: what `/.well-known/did.json` publishes and, for
/// the Ed25519 signer's kid, what a grant receipt's JWS names as its `kid`.
/// `None` when the issuer URL has no host.
#[must_use]
pub fn checkpoint_key_id(issuer_url: &str, kid: &str) -> Option<String> {
    checkpoint_did(issuer_url).map(|did| format!("{did}#{kid}"))
}

/// The checkpoint keys, published once at boot by [`checkpoint_signer`].
static PUBLISHED_KEYS: OnceLock<CheckpointKeys> = OnceLock::new();

/// The checkpoint keys of this process: what an export's proof and
/// `/.well-known/did.json` name. `None` while it signs none.
#[must_use]
pub fn published_checkpoint_keys() -> Option<&'static CheckpointKeys> {
    PUBLISHED_KEYS.get()
}

/// Publish `keys` into `slot`, once: the process-wide slot is
/// [`PUBLISHED_KEYS`].
///
/// The same key set offered again is a no-op. Another set is refused: a
/// process signs with one set, and serving the first while signing with the
/// second would publish keys no new checkpoint verifies against.
///
/// # Errors
///
/// When `slot` already holds a different key set.
fn publish_into(slot: &OnceLock<CheckpointKeys>, keys: &CheckpointKeys) -> AppResult<()> {
    let published = slot.get_or_init(|| keys.clone());
    if published.known.same_as(&keys.known) && published.required.same_as(&keys.required) {
        return Ok(());
    }
    Err(AppError::internal(format!(
        "a second checkpoint key set `{}` was offered while `{}` is published; a process signs \
         record_log checkpoints with one key set",
        keys.describe(),
        published.describe()
    )))
}

/// Which checkpoint signer a deployment runs, from its configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SignerChoice {
    /// The Cloud KMS key version named by `PIERRE_CHECKPOINT_SIGNING_KEY`.
    Kms(String),
    /// None: the deployment runs KMS and names no signing key.
    Off,
    /// A local key derived from the Index key: the deployment runs no KMS.
    Local,
    /// None, and the boot fails: on Cloud Run a deployment naming neither KMS
    /// variable would sign the deployed log with a local key no one can pin.
    Refused,
}

/// The signer a deployment with these values of `PIERRE_KMS_KEY_RESOURCE`
/// and `PIERRE_CHECKPOINT_SIGNING_KEY` runs, on Cloud Run or not
/// (`on_cloud_run`).
///
/// A blank signing key names none. The KMS resource counts when it is set at
/// all, as the KEK selection reads it (`configured_kek_provider`): a blank
/// value still marks a KMS deployment, never a local-key one. A local key is
/// refused on Cloud Run.
#[must_use]
fn select_signer(
    kms_resource: Option<&str>,
    signing_key: Option<&str>,
    on_cloud_run: bool,
) -> SignerChoice {
    match signing_key.map(str::trim) {
        Some(version) if !version.is_empty() => SignerChoice::Kms(version.to_owned()),
        _ if kms_resource.is_some() => SignerChoice::Off,
        _ if on_cloud_run => SignerChoice::Refused,
        _ => SignerChoice::Local,
    }
}

/// The ML-DSA-44 key version `PIERRE_CHECKPOINT_SIGNING_KEY_PQ` names
/// (`named`; a blank value names none) on a deployment that runs `choice`.
///
/// # Errors
///
/// A configuration error when it names a key and `choice` is not the Cloud
/// KMS Ed25519 signer: the ML-DSA-44 key is published beside that key only.
fn mldsa44_version<'env>(
    choice: &SignerChoice,
    named: Option<&'env str>,
) -> AppResult<Option<&'env str>> {
    let Some(version) = named.map(str::trim).filter(|version| !version.is_empty()) else {
        return Ok(None);
    };
    if matches!(choice, SignerChoice::Kms(_)) {
        return Ok(Some(version));
    }
    Err(AppError::config(format!(
        "{CHECKPOINT_SIGNING_KEY_PQ_ENV} names an ML-DSA-44 key, which is published only beside \
         the Cloud KMS Ed25519 key {CHECKPOINT_SIGNING_KEY_ENV} names; this deployment names none"
    )))
}

/// The ML-DSA-44 key `version` names, read from Cloud KMS, with its kid;
/// `None` when none is named. Its public key is published, never signed with.
///
/// # Errors
///
/// When `version` is not a Cloud KMS key version, or its public key cannot be
/// read or is not an ML-DSA-44 key.
async fn mldsa44_key(version: Option<&str>) -> AppResult<Option<PublishedKey>> {
    let Some(version) = version else {
        return Ok(None);
    };
    let kid = mldsa44_kid(version)?;
    let public_key = gcp_kms_signer::production_mldsa44_public_key(version).await?;
    info!(
        kid = %kid,
        "record_log checkpoint keys name the Cloud KMS ML-DSA-44 key: read and published, never \
         signed with"
    );
    Ok(Some(PublishedKey {
        key: NoteKey {
            name: CHECKPOINT_ORIGIN.to_owned(),
            alg: SignatureAlg::MlDsa44,
            public_key,
        },
        kid,
    }))
}

/// The checkpoint signer this deployment runs, or `None` when it must not
/// sign: KMS is configured and no signing key is named yet.
///
/// Its key set is published ([`published_checkpoint_keys`]), with the
/// ML-DSA-44 key `PIERRE_CHECKPOINT_SIGNING_KEY_PQ` names, when it names
/// one, known and published beside the signer's.
///
/// # Errors
///
/// A configuration error on Cloud Run when neither KMS variable is set, or
/// when the ML-DSA-44 key is named without the KMS signer or cannot be read;
/// an error when the named KMS key cannot be read or is not Ed25519, the
/// local key cannot be derived, or another key set is already published in
/// this process.
pub async fn checkpoint_signer(keyed: &PlatformKeyed) -> AppResult<Option<Arc<dyn Signer>>> {
    let kms_resource = env::var_os(KMS_KEY_RESOURCE_ENV).map(|v| v.to_string_lossy().into_owned());
    let signing_key = env::var(CHECKPOINT_SIGNING_KEY_ENV).ok();
    let mldsa44_named = env::var(CHECKPOINT_SIGNING_KEY_PQ_ENV).ok();
    let choice = select_signer(
        kms_resource.as_deref(),
        signing_key.as_deref(),
        deployment::on_cloud_run(),
    );
    let mldsa44 = mldsa44_version(&choice, mldsa44_named.as_deref())?;
    let signer: Arc<dyn Signer> = match choice {
        SignerChoice::Kms(version) => {
            info!("record_log checkpoints are signed by the Cloud KMS key");
            Arc::new(KmsSigner(GcpKmsEd25519Signer::production(version).await?))
        }
        SignerChoice::Off => {
            warn!(
                "record_log checkpoints are off: this deployment runs KMS and names no \
                 PIERRE_CHECKPOINT_SIGNING_KEY (apply dravr-chantier \
                 infra/modules/kms checkpoint_signer)"
            );
            return Ok(None);
        }
        SignerChoice::Refused => {
            return Err(AppError::config(format!(
                "this deployment runs on Cloud Run and names neither {KMS_KEY_RESOURCE_ENV} nor \
                 {CHECKPOINT_SIGNING_KEY_ENV}: record_log checkpoints are never signed by a \
                 local key there"
            )));
        }
        SignerChoice::Local => {
            info!("record_log checkpoints are signed by a local key (no KMS)");
            Arc::new(LocalSigner::derived(keyed)?)
        }
    };
    let keys = CheckpointKeys::of(signer.as_ref(), mldsa44_key(mldsa44).await?)?;
    publish_into(&PUBLISHED_KEYS, &keys)?;
    Ok(Some(signer))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use dravr_tronc::dates::Timestamp;
    use pierre_database::backends::shared::keyring::Keyring;
    use pierre_test_support::db::{create_test_db, create_test_db_with_key};
    use ring::signature::{UnparsedPublicKey, ED25519};

    use super::*;

    /// The identity the local seed is derived from.
    ///
    /// The message is a persisted value, written as a literal: a local deployment's checkpoint key
    /// is this derivation's, so a change to the bytes the code reads changes the key, and this pins
    /// them.
    fn seed_identity(keyed: &PlatformKeyed) -> [u8; 32] {
        keyed
            .identity_of(IndexDomain::CheckpointSeed, b"dravr.ai/barrage-log")
            .unwrap()
    }

    #[tokio::test]
    async fn a_backend_identity_is_32_raw_bytes_stable_per_key() {
        let database = create_test_db().await.unwrap();
        let keyed = PlatformKeyed::of(&database);
        let name = keyed.identity(KeyedDomain::BlobName, b"m").unwrap();
        assert_eq!(
            name,
            keyed.identity(KeyedDomain::BlobName, b"m").unwrap(),
            "bug: one message names differently twice"
        );
        assert_ne!(
            name,
            keyed.identity(KeyedDomain::AppleRecordId, b"m").unwrap(),
            "bug: two domains share an identity"
        );
        assert_eq!(
            BASE64.encode(name),
            keyed.mac(KeyedDomain::BlobName, b"m").unwrap().0,
            "bug: on main the primary is the first version, so an identity is the digest's bytes"
        );
        let same_key = PlatformKeyed::of(&create_test_db().await.unwrap());
        assert_eq!(
            same_key.identity(KeyedDomain::BlobName, b"m").unwrap(),
            name,
            "bug: one Index key names differently in two handles"
        );
        let other_key = PlatformKeyed::of(&create_test_db_with_key(vec![7_u8; 32]).await.unwrap());
        assert_ne!(
            other_key.identity(KeyedDomain::BlobName, b"m").unwrap(),
            name,
            "bug: an identity does not depend on the Index key"
        );
    }

    #[tokio::test]
    async fn a_backend_identity_stays_put_when_the_index_primary_rotates() {
        let v1 = vec![7_u8; 32];
        let database = create_test_db_with_key(v1.clone()).await.unwrap();
        let keyed = PlatformKeyed::of(&database);
        let name = keyed.identity(KeyedDomain::BlobName, b"m").unwrap();
        let digest = keyed.mac(KeyedDomain::BlobName, b"m").unwrap().0;

        let rotated = Keyring::new(
            BTreeMap::from([(1, v1.clone())]),
            1,
            BTreeMap::from([(1, v1), (2, vec![8_u8; 32])]),
            2,
            1,
            true,
        )
        .unwrap();
        database.keyring().install(rotated, Timestamp::now());

        assert_ne!(
            keyed.mac(KeyedDomain::BlobName, b"m").unwrap().0,
            digest,
            "bug: a new digest is not written under the rotated Index primary"
        );
        assert_eq!(
            keyed.identity(KeyedDomain::BlobName, b"m").unwrap(),
            name,
            "bug: an identity moved with the Index primary"
        );
    }

    #[test]
    fn an_ephemeral_identity_is_the_raw_tag_its_digest_encodes() {
        let keyed = PlatformKeyed::ephemeral();
        let name = keyed.identity(KeyedDomain::BlobName, b"m").unwrap();
        assert_eq!(
            name,
            keyed.identity(KeyedDomain::BlobName, b"m").unwrap(),
            "bug: one message names differently twice"
        );
        assert_eq!(
            hex::encode(name),
            keyed.mac(KeyedDomain::BlobName, b"m").unwrap().0,
            "bug: an ephemeral identity is not the tag its digest encodes"
        );
        assert_ne!(
            PlatformKeyed::ephemeral()
                .identity(KeyedDomain::BlobName, b"m")
                .unwrap(),
            name,
            "bug: two processes share an ephemeral key"
        );
    }

    #[tokio::test]
    async fn the_local_seed_is_derived_from_the_identity_not_the_primary() {
        let database = create_test_db().await.unwrap();
        let keyed = PlatformKeyed::of(&database);
        let seed = keyed.local_seed().unwrap();
        assert_eq!(
            seed,
            seed_of(&seed_identity(&keyed)),
            "bug: the local seed is not derived from the checkpoint identity"
        );
        assert_eq!(
            seed,
            PlatformKeyed::of(&database).local_seed().unwrap(),
            "bug: one Index key derives two local seeds"
        );
        let first = LocalSigner::derived(&keyed).unwrap();
        let again = LocalSigner::derived(&PlatformKeyed::of(&database)).unwrap();
        assert_eq!(
            first.public_key(),
            again.public_key(),
            "bug: one Index key derives two checkpoint keys"
        );
        let ephemeral = PlatformKeyed::ephemeral();
        assert_eq!(
            ephemeral.local_seed().unwrap(),
            seed_of(&seed_identity(&ephemeral)),
            "bug: an ephemeral local seed is not derived from its identity"
        );
    }

    #[test]
    fn the_checkpoint_did_names_the_issuer_host_and_encodes_a_port() {
        assert_eq!(
            checkpoint_did("https://api.dravr.ai").as_deref(),
            Some("did:web:api.dravr.ai"),
            "bug: the issuer host is not the did"
        );
        assert_eq!(
            checkpoint_did("http://localhost:8081/").as_deref(),
            Some("did:web:localhost%3A8081"),
            "bug: a port is not percent-encoded"
        );
        assert_eq!(
            checkpoint_did("not a url"),
            None,
            "bug: a non-URL made a did"
        );
        assert_eq!(
            checkpoint_key_id("https://api.dravr.ai", CHECKPOINT_KID).as_deref(),
            Some("did:web:api.dravr.ai#checkpoint"),
            "bug: the key id is not the did's checkpoint method"
        );
        assert_eq!(
            checkpoint_key_id("http://localhost:8081/", "checkpoint-mldsa44-1").as_deref(),
            Some("did:web:localhost%3A8081#checkpoint-mldsa44-1"),
            "bug: the key id does not name the kid it is given"
        );
    }

    /// Every row of the signer choice: (KMS resource, signing key, on Cloud
    /// Run) → the signer.
    #[test]
    fn the_signer_choice_follows_kms_and_refuses_a_local_key_on_cloud_run() {
        let kms = |version: &str| SignerChoice::Kms(version.to_owned());
        let rows = [
            (
                Some("projects/p/keyRings/r/cryptoKeys/k"),
                None,
                false,
                SignerChoice::Off,
            ),
            (Some(""), Some("  "), false, SignerChoice::Off),
            (Some("projects/p"), Some(" v1 "), false, kms("v1")),
            (None, None, false, SignerChoice::Local),
            (None, Some(""), false, SignerChoice::Local),
            (None, Some("v1"), false, kms("v1")),
            (None, None, true, SignerChoice::Refused),
            (None, Some("  "), true, SignerChoice::Refused),
            (
                Some("projects/p/keyRings/r/cryptoKeys/k"),
                None,
                true,
                SignerChoice::Off,
            ),
            (Some(""), None, true, SignerChoice::Off),
            (None, Some("v1"), true, kms("v1")),
            (Some("projects/p"), Some("v1"), true, kms("v1")),
        ];
        for (kms_resource, signing_key, on_cloud_run, expected) in rows {
            assert_eq!(
                select_signer(kms_resource, signing_key, on_cloud_run),
                expected,
                "bug: KMS resource {kms_resource:?}, signing key {signing_key:?}, \
                 on Cloud Run {on_cloud_run} chose another signer"
            );
        }
    }

    #[test]
    fn the_mldsa44_key_is_read_only_beside_the_kms_signer() {
        let kms = SignerChoice::Kms("v1".to_owned());
        assert_eq!(
            mldsa44_version(&kms, Some(" projects/p/cryptoKeyVersions/1 ")).ok(),
            Some(Some("projects/p/cryptoKeyVersions/1")),
            "bug: the ML-DSA-44 key named beside the KMS signer is not read"
        );
        for named in [None, Some(""), Some("  ")] {
            assert_eq!(
                mldsa44_version(&kms, named).ok(),
                Some(None),
                "bug: {named:?} named an ML-DSA-44 key"
            );
        }
        for choice in [
            SignerChoice::Local,
            SignerChoice::Off,
            SignerChoice::Refused,
        ] {
            let refused = mldsa44_version(&choice, Some("projects/p/cryptoKeyVersions/1"));
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains(CHECKPOINT_SIGNING_KEY_PQ_ENV)),
                "bug: an ML-DSA-44 key named under {choice:?} did not fail the boot: \
                 {refused:?}"
            );
            assert!(
                mldsa44_version(&choice, None).is_ok_and(|named| named.is_none()),
                "bug: no ML-DSA-44 key named under {choice:?} failed the boot"
            );
        }
    }

    /// The kid of each key, wire values a verifier pins and `#checkpoint`
    /// already inside every issued receipt, and the map back to a C2SP key.
    #[test]
    fn each_checkpoint_key_has_its_kid_and_each_kid_maps_back() {
        let local = LocalSigner::random().unwrap();
        assert_eq!(
            ed25519_kid_of(&local).ok(),
            Some("checkpoint-local"),
            "bug: the local key is not published as #checkpoint-local"
        );
        assert_eq!(
            mldsa44_kid("projects/p/locations/l/keyRings/r/cryptoKeys/k/cryptoKeyVersions/1")
                .ok()
                .as_deref(),
            Some("checkpoint-mldsa44-1"),
            "bug: the ML-DSA-44 key version 1 is not #checkpoint-mldsa44-1"
        );
        for not_a_version in [
            "projects/p/cryptoKeys/k",
            "projects/p/cryptoKeyVersions/",
            "projects/p/cryptoKeyVersions/v1",
        ] {
            assert!(
                mldsa44_kid(not_a_version).is_err(),
                "bug: `{not_a_version}` made an ML-DSA-44 kid"
            );
        }
        let rows = [
            (
                "checkpoint",
                "dravr.ai/barrage-log/v2",
                Some(("dravr.ai/barrage-log/v2", SignatureAlg::Ed25519)),
            ),
            (
                "did:web:api.dravr.ai#checkpoint",
                "dravr.ai/barrage-log",
                Some(("dravr.ai/barrage-log", SignatureAlg::Ed25519)),
            ),
            ("checkpoint", "example.com/log", None),
            (
                "checkpoint-local",
                "dravr.ai/barrage-log/v2",
                Some(("dravr.ai/barrage-log-local", SignatureAlg::Ed25519)),
            ),
            (
                "checkpoint-mldsa44-1",
                "dravr.ai/barrage-log/v2",
                Some(("dravr.ai/barrage-log/v2", SignatureAlg::MlDsa44)),
            ),
            ("checkpoint-mldsa44-", "dravr.ai/barrage-log/v2", None),
            ("checkpoint-mldsa44-x", "dravr.ai/barrage-log/v2", None),
            ("checkpoint-ed25519-v1", "dravr.ai/barrage-log/v2", None),
        ];
        for (kid, origin, expected) in rows {
            assert_eq!(
                key_of_kid(kid, origin),
                expected,
                "bug: kid `{kid}` over origin `{origin}` maps to another key"
            );
        }
    }

    /// A signer of another algorithm, for the Ed25519-only guards.
    struct MlDsaShaped;

    #[async_trait]
    impl Signer for MlDsaShaped {
        fn key_name(&self) -> &str {
            CHECKPOINT_ORIGIN
        }

        fn alg(&self) -> SignatureAlg {
            SignatureAlg::MlDsa44
        }

        fn public_key(&self) -> &[u8] {
            &[0; 1312]
        }

        async fn sign(&self, message: &[u8]) -> Result<Vec<u8>, BarrageError> {
            Err(BarrageError::invalid(
                "signer",
                format!("this fake signs nothing, {} bytes offered", message.len()),
            ))
        }
    }

    /// The ML-DSA-44 key `published` names, under the v2 origin.
    fn mldsa44_published() -> PublishedKey {
        PublishedKey {
            key: NoteKey {
                name: CHECKPOINT_ORIGIN.to_owned(),
                alg: SignatureAlg::MlDsa44,
                public_key: vec![6; 1312],
            },
            kid: "checkpoint-mldsa44-1".to_owned(),
        }
    }

    #[test]
    fn the_known_set_holds_the_mldsa44_key_and_the_required_set_does_not() {
        let signer = LocalSigner::random().unwrap();
        let keys = CheckpointKeys::of(&signer, Some(mldsa44_published())).unwrap();
        let ed25519 = NoteKey::of(&signer);
        let mldsa44 = mldsa44_published().key;
        assert!(
            keys.required
                .same_as(&KeySet::require_all(vec![ed25519.clone()])),
            "bug: the set in force is not the Ed25519 signer's key alone: {:?}",
            keys.required
        );
        assert!(
            keys.known
                .same_as(&KeySet::require_all(vec![ed25519.clone(), mldsa44.clone()])),
            "bug: the known set does not hold both keys: {:?}",
            keys.known
        );
        let kids: Vec<&str> = keys
            .published
            .iter()
            .map(|each| each.kid.as_str())
            .collect();
        assert_eq!(
            kids,
            ["checkpoint-local", "checkpoint-mldsa44-1"],
            "bug: the published keys are not the Ed25519 key first, each with its kid"
        );
        assert_eq!(
            keys.published
                .iter()
                .map(|each| &each.key)
                .collect::<Vec<_>>(),
            [&ed25519, &mldsa44],
            "bug: a published key is not the key its kid names"
        );
        let alone = CheckpointKeys::of(&signer, None).unwrap();
        assert!(
            alone.known.same_as(&alone.required) && alone.published.len() == 1,
            "bug: without an ML-DSA-44 key the known set is not the set in force: {alone:?}"
        );
        assert!(
            CheckpointKeys::of(&MlDsaShaped, None).is_err(),
            "bug: an ML-DSA-44 signer was taken as the Ed25519 key in force"
        );
    }

    #[tokio::test]
    async fn a_local_signature_verifies_under_its_public_key() {
        let signer = LocalSigner::random().unwrap();
        let signature = signer.sign(b"note").await.unwrap();
        assert!(
            UnparsedPublicKey::new(&ED25519, signer.public_key())
                .verify(b"note", &signature)
                .is_ok(),
            "bug: a local signature does not verify under its own key"
        );
        assert_eq!(
            signer.key_name(),
            LOCAL_KEY_NAME,
            "bug: a local key is named like the KMS key"
        );
    }

    #[test]
    fn ephemeral_digests_are_stable_per_domain_and_message() {
        let keyed = PlatformKeyed::ephemeral();
        let a = keyed.mac(KeyedDomain::LogRecord, b"m").unwrap();
        assert_eq!(
            a,
            keyed.mac(KeyedDomain::LogRecord, b"m").unwrap(),
            "bug: one message keys differently twice"
        );
        assert_ne!(
            a,
            keyed.mac(KeyedDomain::ErasedActivity, b"m").unwrap(),
            "bug: two domains share a digest"
        );
        let [x, y] = keyed.lookup(KeyedDomain::LogRecord, b"m").unwrap();
        assert_eq!(
            [x, y],
            [a.clone(), a],
            "bug: the write digest is not looked up"
        );
        let other = PlatformKeyed::ephemeral();
        assert_ne!(
            other.mac(KeyedDomain::LogRecord, b"m").unwrap(),
            keyed.mac(KeyedDomain::LogRecord, b"m").unwrap(),
            "bug: two processes share an ephemeral key"
        );
    }

    /// The key set a process signs with, offered again (a second boot path, a
    /// retry), stays published and is no error.
    #[test]
    fn the_same_checkpoint_key_set_offered_again_is_a_no_op() {
        let slot = OnceLock::new();
        let signer = LocalSigner::random().unwrap();
        let keys = CheckpointKeys::of(&signer, Some(mldsa44_published())).unwrap();
        publish_into(&slot, &keys).unwrap();
        assert!(
            publish_into(
                &slot,
                &CheckpointKeys::of(&signer, Some(mldsa44_published())).unwrap()
            )
            .is_ok(),
            "bug: the published key set offered again is refused"
        );
        assert_eq!(
            slot.get(),
            Some(&keys),
            "bug: the published key set changed"
        );
    }

    /// A second, different key set is refused loudly and the first stays published: did.json never
    /// names keys the process does not sign with unnoticed.
    ///
    /// A set that differs only by the ML-DSA-44 key is another set.
    #[test]
    fn a_second_different_checkpoint_key_set_is_refused() {
        let slot = OnceLock::new();
        let first = LocalSigner::random().unwrap();
        let keys = CheckpointKeys::of(&first, None).unwrap();
        publish_into(&slot, &keys).unwrap();
        let others = [
            CheckpointKeys::of(&LocalSigner::random().unwrap(), None).unwrap(),
            CheckpointKeys::of(&first, Some(mldsa44_published())).unwrap(),
        ];
        for other in &others {
            let refused = publish_into(&slot, other);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("a second checkpoint key set")),
                "bug: a second checkpoint key set is published silently: {refused:?}"
            );
        }
        assert_eq!(
            slot.get(),
            Some(&keys),
            "bug: a second key set replaced the first"
        );
    }
}
