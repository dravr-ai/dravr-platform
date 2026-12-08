// ABOUTME: carnet#1959 — `deletion verify-receipts` checks the anchor's signed checkpoint note and grades whom it is trusted from
// ABOUTME: The real binary against a stub admin API serving a hybrid note (Ed25519 + the Cloud KMS ML-DSA-44 spike line)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The anchor's note is checked end to end: the real binary reads the
//! receipts and their anchor from a local stub of the admin API, and, when
//! no key is pinned outright, the server's `/.well-known/did.json`. The note
//! is the hybrid one a deployment cuts once its ML-DSA-44 key signs: an
//! Ed25519 `#checkpoint` line, and the ML-DSA-44 line Cloud KMS signed in
//! spike 1a (fixtures copied from barrage). Before any key transition
//! statement only `#checkpoint` is in force, so pinning it grades the note
//! "classically authentic", nothing pinned grades it "integrity only, not
//! authenticity", and a forged note fails.
//!
//! The grading's every branch is covered by `checkpoint_verify`'s unit
//! tests; this suite pins what the binary does with it: the flags, the
//! did.json fetch only when a pin needs it, the lines printed and the exit
//! status.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine as _;
use dravr_barrage::digest::Sha256;
use dravr_barrage::keyed::SignatureAlg;
use dravr_barrage::record_log::checkpoint::{self, NoteKey, NoteSignature};
use dravr_tronc::dates::Timestamp;
use pierre_database::repositories::ReceiptAnchor;
use pierre_services::barrage_keys::CHECKPOINT_ORIGIN;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use uuid::Uuid;

// Read as data: the real Cloud KMS ML-DSA-44 signature of spike 1a, which
// pierre-cli never produces itself (tests/fixtures/mldsa44/README.md).
const PQ_PUBLIC_KEY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/mldsa44/pk.raw"
));
const PQ_SIGNATURE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/mldsa44/subtree.sig"
));
const PQ_SIGNED_AT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/mldsa44/ts.txt"
));

/// The tree size the spike's signed subtree message states.
const SPIKE_SIZE: u64 = 42;

const DID_PATH: &str = "/.well-known/did.json";

fn spike_root() -> Sha256 {
    Sha256::of(b"spike root")
}

fn cli_binary() -> String {
    env::var("CARGO_BIN_EXE_pierre-cli")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_pierre-cli").to_owned())
}

