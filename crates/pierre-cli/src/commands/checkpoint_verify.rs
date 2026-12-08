// ABOUTME: Checkpoint-note trust for pierre-cli: the keys pinned out of band, the key set in force for a note, and its graded result
// ABOUTME: Shared by `deletion verify-receipts` and `export verify`; Ed25519 is checked with ring, ML-DSA-44 with aws-lc-rs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Whom a signed checkpoint note is trusted to come from (carnet#1959 §2.8).
//!
//! Barrage checks a note against a key set and an exported log against the
//! set in force for its note; which set to trust is the verifier's call, and
//! this module makes it. A key is trusted when it was pinned out of band:
//! `--pin <kid>=<base64>`, `--pin-did <saved did.json>`, or
//! `--pin-fingerprint <kid>=<hex SHA-256>` checked against the key the
//! source itself carries. Kids are `/.well-known/did.json`'s fragments,
//! mapped to C2SP key names by `barrage_keys::key_of_kid`.
//!
//! No key transition statement is read, so the set in force for every note
//! is the original Ed25519 key, `#checkpoint`, alone: a hybrid note's
//! ML-DSA-44 line is outside it, and ignored as C2SP ignores an unknown
//! key's line. Each result is graded:
//!
//! - **classically authentic**: every check passed under the set in force,
//!   and `#checkpoint` was pinned out of band. Authenticity rests on Ed25519.
//! - **integrity only, not authenticity**: every check passed, but nothing
//!   was pinned, so the key came from the source being checked.
//! - **fails**: anything else, with the reason.
//!
//! The fourth grade, post-quantum authentic, needs a statement that puts an
//! ML-DSA-44 key in force; an export carrying any statement is refused
//! (`export verify`), so no result reaches it here.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use aws_lc_rs::signature::{UnparsedPublicKey as MlDsaPublicKey, ML_DSA_44};
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine as _;
use clap::Args;
use dravr_barrage::digest::Sha256;
use dravr_barrage::keyed::SignatureAlg;
use dravr_barrage::record_log::checkpoint::{self, ExportVerification, KeySet, LogProof, NoteKey};
use dravr_barrage::record_log::entry::LogEntry;
use pierre_core::errors::{AppError, AppResult};
use pierre_services::barrage_keys::{self, CHECKPOINT_KID, CHECKPOINT_ORIGIN};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde_json::Value;

/// The key flags `deletion verify-receipts` and `export verify` share: the
/// checkpoint keys trusted, taken out of band rather than from the source
/// being checked.
#[derive(Debug, Args)]
pub(crate) struct PinArgs {
    /// Pin a checkpoint key: `<kid>=<base64 public key>`, the kid as the
    /// server's did.json names it (`checkpoint`, `checkpoint-mldsa44-1`).
    /// Repeatable
    #[arg(long = "pin", value_name = "KID=BASE64")]
    pub(crate) pin: Vec<String>,

    /// Pin every checkpoint key of a did.json saved out of band
    /// (`/.well-known/did.json`)
    #[arg(long = "pin-did", value_name = "FILE")]
    pub(crate) pin_did: Option<PathBuf>,

    /// Pin a checkpoint key by the hex SHA-256 of its public bytes:
    /// `<kid>=<hex>`, checked against the key the source carries. Repeatable
    #[arg(long = "pin-fingerprint", value_name = "KID=HEX")]
    pub(crate) pin_fingerprint: Vec<String>,
}

/// A checkpoint key under its kid fragment: `checkpoint`,
/// `checkpoint-local` or `checkpoint-mldsa44-<v>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KidKey {
    /// The kid fragment.
    kid: String,
    /// The raw public key: 32 bytes for Ed25519, 1312 for ML-DSA-44.
    public_key: Vec<u8>,
}

impl KidKey {
    /// `public_key` under `kid` (a fragment, or a whole `did:web:…#kid`
    /// method id), when the checkpoint key published under that kid is of an
    /// algorithm whose keys have its length.
    ///
    /// # Errors
    ///
    /// The reason, when no checkpoint key is published under `kid` or the
    /// key is not its algorithm's length.
    fn checked(kid: &str, public_key: Vec<u8>) -> Result<Self, String> {
        let kid = fragment(kid);
        let alg =
            kid_alg(kid).ok_or_else(|| format!("no checkpoint key is published under #{kid}"))?;
        if public_key.len() != alg.public_key_len() {
            return Err(format!(
                "#{kid} takes a {alg} key of {} bytes, not {}",
                alg.public_key_len(),
                public_key.len()
            ));
        }
        Ok(Self {
            kid: kid.to_owned(),
            public_key,
        })
    }
}

