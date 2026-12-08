// ABOUTME: The checkpoint key sets an export's proof is built and checked under: a hybrid note resolves through the known set
// ABOUTME: A proof names the set in force alone; a v1 proof and a one-key v2 export both verify under an Ed25519 key pinned here

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Phase 1d-a of the checkpoint signer's move to post-quantum (carnet#1959).
//!
//! The platform cuts v2 checkpoints signed by its Ed25519 key alone, the set
//! in force (`CheckpointKeys::required`). A stored v2 note may also carry an
//! ML-DSA-44 line by the Cloud KMS key the deployment names, so the set of
//! keys a note may be signed by (`CheckpointKeys::known`) holds that key too:
//! barrage's `athlete_proof` refuses a note with a line by a key outside it.
//! A proof names the set in force, never the known one, so an athlete's
//! verifier checks the Ed25519 line it can pin and ignores the other. An
//! export of the first form (one Ed25519 key, the v1 tree) stays verifiable.

use std::iter;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use dravr_barrage::digest::Sha256;
use dravr_barrage::keyed::{SignatureAlg, Signer};
use dravr_barrage::record_log::checkpoint::{
    note_body, signed_note, verify_export, Anchor, Checkpoint, KeySet, LogProof, NewCheckpoint,
    NoteKey, NoteSignature, TreeLeaf,
};
use dravr_barrage::record_log::entry::LogEntry;
use dravr_barrage::record_log::{all_entries, athlete_proof, cut_checkpoint, merkle, RecordLog};
use dravr_barrage::store::memory::MemoryActivityRecordStore;
use dravr_barrage::{BarrageError, Scope, SourceKey};
use dravr_tronc::dates::Timestamp;
use pierre_services::barrage_keys::{
    memory_records, CheckpointKeys, LocalSigner, PublishedKey, CHECKPOINT_ORIGIN,
};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde_json::Value;
use uuid::Uuid;

/// The key name of the v1 proof barrage captured from 0.37's `athlete_proof`
/// (`tests/fixtures/logproof-v1`), pinned here rather than read from it.
const V1_KEY_NAME: &str = "test.dravr.ai/barrage-log";

/// That proof's Ed25519 public key, base64.
const V1_PUBLIC_KEY: &str = "E6Rkhr1xifZ/sEhgtlH/pDyVLsCWloLvL9OWT27k49A=";

/// The v1 proof, as an export of the first form carries it.
const V1_PROOF: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/logproof-v1/proof.json"
));

/// The log entries that proof covers.
const V1_ENTRIES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/logproof-v1/entries.json"
));

/// An Ed25519 signature check with ring; any other algorithm fails, as a
/// verifier holding no ML-DSA-44 key pins nothing else.
fn ed25519_verify(alg: SignatureAlg, key: &[u8], message: &[u8], sig: &[u8]) -> bool {
    alg == SignatureAlg::Ed25519
        && UnparsedPublicKey::new(&ED25519, key)
            .verify(message, sig)
            .is_ok()
}

/// The ML-DSA-44 key a deployment names, as read from Cloud KMS: published
/// and known, never signed with by the platform.
fn mldsa44_key() -> NoteKey {
    NoteKey {
        name: CHECKPOINT_ORIGIN.to_owned(),
        alg: SignatureAlg::MlDsa44,
        public_key: vec![6; SignatureAlg::MlDsa44.public_key_len()],
    }
}

/// The Cloud KMS Ed25519 key's shape: a ring key signing under the key name
/// `CHECKPOINT_ORIGIN`, as `KmsSigner` does, so its note line shares its name
/// with the ML-DSA-44 line and differs from it by key id alone.
struct OriginSigner(Ed25519KeyPair);

impl OriginSigner {
    fn random() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Self(Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap())
    }
}

#[async_trait]
impl Signer for OriginSigner {
    fn key_name(&self) -> &str {
        CHECKPOINT_ORIGIN
    }

    fn alg(&self) -> SignatureAlg {
        SignatureAlg::Ed25519
    }