fn ed_pair(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

fn ed_public(pair: &Ed25519KeyPair) -> &[u8] {
    pair.public_key().as_ref()
}

/// The spike's checkpoint as a hybrid note: an Ed25519 `#checkpoint` line
/// by `pair` over its body, then the KMS ML-DSA-44 line.
fn hybrid_note(pair: &Ed25519KeyPair) -> String {
    let body = checkpoint::note_body(CHECKPOINT_ORIGIN, SPIKE_SIZE, &spike_root());
    let ed = NoteKey {
        name: CHECKPOINT_ORIGIN.to_owned(),
        alg: SignatureAlg::Ed25519,
        public_key: ed_public(pair).to_vec(),
    };
    let pq = NoteKey {
        name: CHECKPOINT_ORIGIN.to_owned(),
        alg: SignatureAlg::MlDsa44,
        public_key: PQ_PUBLIC_KEY.to_vec(),
    };
    checkpoint::signed_note(
        &body,
        &[
            NoteSignature {
                key: ed,
                timestamp: 0,
                signature: pair.sign(body.as_bytes()).as_ref().to_vec(),
            },
            NoteSignature {
                key: pq,
                timestamp: PQ_SIGNED_AT.trim().parse().unwrap(),
                signature: PQ_SIGNATURE.to_vec(),
            },
        ],
    )
    .unwrap()
}

/// The admin API's answer: no receipt yet, and an anchor whose checkpoint
/// is `note`, said to state a tree of `size` leaves with the spike's head.
fn receipts_answer(note: &str, size: i64) -> Value {
    let anchor = ReceiptAnchor {
        receipt_seq: 0,
        receipt_hash: "0".repeat(64),
        checkpoint_id: 7,
        tree_size: size,
        tree_root: spike_root().to_hex(),
        note: note.to_owned(),
        anchored_at: Timestamp::now(),
    };
    json!({ "success": true, "data": { "receipts": [], "limit": 1000, "anchor": anchor } })
}

/// The did.json a deployment publishes with both checkpoint keys, the
/// Ed25519 one being `pair`'s.
fn did_document(pair: &Ed25519KeyPair) -> Value {
    json!({
        "@context": [
            "https://www.w3.org/ns/did/v1",
            "https://w3id.org/security/suites/jws-2020/v1",
            "https://www.w3.org/ns/cid/v1",
        ],
        "id": "did:web:dravr.ai",
        "verificationMethod": [
            {
                "id": "did:web:dravr.ai#checkpoint",
                "type": "JsonWebKey2020",
                "controller": "did:web:dravr.ai",
                "publicKeyJwk": {
                    "kty": "OKP",
                    "crv": "Ed25519",
                    "x": URL_SAFE_NO_PAD.encode(ed_public(pair)),
                },
                "c2spKeyName": CHECKPOINT_ORIGIN,
            },
            {
                "id": "did:web:dravr.ai#checkpoint-mldsa44-1",
                "type": "JsonWebKey",
                "controller": "did:web:dravr.ai",
                "publicKeyJwk": {
                    "kty": "AKP",
                    "alg": "ML-DSA-44",
                    "pub": URL_SAFE_NO_PAD.encode(PQ_PUBLIC_KEY),
                },
                "c2spKeyName": CHECKPOINT_ORIGIN,
            },
        ],
        "assertionMethod": [
            "did:web:dravr.ai#checkpoint",
            "did:web:dravr.ai#checkpoint-mldsa44-1",
        ],
    })
}

/// A stand-in admin API on a free port: answers each request whose request
/// line starts with a route's prefix with its body, and records every
/// request line it saw.
struct StubServer {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl StubServer {
    fn serve(routes: Vec<(String, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    return;
                };
                let request_line = read_request_line(&mut stream);
                seen.lock().unwrap().push(request_line.clone());
                let (status, body) = routes
                    .iter()
                    .find(|(prefix, _)| request_line.starts_with(prefix.as_str()))
                    .map_or_else(
                        || {
                            (
                                404,
                                json!({ "message": format!("no stub route for {request_line}") }),
                            )
                        },
                        |(_, body)| (200, body.clone()),
                    );
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status} STUB\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                // The client may hang up first; the test checks what it received.
                drop(stream.write_all(response.as_bytes()));
            }
        });
        Self { url, requests }
    }

    fn asked_for(&self, path: &str) -> bool {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with(&format!("GET {path}")))
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// Read one bodiless request's head and return its request line.
fn read_request_line(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The stub answering the receipts route with `note` (a tree of `size`) and
/// the did.json route with `did`.
fn serve_anchor(note: &str, size: i64, did: Value) -> StubServer {
    StubServer::serve(vec![
        (
            "GET /admin/deletion-receipts".to_owned(),
            receipts_answer(note, size),
        ),
        (format!("GET {DID_PATH}"), did),
    ])
}

fn scratch_dir() -> String {
    let dir = env::temp_dir().join(format!("pierre-cli-deletion-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

/// Run `deletion verify-receipts` against `stub` with `extra` flags, `HOME`
/// pointed at an empty directory so no real `~/.pierre` is read.
fn verify_receipts(stub: &StubServer, extra: &[&str]) -> (i32, String, String) {
    let mut args: Vec<&str> = vec![
        "deletion",
        "verify-receipts",
        "--server",
        stub.url.as_str(),
        "--token",
        "t",
    ];
    args.extend_from_slice(extra);
    let output = Command::new(cli_binary())
        .args(&args)
        .env("HOME", scratch_dir())
        .env_remove("PIERRE_SERVER")
        .env_remove("PIERRE_TOKEN")
        .output()
        .unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn ed_pin(pair: &Ed25519KeyPair) -> String {
    format!("checkpoint={}", BASE64.encode(ed_public(pair)))
}

#[test]
fn no_pin_grades_the_note_integrity_only_from_the_servers_own_key() {
    let pair = ed_pair(7);
    let stub = serve_anchor(&hybrid_note(&pair), 42, did_document(&pair));

    let (code, stdout, stderr) = verify_receipts(&stub, &[]);

    assert_eq!(
        code, 0,
        "bug: an intact note fails with no pin: {stdout}{stderr}"
    );
    assert!(
        stdout.contains("Anchor note: integrity only, not authenticity."),
        "bug: a key read from the server is not graded integrity only: {stdout}"
    );
    assert!(
        stub.asked_for(DID_PATH),
        "bug: with no pin the key is not read from the server's did.json: {:?}",
        stub.requests()
    );
}

#[test]
fn an_ed25519_pin_over_a_hybrid_note_grades_it_classically_authentic() {
    let pair = ed_pair(7);
    let stub = serve_anchor(&hybrid_note(&pair), 42, did_document(&pair));

    let (code, stdout, stderr) = verify_receipts(&stub, &["--pin", &ed_pin(&pair)]);

    assert_eq!(code, 0, "bug: a pinned intact note fails: {stdout}{stderr}");
    assert!(
        stdout.contains("Anchor note: classically authentic."),
        "bug: a pinned #checkpoint key over a hybrid note is not classically authentic: {stdout}"
    );
    assert!(
        !stub.asked_for(DID_PATH),
        "bug: a key pinned outright still asks the server for its keys: {:?}",
        stub.requests()
    );
}

#[test]
fn a_saved_did_or_a_fingerprint_pins_the_key_as_well() {
    let pair = ed_pair(7);
    let note = hybrid_note(&pair);

    let saved = format!("{}/did.json", scratch_dir());
    fs::write(&saved, did_document(&pair).to_string()).unwrap();
    let stub_did = serve_anchor(&note, 42, did_document(&pair));
    let (code, stdout, stderr) = verify_receipts(&stub_did, &["--pin-did", &saved]);
    assert_eq!(code, 0, "bug: a saved did.json pin fails: {stdout}{stderr}");
    assert!(
        stdout.contains("Anchor note: classically authentic."),
        "bug: a saved did.json does not pin #checkpoint: {stdout}"
    );
    assert!(
        stdout.contains("Pinned #checkpoint-mldsa44-1 is not in force"),
        "bug: the saved ML-DSA-44 key reads as checked: {stdout}"
    );

    let fingerprint = format!("checkpoint={}", Sha256::of(ed_public(&pair)).to_hex());
    let stub_fp = serve_anchor(&note, 42, did_document(&pair));
    let (code, stdout, stderr) = verify_receipts(&stub_fp, &["--pin-fingerprint", &fingerprint]);
    assert_eq!(
        code, 0,
        "bug: a matching fingerprint fails: {stdout}{stderr}"
    );
    assert!(
        stdout.contains("Anchor note: classically authentic."),
        "bug: a fingerprint matching the served key does not pin it: {stdout}"
    );
    assert!(
        stub_fp.asked_for(DID_PATH),
        "bug: a fingerprint is not checked against the served key: {:?}",
        stub_fp.requests()
    );
}

#[test]
fn a_forged_note_fails_and_exits_non_zero() {
    let pair = ed_pair(7);
    let forged = hybrid_note(&pair).replacen("\n42\n", "\n43\n", 1);
    let stub = serve_anchor(&forged, 43, did_document(&pair));

    let (code, stdout, stderr) = verify_receipts(&stub, &["--pin", &ed_pin(&pair)]);

    assert_ne!(
        code, 0,
        "bug: a note whose body was rewritten passes: {stdout}{stderr}"
    );
    assert!(
        stdout.contains("Anchor note: fails: "),
        "bug: a forged note is not graded as failing: {stdout}"
    );
    assert!(
        stderr.contains("the anchor's signed checkpoint note fails"),
        "bug: the error does not name the failing note: {stderr}"
    );
}

#[test]
fn a_note_the_served_key_did_not_sign_fails() {
    let signer = ed_pair(7);
    let stub = serve_anchor(&hybrid_note(&signer), 42, did_document(&ed_pair(8)));

    let (code, stdout, stderr) = verify_receipts(&stub, &[]);

    assert_ne!(
        code, 0,
        "bug: a note passes under a served key that did not sign it: {stdout}{stderr}"
    );
    assert!(
        stdout.contains("Anchor note: fails: "),
        "bug: a note signed by another key is not graded as failing: {stdout}"
    );
}

#[test]
fn a_pin_of_no_checkpoint_kid_is_refused_before_any_request() {
    let pair = ed_pair(7);
    let stub = serve_anchor(&hybrid_note(&pair), 42, did_document(&pair));
    let pin = format!("nobody={}", BASE64.encode(ed_public(&pair)));

    let (code, stdout, stderr) = verify_receipts(&stub, &["--pin", &pin]);

    assert_ne!(
        code, 0,
        "bug: a pin naming no checkpoint key is accepted: {stdout}{stderr}"
    );
    assert!(
        stderr.contains("no checkpoint key is published under #nobody"),
        "bug: the refusal does not name the kid: {stderr}"
    );
    assert!(
        stub.requests().is_empty(),
        "bug: a malformed pin still calls the server: {:?}",
        stub.requests()
    );
}