/// The kid fragment of `kid`, a fragment or a whole method id
/// (`did:web:<host>#<fragment>`).
fn fragment(kid: &str) -> &str {
    kid.rsplit_once('#').map_or(kid, |(_, fragment)| fragment)
}

/// The algorithm of the checkpoint key published under the kid fragment
/// `kid`; `None` for a kid no checkpoint key has. Every kid names a key of a
/// v2 note, so the v2 origin resolves them all.
fn kid_alg(kid: &str) -> Option<SignatureAlg> {
    barrage_keys::key_of_kid(kid, CHECKPOINT_ORIGIN).map(|(_, alg)| alg)
}

/// The JWK key type a checkpoint key of `alg` is published as in did.json,
/// and the member holding its raw public key (base64url): OKP `x` for
/// Ed25519, AKP `pub` for ML-DSA-44.
const fn jwk_shape(alg: SignatureAlg) -> Option<(&'static str, &'static str)> {
    match alg {
        SignatureAlg::Ed25519 => Some(("OKP", "x")),
        SignatureAlg::MlDsa44 => Some(("AKP", "pub")),
        _ => None,
    }
}

/// The checkpoint keys a did.json `document` publishes, by kid. A method
/// under a kid no checkpoint key has is not a checkpoint key, and is skipped.
///
/// # Errors
///
/// The reason, when `document` lists no verification methods, a method has
/// no id, or a checkpoint key's method is not the JWK its algorithm is
/// published as.
pub(crate) fn did_keys(document: &Value) -> Result<Vec<KidKey>, String> {
    let methods = document
        .get("verificationMethod")
        .and_then(Value::as_array)
        .ok_or_else(|| "it has no verificationMethod list".to_owned())?;
    let mut keys = Vec::new();
    for method in methods {
        let id = method
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "a verification method has no id".to_owned())?;
        let kid = fragment(id);
        let Some(alg) = kid_alg(kid) else {
            continue;
        };
        let (kty, member) = jwk_shape(alg)
            .ok_or_else(|| format!("#{kid} is a {alg} key, which this pierre-cli cannot read"))?;
        let jwk = method
            .get("publicKeyJwk")
            .ok_or_else(|| format!("#{kid} has no publicKeyJwk"))?;
        if jwk.get("kty").and_then(Value::as_str) != Some(kty) {
            return Err(format!("#{kid}'s publicKeyJwk is not a {kty} key"));
        }
        let encoded = jwk
            .get(member)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("#{kid}'s publicKeyJwk has no `{member}`"))?;
        let public_key = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|e| format!("#{kid}'s `{member}` is not base64url: {e}"))?;
        keys.push(KidKey::checked(kid, public_key)?);
    }
    Ok(keys)
}

/// The checkpoint keys of the did.json saved at `path`.
///
/// # Errors
///
/// An invalid-input error when the file cannot be read, is not JSON, is not
/// a did.json of checkpoint keys, or publishes none.
fn did_file_keys(path: &Path) -> AppResult<Vec<KidKey>> {
    let shown = path.display();
    let text = fs::read_to_string(path)
        .map_err(|e| AppError::invalid_input(format!("--pin-did {shown}: {e}")))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::invalid_input(format!("--pin-did {shown}: not JSON: {e}")))?;
    let keys = did_keys(&document)
        .map_err(|why| AppError::invalid_input(format!("--pin-did {shown}: {why}")))?;
    if keys.is_empty() {
        return Err(AppError::invalid_input(format!(
            "--pin-did {shown}: it publishes no checkpoint key"
        )));
    }
    Ok(keys)
}

/// `raw`, a `<kid>=<value>` flag value, split at its first `=`, so a base64
/// value keeps its padding.
///
/// # Errors
///
/// An invalid-input error naming `flag` when either side is missing.
fn split_pin<'raw>(flag: &str, raw: &'raw str) -> AppResult<(&'raw str, &'raw str)> {
    raw.split_once('=')
        .filter(|(kid, value)| !kid.is_empty() && !value.is_empty())
        .ok_or_else(|| AppError::invalid_input(format!("{flag} `{raw}` is not <kid>=<value>")))
}