    fn public_key(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    async fn sign(&self, message: &[u8]) -> Result<Vec<u8>, BarrageError> {
        Ok(self.0.sign(message).as_ref().to_vec())
    }
}

/// The key set a process signing with `signer`, published as `kid`,
/// publishes, `mldsa44` beside it when one is configured: `signer`'s key in
/// force, both known.
fn key_set(signer: &dyn Signer, kid: &str, mldsa44: Option<NoteKey>) -> CheckpointKeys {
    let ed25519 = PublishedKey {
        key: NoteKey::of(signer),
        kid: kid.to_owned(),
    };
    let required = KeySet::require_all(vec![ed25519.key.clone()]);
    let published: Vec<PublishedKey> = iter::once(ed25519)
        .chain(mldsa44.map(|key| PublishedKey {
            key,
            kid: "checkpoint-mldsa44-1".to_owned(),
        }))
        .collect();
    let known = KeySet::require_all(published.iter().map(|each| each.key.clone()).collect());
    CheckpointKeys {
        required,
        known,
        published,
    }
}

/// An athlete with a one-entry log in `records`.
async fn athlete(records: &MemoryActivityRecordStore) -> Scope {
    let scope = Scope::new(Uuid::new_v4(), Uuid::new_v4());
    records
        .log_connect(&scope, SourceKey::StravaArchive)
        .await
        .unwrap();
    scope
}

/// Store over `records`' empty global tree the anchor's leaf and `scope`'s,
/// under a v2 note with a line by `signer` and, when given, one by `mldsa44`
/// whose signature is zeroed: `athlete_proof` reads a line's key, never its
/// signature, and the platform never signs with an ML-DSA-44 key.
async fn store_checkpoint(
    records: &MemoryActivityRecordStore,
    scope: Scope,
    signer: &dyn Signer,
    mldsa44: Option<&NoteKey>,
) -> Checkpoint {
    let head = records
        .log_head(&scope)
        .await
        .unwrap()
        .expect("premise: the athlete has a log");
    let leaves = [
        TreeLeaf {
            index: 0,
            leaf: Anchor::empty().leaf(),
            athlete: None,
        },
        TreeLeaf {
            index: 1,
            leaf: head.leaf(),
            athlete: Some((scope, head)),
        },
    ];
    let hashes: Vec<Sha256> = leaves.iter().map(|leaf| leaf.leaf).collect();
    let root = merkle::root(&hashes);
    let body = note_body(CHECKPOINT_ORIGIN, 2, &root);
    let mut signatures = vec![NoteSignature {
        key: NoteKey::of(signer),
        timestamp: 0,
        signature: signer.sign(body.as_bytes()).await.unwrap(),
    }];
    if let Some(key) = mldsa44 {
        signatures.push(NoteSignature {
            key: key.clone(),
            timestamp: 1_765_000_000,
            signature: vec![0; SignatureAlg::MlDsa44.signature_len()],
        });
    }
    let note = signed_note(&body, &signatures).unwrap();
    records
        .append_checkpoint(
            &NewCheckpoint {
                interval_start: Timestamp::now(),
                size: 2,
                root,
                note,
            },
            &leaves,
        )
        .await
        .unwrap()
        .expect("premise: the checkpoint is stored")
}

/// A stored hybrid note (the Ed25519 line and an ML-DSA-44 line, both
/// named after the v2 origin as deployed) resolves through the known set,
/// and the proof names the set in force alone: a verifier pinning the
/// Ed25519 key checks it end to end.
#[tokio::test]
async fn a_stored_hybrid_note_resolves_through_the_known_set() {
    let records = memory_records();
    let scope = athlete(&records).await;
    let signer = OriginSigner::random();
    let keys = key_set(&signer, "checkpoint", Some(mldsa44_key()));
    let stored = store_checkpoint(&records, scope, &signer, Some(&mldsa44_key())).await;
    let line_prefix = format!("\u{2014} {CHECKPOINT_ORIGIN} ");
    assert_eq!(
        stored
            .note
            .lines()
            .filter(|line| line.starts_with(&line_prefix))
            .count(),
        2,
        "premise: the note carries the Ed25519 and the ML-DSA-44 line, under one name"
    );

    let proof = athlete_proof(&records, &scope, &keys.known, &keys.required)
        .await
        .unwrap()
        .expect("bug: a note signed by every key in force proves nothing");
    assert_eq!(
        proof.note, stored.note,
        "bug: another note than the stored one"
    );
    assert!(
        proof.keys.same_as(&keys.required) && !proof.keys.same_as(&keys.known),
        "bug: the proof does not name the set in force alone: {:?}",
        proof.keys
    );

    let entries = all_entries(&records, &scope).await.unwrap();
    let in_force = |_: &str, _: u64| Some(keys.required.clone());
    let verified = verify_export(&entries, &proof, &in_force, &ed25519_verify)
        .expect("bug: the hybrid note does not verify under the pinned Ed25519 key");
    assert_eq!(
        (verified.anchored, verified.unanchored),
        (1, 0),
        "bug: the checkpoint does not cover the athlete's log"
    );
}

/// Without the ML-DSA-44 key in the known set, the same note fails the
/// athlete's proof: why the known set carries every key that signs the v2
/// tree, beside the one in force.
#[tokio::test]
async fn a_note_line_by_a_key_outside_the_known_set_fails_the_proof() {
    let records = memory_records();
    let scope = athlete(&records).await;
    let signer = OriginSigner::random();
    let keys = key_set(&signer, "checkpoint", None);
    store_checkpoint(&records, scope, &signer, Some(&mldsa44_key())).await;

    let refused = athlete_proof(&records, &scope, &keys.known, &keys.required).await;
    assert!(
        matches!(&refused, Err(BarrageError::Integrity(_))),
        "bug: a line by a key the platform does not know was skipped or proved: {refused:?}"
    );
}

/// A proof of the first form (one Ed25519 key, the v1 tree), as exports
/// already in athletes' hands carry it, verifies under that key pinned here,
/// and a rewritten entry does not.
#[test]
fn a_v1_proof_stays_verifiable() {
    let proof: LogProof = serde_json::from_str(V1_PROOF).unwrap();
    let entries: Vec<LogEntry> = serde_json::from_str(V1_ENTRIES).unwrap();
    let pinned = KeySet::require_all(vec![NoteKey {
        name: V1_KEY_NAME.to_owned(),
        alg: SignatureAlg::Ed25519,
        public_key: BASE64.decode(V1_PUBLIC_KEY).unwrap(),
    }]);
    assert!(
        proof.keys.same_as(&pinned),
        "bug: a first-form proof does not read as its one Ed25519 key: {:?}",
        proof.keys
    );
    let in_force = |_: &str, _: u64| Some(pinned.clone());
    let verified = verify_export(&entries, &proof, &in_force, &ed25519_verify)
        .expect("bug: a v1 proof no longer verifies");
    assert_eq!(
        verified.unanchored, 0,
        "bug: the v1 checkpoint does not cover the log"
    );

    let mut forged = entries;
    forged[0].content = Some(Sha256::of(b"forged"));
    assert!(
        verify_export(&forged, &proof, &in_force, &ed25519_verify).is_err(),
        "bug: a rewritten v1 entry still verifies"
    );
}

/// A v2 export from a one-key set, as the platform cuts and proves it, written
/// to JSON and read back, verifies end to end under that key, and under no
/// other.
#[tokio::test]
async fn a_v2_export_from_a_one_key_set_verifies_end_to_end() {
    let records = memory_records();
    let scope = athlete(&records).await;
    let signer = LocalSigner::random().unwrap();
    let keys = key_set(&signer, "checkpoint-local", None);
    let signers: [&dyn Signer; 1] = [&signer];
    cut_checkpoint(
        &records,
        &signers,
        Anchor::empty(),
        CHECKPOINT_ORIGIN,
        Timestamp::now(),
    )
    .await
    .unwrap()
    .expect("premise: a checkpoint is cut");

    let proof = athlete_proof(&records, &scope, &keys.known, &keys.required)
        .await
        .unwrap()
        .expect("bug: a checkpoint signed by the set in force proves nothing");
    let written: Value = serde_json::to_value(&proof).unwrap();
    assert_eq!(
        (
            &written["keys"]["policy"],
            &written["keys"]["keys"][0]["alg"]
        ),
        (&Value::from("require_all"), &Value::from("ed25519")),
        "bug: the proof is not written in the key-set form: {written}"
    );
    assert!(
        written.get("key_name").is_none(),
        "bug: a v2 proof is written in the first form: {written}"
    );
    let read: LogProof = serde_json::from_value(written).unwrap();
    assert!(
        read.note.starts_with(&format!("{CHECKPOINT_ORIGIN}\n")),
        "bug: the note is not the v2 tree's: {}",
        read.note
    );

    let entries = all_entries(&records, &scope).await.unwrap();
    let in_force = |_: &str, _: u64| Some(keys.required.clone());
    let verified = verify_export(&entries, &read, &in_force, &ed25519_verify)
        .expect("bug: a v2 export does not verify under its one key");
    assert_eq!(
        verified.anchored, 1,
        "bug: the checkpoint does not cover the athlete's log"
    );
    let other = key_set(&LocalSigner::random().unwrap(), "checkpoint-local", None).required;
    assert!(
        verify_export(
            &entries,
            &read,
            &|_: &str, _: u64| Some(other.clone()),
            &ed25519_verify
        )
        .is_err(),
        "bug: a v2 export verifies under a key that did not sign it"
    );
}
