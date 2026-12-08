// ABOUTME: Dravr's checkpoint key as a did:web document, and the newest signed record_log checkpoint, for any verifier
// ABOUTME: Public and uncached, like the JWKS: anyone checks a checkpoint without an account
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Transparency documents (carnet#1542, design rows 20 and 67).
//!
//! - `GET /.well-known/did.json`: `did:web:<issuer host>` naming every key a
//!   `record_log` checkpoint of this deployment may be signed by, the
//!   checkpoint key set published at boot, each under its kid and with its
//!   C2SP key name (`c2spKeyName`). The Ed25519 key comes first, as a
//!   `JsonWebKey2020` (`kty: OKP`, `crv: Ed25519`): `#checkpoint` for the
//!   Cloud KMS key (the kid inside every grant receipt), `#checkpoint-local`
//!   for a local one. The Cloud KMS ML-DSA-44 key, when one is configured,
//!   follows as a CID 1.0 `JsonWebKey` (`kty: AKP`, `alg: ML-DSA-44`, RFC
//!   9964), `#checkpoint-mldsa44-<version>` (carnet#1959). Each may assert.
//!   `404` while this deployment signs no checkpoint.
//! - `GET /.well-known/dravr-checkpoint`: the newest signed checkpoint note
//!   that anchors the deletion receipt chain (C2SP signed-note text), for an
//!   athlete to compare with their export. The note carries Dravr's own
//!   signatures alone: a witness cosigns only the append-only
//!   `dravr.ai/barrage-log/v2` log, and only once witnesses are registered for
//!   it (carnet#1959 phase 4). `404` before the first one.

use std::future::{ready, Ready};

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use dravr_barrage::keyed::SignatureAlg;
use pierre_services::barrage_keys::{
    checkpoint_did, checkpoint_key_id, published_checkpoint_keys, CheckpointKeys, PublishedKey,
};
use serde_json::{json, Value};
use tracing::error;

use super::{OAuth2Context, OAuth2Routes};

/// The DID core context, and the JWS 2020 suite's, which defines
/// `JsonWebKey2020`: every document names both.
const DID_CONTEXTS: [&str; 2] = [
    "https://www.w3.org/ns/did/v1",
    "https://w3id.org/security/suites/jws-2020/v1",
];

/// The W3C Controlled Identifiers 1.0 context, which defines the
/// `JsonWebKey` type an ML-DSA-44 key is published as: named only when one
/// is.
const CID_CONTEXT: &str = "https://www.w3.org/ns/cid/v1";

impl OAuth2Routes {
    /// `did:web` document naming the checkpoint keys: built from the key set
    /// published at boot, with nothing to wait on.
    pub(super) fn handle_did_document(State(context): State<OAuth2Context>) -> Ready<Response> {
        ready(did_document(&context))
    }
}

/// The `did:web` document of the published checkpoint keys, or `404`.
fn did_document(context: &OAuth2Context) -> Response {
    published_checkpoint_keys()
        .and_then(|keys| did_document_json(keys, &context.config.issuer_url))
        .map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |document| Json(document).into_response(),
        )
}

/// The `did:web` document naming every key of `keys` under `issuer_url`'s
/// host, in the order they are published (the Ed25519 key first); `None`
/// when the issuer URL has no host, or a key is of an algorithm no method
/// here publishes.
fn did_document_json(keys: &CheckpointKeys, issuer_url: &str) -> Option<Value> {
    let did = checkpoint_did(issuer_url)?;
    let methods = keys
        .published
        .iter()
        .map(|published| verification_method(published, &did, issuer_url))
        .collect::<Option<Vec<Value>>>()?;
    let ids: Vec<Value> = methods.iter().map(|method| method["id"].clone()).collect();
    let mut contexts: Vec<&str> = DID_CONTEXTS.to_vec();
    if keys
        .published
        .iter()
        .any(|published| published.key.alg == SignatureAlg::MlDsa44)
    {
        contexts.push(CID_CONTEXT);
    }
    Some(json!({
        "@context": contexts,
        "id": did,
        "verificationMethod": methods,
        "assertionMethod": ids,
    }))
}

/// The verification method of `published` under `did`: its kid, its public key as a JWK, and the
/// C2SP key name its note lines carry.
///
/// `None` when the issuer URL has no host, or for an algorithm no method here publishes.
fn verification_method(published: &PublishedKey, did: &str, issuer_url: &str) -> Option<Value> {
    let id = checkpoint_key_id(issuer_url, &published.kid)?;
    let public_key = URL_SAFE_NO_PAD.encode(&published.key.public_key);
    let (kind, jwk) = match published.key.alg {
        SignatureAlg::Ed25519 => (
            "JsonWebKey2020",
            json!({ "kty": "OKP", "crv": "Ed25519", "x": public_key }),
        ),
        SignatureAlg::MlDsa44 => (
            "JsonWebKey",
            json!({ "kty": "AKP", "alg": "ML-DSA-44", "pub": public_key }),
        ),
        _ => return None,
    };
    Some(json!({
        "id": id,
        "type": kind,
        "controller": did,
        "publicKeyJwk": jwk,
        "c2spKeyName": published.key.name,
    }))
}