/// The keys pinned out of band, parsed and checked.
#[derive(Debug, Default)]
pub(crate) struct Pins {
    /// Keys pinned outright (`--pin`, `--pin-did`).
    keys: Vec<KidKey>,
    /// Keys pinned by fingerprint (`--pin-fingerprint`), by kid fragment.
    fingerprints: Vec<(String, Sha256)>,
}

impl Pins {
    /// The pins `args` names.
    ///
    /// # Errors
    ///
    /// An invalid-input error naming the flag, when a value is malformed,
    /// names a kid no checkpoint key has, is not that key's length, or
    /// contradicts another pin under the same kid; or when the `--pin-did`
    /// file cannot be read as a did.json of checkpoint keys.
    pub(crate) fn from_args(args: &PinArgs) -> AppResult<Self> {
        let mut pins = Self::default();
        for raw in &args.pin {
            let (kid, encoded) = split_pin("--pin", raw)?;
            let public_key = BASE64.decode(encoded).map_err(|e| {
                AppError::invalid_input(format!("--pin {kid}: the public key is not base64: {e}"))
            })?;
            let key = KidKey::checked(kid, public_key)
                .map_err(|why| AppError::invalid_input(format!("--pin {kid}: {why}")))?;
            pins.add_key("--pin", key)?;
        }
        if let Some(path) = &args.pin_did {
            for key in did_file_keys(path)? {
                pins.add_key("--pin-did", key)?;
            }
        }
        for raw in &args.pin_fingerprint {
            let (kid, hex) = split_pin("--pin-fingerprint", raw)?;
            pins.add_fingerprint(kid, hex)?;
        }
        Ok(pins)
    }

    /// Pin `key`; the same key pinned again under its kid is a no-op.
    ///
    /// # Errors
    ///
    /// An invalid-input error naming `flag` when another key is pinned under
    /// the same kid.
    fn add_key(&mut self, flag: &str, key: KidKey) -> AppResult<()> {
        if let Some(held) = self.keys.iter().find(|held| held.kid == key.kid) {
            if held.public_key == key.public_key {
                return Ok(());
            }
            return Err(AppError::invalid_input(format!(
                "{flag}: another key is already pinned under #{}",
                key.kid
            )));
        }
        self.keys.push(key);
        Ok(())
    }

    /// Pin the key under `kid` by `hex`, the SHA-256 of its public bytes.
    ///
    /// # Errors
    ///
    /// An invalid-input error when `kid` names no checkpoint key, `hex` is
    /// not a SHA-256, or another fingerprint is pinned under the same kid.
    fn add_fingerprint(&mut self, kid: &str, hex: &str) -> AppResult<()> {
        let kid = fragment(kid);
        if kid_alg(kid).is_none() {
            return Err(AppError::invalid_input(format!(
                "--pin-fingerprint {kid}: no checkpoint key is published under #{kid}"
            )));
        }
        let fingerprint = Sha256::parse_hex(&hex.to_ascii_lowercase()).map_err(|_| {
            AppError::invalid_input(format!(
                "--pin-fingerprint {kid}: `{hex}` is not the hex SHA-256 of a public key"
            ))
        })?;
        if let Some((_, held)) = self.fingerprints.iter().find(|(held, _)| held == kid) {
            if *held == fingerprint {
                return Ok(());
            }
            return Err(AppError::invalid_input(format!(
                "--pin-fingerprint: another fingerprint is already pinned under #{kid}"
            )));
        }
        self.fingerprints.push((kid.to_owned(), fingerprint));
        Ok(())
    }

    /// The key pinned outright under `kid`.
    fn key(&self, kid: &str) -> Option<&[u8]> {
        self.keys
            .iter()
            .find(|key| key.kid == kid)
            .map(|key| key.public_key.as_slice())
    }

    /// The fingerprint pinned under `kid`.
    fn fingerprint(&self, kid: &str) -> Option<Sha256> {
        self.fingerprints
            .iter()
            .find(|(held, _)| held == kid)
            .map(|(_, fingerprint)| *fingerprint)
    }

    /// Whether nothing was pinned.
    fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.fingerprints.is_empty()
    }

    /// Whether grading a note needs the `#checkpoint` key the source carries: it supplies the key
    /// when nothing is pinned, and a pinned fingerprint is checked against it.
    ///
    /// A key pinned outright needs none, and pins that name no `#checkpoint` key fail without it.
    pub(crate) fn needs_source(&self) -> bool {
        self.key(CHECKPOINT_KID).is_none()
            && (self.is_empty() || self.fingerprint(CHECKPOINT_KID).is_some())
    }

    /// One line per kid pinned outside the set in force, which no note is
    /// checked against: no key transition statement puts it in force.
    pub(crate) fn outside_force(&self) -> Vec<String> {
        let pinned = self.keys.iter().map(|key| key.kid.as_str());
        let fingerprinted = self.fingerprints.iter().map(|(kid, _)| kid.as_str());
        let mut kids: Vec<&str> = pinned
            .chain(fingerprinted)
            .filter(|kid| *kid != CHECKPOINT_KID)
            .collect();
        kids.sort_unstable();
        kids.dedup();
        kids.into_iter()
            .map(|kid| {
                format!(
                    "Pinned #{kid} is not in force: no key transition statement puts it in force, \
                     so every note is checked against #{CHECKPOINT_KID} alone."
                )
            })
            .collect()
    }
}

/// Check one signature: Ed25519 (RFC 8032) with ring, ML-DSA-44 (FIPS 204,
/// pure, empty context) with aws-lc-rs over the raw 1312-byte key. An
/// algorithm this build does not know verifies nothing.
pub(crate) fn verify_signature(
    alg: SignatureAlg,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> bool {
    match alg {
        SignatureAlg::Ed25519 => UnparsedPublicKey::new(&ED25519, public_key)
            .verify(message, signature)
            .is_ok(),
        SignatureAlg::MlDsa44 => MlDsaPublicKey::new(&ML_DSA_44, public_key)
            .verify(message, signature)
            .is_ok(),
        _ => false,
    }
}

/// The verdict on a checkpoint note, or on an exported log under one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Grade {
    /// Every check passed under the set in force, and `#checkpoint` was
    /// pinned out of band: authenticity rests on Ed25519.
    ClassicallyAuthentic,
    /// Every check passed, under keys the checked source supplied itself.
    IntegrityOnly,
    /// A check failed, or the keys could not be established: why.
    Fails(String),
}

impl fmt::Display for Grade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClassicallyAuthentic => f.write_str("classically authentic"),
            Self::IntegrityOnly => f.write_str("integrity only, not authenticity"),
            Self::Fails(why) => write!(f, "fails: {why}"),
        }
    }
}

/// Where the set in force came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trust {
    /// Pinned out of band.
    Pinned,
    /// Taken from the source being checked.
    Carried,
}

/// The key set a note is checked against, and where it came from.
#[derive(Debug, Clone)]
struct InForce {
    /// The set.
    keys: KeySet,
    /// Where it came from.
    trust: Trust,
}

impl InForce {
    /// The grade of a note, or a log under it, that passed every check
    /// under this set.
    fn grade(&self) -> Grade {
        match self.trust {
            Trust::Pinned => Grade::ClassicallyAuthentic,
            Trust::Carried => Grade::IntegrityOnly,
        }
    }
}

/// The keys the checked source carries itself.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Carried<'src> {
    /// The checkpoint keys the server's `/.well-known/did.json` publishes.
    Did(&'src [KidKey]),
    /// An exported log proof's own key set.
    Proof(&'src KeySet),
}

impl<'src> Carried<'src> {
    /// The source's public key for `#checkpoint`, whose C2SP name for the
    /// note is `name`.
    fn checkpoint_key(self, name: &str) -> Option<&'src [u8]> {
        match self {
            Self::Did(keys) => keys
                .iter()
                .find(|key| key.kid == CHECKPOINT_KID)
                .map(|key| key.public_key.as_slice()),
            Self::Proof(set) => set
                .keys
                .iter()
                .find(|key| key.name == name && key.alg == SignatureAlg::Ed25519)
                .map(|key| key.public_key.as_slice()),
        }
    }
}