impl OAuth2Routes {
    /// The newest signed checkpoint note.
    pub(super) async fn handle_latest_checkpoint(State(context): State<OAuth2Context>) -> Response {
        match context
            .database
            .repositories()
            .account_deletion
            .latest_anchor()
            .await
        {
            Ok(Some(anchor)) => (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                anchor.note,
            )
                .into_response(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => {
                error!(error = %e, "Failed to read the newest checkpoint");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use dravr_barrage::keyed::SignatureAlg;
    use dravr_barrage::record_log::checkpoint::{KeySet, NoteKey};
    use pierre_services::barrage_keys::{CheckpointKeys, PublishedKey, CHECKPOINT_ORIGIN};
    use serde_json::json;

    use super::{did_document_json, CID_CONTEXT, DID_CONTEXTS};

    /// The KMS Ed25519 checkpoint key, published as `#checkpoint`.
    fn ed25519() -> PublishedKey {
        PublishedKey {
            key: NoteKey {
                name: CHECKPOINT_ORIGIN.to_owned(),
                alg: SignatureAlg::Ed25519,
                public_key: vec![7; 32],
            },
            kid: "checkpoint".to_owned(),
        }
    }

    /// The KMS ML-DSA-44 key version 1, published as `#checkpoint-mldsa44-1`.
    fn mldsa44() -> PublishedKey {
        PublishedKey {
            key: NoteKey {
                name: CHECKPOINT_ORIGIN.to_owned(),
                alg: SignatureAlg::MlDsa44,
                public_key: vec![6; 1312],
            },
            kid: "checkpoint-mldsa44-1".to_owned(),
        }
    }

    /// `published` as a process publishes it: the first key in force, every
    /// one known.
    fn key_set(published: Vec<PublishedKey>) -> CheckpointKeys {
        CheckpointKeys {
            required: KeySet::require_all(vec![published[0].key.clone()]),
            known: KeySet::require_all(published.iter().map(|each| each.key.clone()).collect()),
            published,
        }
    }

    #[test]
    fn the_did_document_names_the_checkpoint_key_as_an_ed25519_jwk() {
        let keys = key_set(vec![ed25519()]);
        let document = did_document_json(&keys, "https://api.dravr.ai")
            .expect("an issuer with a host has a did document");
        let method = &document["verificationMethod"][0];
        assert_eq!(
            document["id"], "did:web:api.dravr.ai",
            "bug: the document is not the issuer's did"
        );
        assert_eq!(
            document["@context"],
            json!(DID_CONTEXTS),
            "bug: a document with no ML-DSA-44 key names another context"
        );
        assert_eq!(
            document["verificationMethod"].as_array().map(Vec::len),
            Some(1),
            "bug: the document names a key the process does not publish"
        );
        assert_eq!(
            method["id"], "did:web:api.dravr.ai#checkpoint",
            "bug: the method is not under the did"
        );
        assert_eq!(
            document["assertionMethod"],
            json!([method["id"]]),
            "bug: the checkpoint key cannot assert"
        );
        assert_eq!(
            (&method["type"], &method["publicKeyJwk"]),
            (
                &json!("JsonWebKey2020"),
                &json!({ "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode([7_u8; 32]) })
            ),
            "bug: the JWK is not the published Ed25519 key"
        );
        assert_eq!(
            method["c2spKeyName"], CHECKPOINT_ORIGIN,
            "bug: a verifier cannot match the note's key name"
        );
        assert!(
            did_document_json(&keys, "not a url").is_none(),
            "bug: a document without a host"
        );
    }

    #[test]
    fn the_did_document_names_the_mldsa44_key_as_an_akp_jwk_after_the_ed25519_key() {
        let keys = key_set(vec![ed25519(), mldsa44()]);
        let document = did_document_json(&keys, "https://api.dravr.ai")
            .expect("an issuer with a host has a did document");
        let methods = document["verificationMethod"]
            .as_array()
            .expect("the document lists its methods");
        assert_eq!(
            methods
                .iter()
                .map(|method| method["id"].clone())
                .collect::<Vec<_>>(),
            [
                json!("did:web:api.dravr.ai#checkpoint"),
                json!("did:web:api.dravr.ai#checkpoint-mldsa44-1"),
            ],
            "bug: the Ed25519 key is not first, or the ML-DSA-44 key is not under its kid"
        );
        assert_eq!(
            document["assertionMethod"],
            json!([methods[0]["id"], methods[1]["id"]]),
            "bug: a published key cannot assert"
        );
        assert_eq!(
            document["@context"],
            json!([DID_CONTEXTS[0], DID_CONTEXTS[1], CID_CONTEXT]),
            "bug: the CID context defining JsonWebKey is not named"
        );
        let mldsa44 = &methods[1];
        assert_eq!(
            (&mldsa44["type"], &mldsa44["controller"]),
            (&json!("JsonWebKey"), &json!("did:web:api.dravr.ai")),
            "bug: the ML-DSA-44 key is not a JsonWebKey of the did"
        );
        assert_eq!(
            mldsa44["publicKeyJwk"],
            json!({
                "kty": "AKP",
                "alg": "ML-DSA-44",
                "pub": URL_SAFE_NO_PAD.encode(vec![6_u8; 1312]),
            }),
            "bug: the JWK is not the published ML-DSA-44 key"
        );
        assert_eq!(
            mldsa44["c2spKeyName"], CHECKPOINT_ORIGIN,
            "bug: a verifier cannot match the note's ML-DSA-44 line"
        );
        assert_eq!(
            methods[0]["type"], "JsonWebKey2020",
            "bug: the Ed25519 method changed beside the ML-DSA-44 key"
        );
    }
}