/// The set in force for a note of `origin`, and whether it was pinned.
///
/// Before any key transition statement it is `#checkpoint` alone: the key
/// pinned outright; else the key `carried` holds, when it matches the
/// pinned fingerprint. With nothing pinned it is what the source puts
/// forward: the did.json's `#checkpoint` key, or a proof's own set.
///
/// # Errors
///
/// The reason, when a pin was given but none names `#checkpoint`, `origin`
/// names no `#checkpoint` key, or the key it needs is not carried or does
/// not match its fingerprint.
fn in_force(origin: &str, pins: &Pins, carried: Option<Carried<'_>>) -> Result<InForce, String> {
    if let Some(Carried::Proof(keys)) = carried.filter(|_| pins.is_empty()) {
        return Ok(InForce {
            keys: keys.clone(),
            trust: Trust::Carried,
        });
    }
    let (name, alg) = barrage_keys::key_of_kid(CHECKPOINT_KID, origin)
        .ok_or_else(|| format!("a note of origin `{origin}` has no #{CHECKPOINT_KID} key"))?;
    let carried_key = || {
        carried
            .and_then(|source| source.checkpoint_key(name))
            .ok_or_else(|| format!("the source carries no #{CHECKPOINT_KID} key"))
    };
    let (public_key, trust) = if let Some(pinned) = pins.key(CHECKPOINT_KID) {
        (pinned, Trust::Pinned)
    } else if let Some(fingerprint) = pins.fingerprint(CHECKPOINT_KID) {
        let held = carried_key()?;
        let held_fingerprint = Sha256::of(held);
        if held_fingerprint != fingerprint {
            return Err(format!(
                "the #{CHECKPOINT_KID} key the source carries has fingerprint \
                 {held_fingerprint}, not the pinned {fingerprint}"
            ));
        }
        (held, Trust::Pinned)
    } else if pins.is_empty() {
        (carried_key()?, Trust::Carried)
    } else {
        return Err(format!(
            "no pin names #{CHECKPOINT_KID}, the key every note is checked against \
             before a key transition statement"
        ));
    };
    Ok(InForce {
        keys: KeySet::require_all(vec![NoteKey {
            name: name.to_owned(),
            alg,
            public_key: public_key.to_vec(),
        }]),
        trust,
    })
}

/// The grade of `note`, a signed checkpoint note said to state a tree of
/// `size` leaves with head `root_hex` (lowercase hex), checked against the
/// set in force for it.
pub(crate) fn grade_note(
    note: &str,
    size: u64,
    root_hex: &str,
    pins: &Pins,
    carried: Option<Carried<'_>>,
) -> Grade {
    let origin = match checkpoint::note_origin_and_size(note) {
        Ok((origin, _)) => origin,
        Err(e) => return Grade::Fails(e.to_string()),
    };
    let set = match in_force(&origin, pins, carried) {
        Ok(set) => set,
        Err(why) => return Grade::Fails(why),
    };
    let verified = match checkpoint::verify_note(note, &set.keys, &verify_signature) {
        Ok(verified) => verified,
        Err(e) => return Grade::Fails(e.to_string()),
    };
    if verified.size != size {
        return Grade::Fails(format!(
            "the note signs a tree of {} leaves, not {size}",
            verified.size
        ));
    }
    let signed_root = verified.root.to_hex();
    if signed_root != root_hex {
        return Grade::Fails(format!(
            "the note signs the tree head {signed_root}, not {root_hex}"
        ));
    }
    set.grade()
}

/// Verify an exported log, `entries` under `proof`, against the set in
/// force for the proof's note, and grade it.
///
/// # Errors
///
/// The reason, when the set in force cannot be established or a check of
/// barrage's `verify_export` fails.
pub(crate) fn verify_log(
    entries: &[LogEntry],
    proof: &LogProof,
    pins: &Pins,
) -> Result<(Grade, ExportVerification), String> {
    let (origin, _) = checkpoint::note_origin_and_size(&proof.note).map_err(|e| e.to_string())?;
    let set = in_force(&origin, pins, Some(Carried::Proof(&proof.keys)))?;
    // With no statement read, one set is in force at every size of the
    // note's origin, and none at any other origin.
    let in_force_at = |stated: &str, _: u64| (stated == origin).then(|| set.keys.clone());
    let verified = checkpoint::verify_export(entries, proof, &in_force_at, &verify_signature)
        .map_err(|e| e.to_string())?;
    Ok((set.grade(), verified))
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    use dravr_barrage::digest::Sha256;
    use dravr_barrage::keyed::SignatureAlg;
    use dravr_barrage::record_log::checkpoint::{self, KeySet, NoteKey, NoteSignature};
    use pierre_services::barrage_keys::CHECKPOINT_ORIGIN;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::{json, Value};

    use super::{did_keys, grade_note, verify_signature, Carried, Grade, PinArgs, Pins};

    // Read as data: the real Cloud KMS ML-DSA-44 signature of spike 1a,
    // which this crate never produces itself (see the fixtures' README).
    const PQ_PUBLIC_KEY: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/mldsa44/pk.raw"
    ));
    const PQ_MESSAGE: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/mldsa44/subtree.bin"
    ));
    const PQ_SIGNATURE: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/mldsa44/subtree.sig"
    ));
    const PQ_SIGNED_AT: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/mldsa44/ts.txt"
    ));

    /// The tree size the spike's subtree message states.
    const SPIKE_SIZE: u64 = 42;

    fn spike_root() -> Sha256 {
        Sha256::of(b"spike root")
    }

    fn signed_at() -> u64 {
        PQ_SIGNED_AT.trim().parse().unwrap()
    }

    fn ed_pair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
    }

    fn ed_key(pair: &Ed25519KeyPair) -> NoteKey {
        NoteKey {
            name: CHECKPOINT_ORIGIN.to_owned(),
            alg: SignatureAlg::Ed25519,
            public_key: pair.public_key().as_ref().to_vec(),
        }
    }

    fn pq_key() -> NoteKey {
        NoteKey {
            name: CHECKPOINT_ORIGIN.to_owned(),
            alg: SignatureAlg::MlDsa44,
            public_key: PQ_PUBLIC_KEY.to_vec(),
        }
    }

    /// The spike's checkpoint as a hybrid note: an Ed25519 line by `pair`
    /// over its body, then the KMS ML-DSA-44 line.
    fn hybrid_note(pair: &Ed25519KeyPair) -> String {
        let body = checkpoint::note_body(CHECKPOINT_ORIGIN, SPIKE_SIZE, &spike_root());
        checkpoint::signed_note(
            &body,
            &[
                NoteSignature {
                    key: ed_key(pair),
                    timestamp: 0,
                    signature: pair.sign(body.as_bytes()).as_ref().to_vec(),
                },
                NoteSignature {
                    key: pq_key(),
                    timestamp: signed_at(),
                    signature: PQ_SIGNATURE.to_vec(),
                },
            ],
        )
        .unwrap()
    }

    fn pins(pin: &[String], fingerprints: &[String]) -> Pins {
        Pins::from_args(&PinArgs {
            pin: pin.to_vec(),
            pin_did: None,
            pin_fingerprint: fingerprints.to_vec(),
        })
        .unwrap()
    }

    fn ed_pin(pair: &Ed25519KeyPair) -> String {
        format!("checkpoint={}", BASE64.encode(pair.public_key().as_ref()))
    }

    /// A did.json as the server publishes it: both checkpoint methods, and a
    /// method of no checkpoint key.
    fn did_document(pair: &Ed25519KeyPair) -> Value {
        json!({
            "id": "did:web:dravr.ai",
            "verificationMethod": [
                {
                    "id": "did:web:dravr.ai#checkpoint",
                    "type": "JsonWebKey2020",
                    "publicKeyJwk": {
                        "kty": "OKP",
                        "crv": "Ed25519",
                        "x": URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
                    },
                },
                {
                    "id": "did:web:dravr.ai#checkpoint-mldsa44-1",
                    "type": "JsonWebKey",
                    "publicKeyJwk": {
                        "kty": "AKP",
                        "alg": "ML-DSA-44",
                        "pub": URL_SAFE_NO_PAD.encode(PQ_PUBLIC_KEY),
                    },
                },
                { "id": "did:web:dravr.ai#something-else", "type": "JsonWebKey2020" },
            ],
        })
    }

    #[test]
    fn the_kms_ml_dsa_signature_verifies_and_a_tampered_message_does_not() {
        let message = checkpoint::subtree_message(
            CHECKPOINT_ORIGIN,
            signed_at(),
            CHECKPOINT_ORIGIN,
            SPIKE_SIZE,
            &spike_root(),
        )
        .unwrap();
        assert_eq!(
            message, PQ_MESSAGE,
            "bug: the fixture is not the subtree message of the note the tests build"
        );
        assert!(
            verify_signature(
                SignatureAlg::MlDsa44,
                PQ_PUBLIC_KEY,
                PQ_MESSAGE,
                PQ_SIGNATURE
            ),
            "bug: the Cloud KMS ML-DSA-44 signature does not verify through aws-lc-rs"
        );
        let mut tampered = PQ_MESSAGE.to_vec();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(
            !verify_signature(
                SignatureAlg::MlDsa44,
                PQ_PUBLIC_KEY,
                &tampered,
                PQ_SIGNATURE
            ),
            "bug: a tampered message verifies"
        );
        let pair = ed_pair(7);
        assert!(
            !verify_signature(
                SignatureAlg::MlDsa44,
                pair.public_key().as_ref(),
                PQ_MESSAGE,
                PQ_SIGNATURE
            ),
            "bug: an Ed25519 key passes for the ML-DSA-44 key"
        );
    }

    #[test]
    fn the_hybrid_note_verifies_under_both_keys_and_under_the_ed25519_key_alone() {
        let pair = ed_pair(7);
        let note = hybrid_note(&pair);
        let both = KeySet::require_all(vec![ed_key(&pair), pq_key()]);
        let read = checkpoint::verify_note(&note, &both, &verify_signature).unwrap();
        assert_eq!(
            (read.size, read.root, read.signed_at),
            (SPIKE_SIZE, spike_root(), Some(signed_at())),
            "bug: the hybrid note does not state the spike's tree"
        );
        let classical = KeySet::require_all(vec![ed_key(&pair)]);
        assert!(
            checkpoint::verify_note(&note, &classical, &verify_signature).is_ok(),
            "bug: the ML-DSA-44 line outside the set is not ignored"
        );
    }

    #[test]
    fn an_ed25519_pin_grades_a_hybrid_note_classically_authentic() {
        let pair = ed_pair(7);
        let note = hybrid_note(&pair);
        let root = spike_root().to_hex();
        assert_eq!(
            grade_note(&note, SPIKE_SIZE, &root, &pins(&[ed_pin(&pair)], &[]), None),
            Grade::ClassicallyAuthentic,
            "bug: a pinned #checkpoint over a hybrid note does not grade classically authentic"
        );
        let fingerprint = format!(
            "checkpoint={}",
            Sha256::of(pair.public_key().as_ref()).to_hex()
        );
        let did = did_keys(&did_document(&pair)).unwrap();
        assert_eq!(
            grade_note(
                &note,
                SPIKE_SIZE,
                &root,
                &pins(&[], &[fingerprint]),
                Some(Carried::Did(&did))
            ),
            Grade::ClassicallyAuthentic,
            "bug: a fingerprint matching the served key does not pin it"
        );
    }

    #[test]
    fn nothing_pinned_grades_integrity_only_from_the_served_key() {
        let pair = ed_pair(7);
        let note = hybrid_note(&pair);
        let root = spike_root().to_hex();
        let did = did_keys(&did_document(&pair)).unwrap();
        assert_eq!(
            grade_note(
                &note,
                SPIKE_SIZE,
                &root,
                &Pins::default(),
                Some(Carried::Did(&did))
            ),
            Grade::IntegrityOnly,
            "bug: a key the server served reads as pinned"
        );
        assert!(
            matches!(
                grade_note(&note, SPIKE_SIZE, &root, &Pins::default(), None),
                Grade::Fails(_)
            ),
            "bug: a note with no key at all passes"
        );
    }

    #[test]
    fn a_forged_note_a_wrong_key_or_a_wrong_anchor_fails() {
        let pair = ed_pair(7);
        let note = hybrid_note(&pair);
        let root = spike_root().to_hex();
        let pinned = pins(&[ed_pin(&pair)], &[]);
        let forged = note.replacen("\n42\n", "\n43\n", 1);
        assert_ne!(forged, note, "bug in the test: the size was not rewritten");
        assert!(
            matches!(
                grade_note(&forged, 43, &root, &pinned, None),
                Grade::Fails(_)
            ),
            "bug: a note whose body was rewritten passes"
        );
        let other = pins(&[ed_pin(&ed_pair(8))], &[]);
        assert!(
            matches!(
                grade_note(&note, SPIKE_SIZE, &root, &other, None),
                Grade::Fails(_)
            ),
            "bug: a note passes under a key that did not sign it"
        );
        assert!(
            matches!(grade_note(&note, 41, &root, &pinned, None), Grade::Fails(_)),
            "bug: an anchor naming another tree size passes"
        );
        let other_root = Sha256::of(b"another root").to_hex();
        assert!(
            matches!(
                grade_note(&note, SPIKE_SIZE, &other_root, &pinned, None),
                Grade::Fails(_)
            ),
            "bug: an anchor naming another tree head passes"
        );
        let wrong = format!("checkpoint={}", Sha256::of(b"not the key").to_hex());
        let did = did_keys(&did_document(&pair)).unwrap();
        let Grade::Fails(why) = grade_note(
            &note,
            SPIKE_SIZE,
            &root,
            &pins(&[], &[wrong]),
            Some(Carried::Did(&did)),
        ) else {
            panic!("bug: a key that does not match its pinned fingerprint passes");
        };
        assert!(
            why.contains("fingerprint"),
            "bug: the reason is not named: {why}"
        );
    }

    #[test]
    fn a_pin_that_names_no_checkpoint_key_in_force_fails_rather_than_trusting_the_source() {
        let pair = ed_pair(7);
        let note = hybrid_note(&pair);
        let pq_only = pins(
            &[format!(
                "checkpoint-mldsa44-1={}",
                BASE64.encode(PQ_PUBLIC_KEY)
            )],
            &[],
        );
        let did = did_keys(&did_document(&pair)).unwrap();
        let grade = grade_note(
            &note,
            SPIKE_SIZE,
            &spike_root().to_hex(),
            &pq_only,
            Some(Carried::Did(&did)),
        );
        assert!(
            matches!(&grade, Grade::Fails(why) if why.contains("#checkpoint")),
            "bug: a pin of a key outside the set in force falls back to the served key: {grade}"
        );
        assert_eq!(
            pq_only.outside_force().len(),
            1,
            "bug: the pinned ML-DSA-44 key is not reported as outside the set in force"
        );
    }

    #[test]
    fn a_did_document_yields_its_checkpoint_keys_by_kid() {
        let pair = ed_pair(7);
        let keys = did_keys(&did_document(&pair)).unwrap();
        let kids: Vec<&str> = keys.iter().map(|key| key.kid.as_str()).collect();
        assert_eq!(
            kids,
            vec!["checkpoint", "checkpoint-mldsa44-1"],
            "bug: a checkpoint method is missed, or another method read as one"
        );
        assert_eq!(
            keys[1].public_key, PQ_PUBLIC_KEY,
            "bug: the AKP `pub` member does not decode to the raw ML-DSA-44 key"
        );
        let mut wrong_type = did_document(&pair);
        wrong_type["verificationMethod"][0]["publicKeyJwk"]["kty"] = json!("AKP");
        assert!(
            did_keys(&wrong_type).is_err(),
            "bug: an Ed25519 key published as another key type is read"
        );
        assert!(
            did_keys(&json!({})).is_err(),
            "bug: a document with no methods reads as one with no key"
        );
    }

    #[test]
    fn a_pin_of_no_checkpoint_kid_a_short_key_or_a_second_key_is_refused() {
        let pair = ed_pair(7);
        let refused = |pin: Vec<String>, fingerprints: Vec<String>| {
            Pins::from_args(&PinArgs {
                pin,
                pin_did: None,
                pin_fingerprint: fingerprints,
            })
            .is_err()
        };
        assert!(
            refused(
                vec![format!("nobody={}", BASE64.encode([1_u8; 32]))],
                vec![]
            ),
            "bug: a kid no checkpoint key has is pinned"
        );
        assert!(
            refused(
                vec![format!("checkpoint={}", BASE64.encode([1_u8; 31]))],
                vec![]
            ),
            "bug: a key of the wrong length is pinned"
        );
        assert!(
            refused(vec![ed_pin(&pair), ed_pin(&ed_pair(8))], vec![]),
            "bug: two keys are pinned under one kid"
        );
        assert!(
            refused(vec!["checkpoint".to_owned()], vec![]),
            "bug: a pin with no value is accepted"
        );
        assert!(
            refused(vec![], vec!["checkpoint=abc".to_owned()]),
            "bug: a fingerprint that is no SHA-256 is accepted"
        );
        let whole_id = format!(
            "did:web:dravr.ai#checkpoint={}",
            BASE64.encode(pair.public_key().as_ref())
        );
        assert_eq!(
            pins(&[whole_id, ed_pin(&pair)], &[]).key("checkpoint"),
            Some(pair.public_key().as_ref()),
            "bug: a whole method id and its fragment pin different kids"
        );
    }
}
