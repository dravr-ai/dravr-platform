// ABOUTME: `pierre-cli export verify` — check a downloaded data export's activity logs against their signed checkpoints, offline
// ABOUTME: Each tenant's log is rebuilt from its entries and graded under the pinned #checkpoint key (checkpoint_verify)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A data export, checked by its athlete or anyone they hand it to.
//!
//! `GET /api/user/export` writes one `barrage.record_log` row per tenant:
//! every entry of the athlete's activity log, and the proof that the log's
//! head is a leaf of a signed checkpoint. `export verify <file>` rebuilds
//! each head from its entries, checks the leaf's path to the note's root,
//! and checks the note under the key set in force for it
//! (`dravr_barrage::record_log::checkpoint::verify_export`), then grades the
//! row as `checkpoint_verify` does: classically authentic under a pinned
//! `#checkpoint` key, integrity only when the proof's own keys were used,
//! or fails. It reads no server.
//!
//! It reads `format_version` 1 and 2. A version-2 export lists the key
//! transition statements that put later keys in force; this verifier checks
//! every note against `#checkpoint` alone, so it refuses an export whose
//! list is not empty rather than grade it under a set the export retired.

use std::fs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use dravr_barrage::export::RECORD_LOG_TABLE;
use dravr_barrage::record_log::checkpoint::LogProof;
use dravr_barrage::record_log::entry::LogEntry;
use pierre_core::errors::{AppError, AppResult};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::commands::checkpoint_verify::{self, Grade, PinArgs, Pins};

/// The `format` every data export's head names.
const EXPORT_FORMAT: &str = "dravr-user-export";

/// The first export version: its proofs name one Ed25519 key, and it lists
/// no key transition statement.
const FIRST_FORMAT_VERSION: u64 = 1;

/// The version whose proofs carry their key set, and whose head lists the
/// key transition statements.
const KEY_SET_FORMAT_VERSION: u64 = 2;

/// The head field of a version-2 export listing its key transition
/// statements, oldest first.
const KEY_TRANSITIONS: &str = "key_transitions";

/// `pierre-cli export` — a downloaded data export.
#[non_exhaustive]
#[derive(Subcommand)]
pub(crate) enum ExportCommand {
    /// Verify a data export's activity logs against their signed checkpoints, offline, and grade each
    Verify {
        /// The export file, as `GET /api/user/export` wrote it
        file: PathBuf,

        /// The checkpoint keys trusted, pinned out of band
        #[command(flatten)]
        pins: PinArgs,
    },
}

/// Run one `export` verb.
///
/// # Errors
///
/// Returns an invalid-input error for a pin, a file or a document this
/// verifier cannot read, and an internal error naming how many logs fail
/// when any does.
pub(crate) fn dispatch(command: &ExportCommand) -> AppResult<()> {
    match command {
        ExportCommand::Verify { file, pins } => verify(file, pins),
    }
}

/// `export verify`: grade every log of the export at `file`, print one line
/// each, and fail when any log fails.
fn verify(file: &Path, pins: &PinArgs) -> AppResult<()> {
    let pins = Pins::from_args(pins)?;
    let rows = log_rows(&read_document(file)?)?;
    let graded = report(&rows, &pins);
    let notes = pins.outside_force();
    let lines = graded.lines.iter().chain(&notes);
    for line in lines {
        println!("{line}");
    }
    if graded.failed > 0 {
        return Err(AppError::internal(format!(
            "{} of the export's {} signed activity logs fail verification",
            graded.failed, graded.checked
        )));
    }
    Ok(())
}

/// The JSON document at `file`.
///
/// # Errors
///
/// An invalid-input error when the file cannot be read or is not JSON.
fn read_document(file: &Path) -> AppResult<Value> {
    let shown = file.display();
    let text = fs::read_to_string(file)
        .map_err(|e| AppError::invalid_input(format!("cannot read {shown}: {e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| AppError::invalid_input(format!("{shown} is not JSON: {e}")))
}

/// One tenant's activity log, as the export writes it.
#[derive(Debug, Deserialize)]
struct LogRow {
    /// The tenant the log is kept in.
    tenant_id: Uuid,
    /// Every entry, from seq 1.
    entries: Vec<LogEntry>,
    /// The proof against the newest signed checkpoint holding the athlete;
    /// `None` before any.
    proof: Option<LogProof>,
}

/// The log rows of `document`, a data export.
///
/// # Errors
///
/// An invalid-input error when `document` is not a data export of a version
/// this verifier reads, lists a key transition statement, or holds no
/// `barrage.record_log` table of log rows.
fn log_rows(document: &Value) -> AppResult<Vec<LogRow>> {
    if document.get("format").and_then(Value::as_str) != Some(EXPORT_FORMAT) {
        return Err(AppError::invalid_input(format!(
            "not a data export: its `format` is not `{EXPORT_FORMAT}`"
        )));
    }
    match document.get("format_version").and_then(Value::as_u64) {
        Some(FIRST_FORMAT_VERSION) => {}
        Some(KEY_SET_FORMAT_VERSION) => no_statements(document)?,
        _ => {
            let stated = document
                .get("format_version")
                .map_or_else(|| "missing".to_owned(), Value::to_string);
            return Err(AppError::invalid_input(format!(
                "format_version {stated} is not one this pierre-cli reads \
                 ({FIRST_FORMAT_VERSION} or {KEY_SET_FORMAT_VERSION})"
            )));
        }
    }
    let table = document
        .get("tables")
        .and_then(|tables| tables.get(RECORD_LOG_TABLE))
        .ok_or_else(|| {
            AppError::invalid_input(format!("the export holds no `{RECORD_LOG_TABLE}` table"))
        })?;
    Vec::deserialize(table).map_err(|e| {
        AppError::invalid_input(format!(
            "`{RECORD_LOG_TABLE}` is not a list of log rows: {e}"
        ))
    })
}

/// That a version-2 `document` lists no key transition statement: under one,
/// a later key set is in force, which this verifier does not walk to.
///
/// # Errors
///
/// An invalid-input error when the list is missing or not empty.
fn no_statements(document: &Value) -> AppResult<()> {
    match document.get(KEY_TRANSITIONS).and_then(Value::as_array) {
        Some(statements) if statements.is_empty() => Ok(()),
        Some(statements) => Err(AppError::invalid_input(format!(
            "the export lists {} key transition statements; this pierre-cli checks every \
             note against #checkpoint alone, so it cannot grade an export that retires it",
            statements.len()
        ))),
        None => Err(AppError::invalid_input(format!(
            "a format_version {KEY_SET_FORMAT_VERSION} export without its `{KEY_TRANSITIONS}` list"
        ))),
    }
}

/// What `export verify` prints, and how many signed logs it checked and
/// how many failed.
#[derive(Debug)]
struct Report {
    /// One line per log.
    lines: Vec<String>,
    /// Logs with a proof, each checked.
    checked: usize,
    /// Those that failed.
    failed: usize,
}

/// Grade each of `rows` under `pins`.
fn report(rows: &[LogRow], pins: &Pins) -> Report {
    let mut summary = Report {
        lines: Vec::new(),
        checked: 0,
        failed: 0,
    };
    for row in rows {
        let tenant = row.tenant_id;
        let Some(proof) = &row.proof else {
            summary.lines.push(format!(
                "Log of tenant {tenant}: {} entries, which no signed checkpoint holds.",
                row.entries.len()
            ));
            continue;
        };
        summary.checked += 1;
        match checkpoint_verify::verify_log(&row.entries, proof, pins) {
            Ok((grade, verified)) => summary.lines.push(format!(
                "Log of tenant {tenant}: {grade}: {} entries under a signed checkpoint of {} \
                 leaves, {} written since.",
                verified.anchored, proof.tree_size, verified.unanchored
            )),
            Err(why) => {
                summary.failed += 1;
                let grade = Grade::Fails(why);
                summary
                    .lines
                    .push(format!("Log of tenant {tenant}: {grade}"));
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;
    use dravr_barrage::digest::Sha256;
    use dravr_barrage::export::RECORD_LOG_TABLE;
    use dravr_barrage::keyed::SignatureAlg;
    use dravr_barrage::record_log::checkpoint::{
        self, Anchor, KeySet, LogHead, LogProof, NoteKey, NoteSignature,
    };
    use dravr_barrage::record_log::entry::LogEntry;
    use dravr_barrage::record_log::merkle;
    use pierre_services::barrage_keys::CHECKPOINT_ORIGIN;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::{json, Map, Value};
    use uuid::Uuid;

    use super::{log_rows, report, Report};
    use crate::commands::checkpoint_verify::{PinArgs, Pins};

    fn ed_pair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
    }

    /// Two entries of an athlete's log, as an export writes them.
    fn entries() -> Vec<LogEntry> {
        let entries = json!([
            {
                "seq": 1,
                "kind": "put",
                "source": "strava_archive",
                "record_key": "EVAoTqemQXPFBVi89QcCIUe/7kU6q7wmWrJqfibYBCM=",
                "content": "468afa13573479a8583b87609305a99d5f9e0545a0fd389be5efa73557f1c427",
                "logged_at": "2026-12-04T02:16:13.073663Z",
            },
            {
                "seq": 2,
                "kind": "put",
                "source": "strava_archive",
                "record_key": "LgtGX5rXRGYcUFc5klQcOjcTyYKpE31ZpsuC1+S5kHs=",
                "content": "cc1707defcb41669a6906f37925c192bf5180b56f3260cd90843638843927947",
                "logged_at": "2026-12-04T02:16:13.073663Z",
            },
        ]);
        serde_json::from_value(entries).unwrap()
    }

    /// The proof of `entries` under a v2 checkpoint signed by `pair`: the
    /// global tree holds the anchor's leaf, then the athlete's head.
    fn proof(entries: &[LogEntry], pair: &Ed25519KeyPair) -> LogProof {
        let leaves: Vec<Sha256> = entries.iter().map(LogEntry::leaf).collect();
        let head: LogHead = serde_json::from_value(json!({
            "keyed_scope": "dO9y+elzm5W1f6w0ZpbNwiAYWckGc2YCSBHOuxNb8sk=",
            "size": leaves.len(),
            "root": merkle::root(&leaves),
        }))
        .unwrap();
        let tree = vec![Anchor::empty().leaf(), head.leaf()];
        let root = merkle::root(&tree);
        let body = checkpoint::note_body(CHECKPOINT_ORIGIN, 2, &root);
        let key = NoteKey {
            name: CHECKPOINT_ORIGIN.to_owned(),
            alg: SignatureAlg::Ed25519,
            public_key: pair.public_key().as_ref().to_vec(),
        };
        let signature = NoteSignature {
            key: key.clone(),
            timestamp: 0,
            signature: pair.sign(body.as_bytes()).as_ref().to_vec(),
        };
        LogProof {
            note: checkpoint::signed_note(&body, &[signature]).unwrap(),
            keys: KeySet::require_all(vec![key]),
            tree_size: 2,
            leaf_index: 1,
            head,
            inclusion: merkle::inclusion_proof(1, &tree).unwrap(),
        }
    }

    /// A version-2 export of one tenant's log, `entries` under `proof`.
    fn export(entries: &[LogEntry], proof: Option<&LogProof>) -> Value {
        let mut tables = Map::new();
        tables.insert(
            RECORD_LOG_TABLE.to_owned(),
            json!([{
                "tenant_id": Uuid::new_v4(),
                "entries": entries,
                "log_keys": [],
                "proof": proof,
            }]),
        );
        json!({
            "format": "dravr-user-export",
            "format_version": 2,
            "key_transitions": [],
            "tables": tables,
            "complete": true,
        })
    }

    fn graded(document: &Value, pin: Option<&Ed25519KeyPair>) -> Report {
        let pins = Pins::from_args(&PinArgs {
            pin: pin
                .map(|pair| format!("checkpoint={}", BASE64.encode(pair.public_key().as_ref())))
                .into_iter()
                .collect(),
            pin_did: None,
            pin_fingerprint: vec![],
        })
        .unwrap();
        report(&log_rows(document).unwrap(), &pins)
    }

    #[test]
    fn a_pinned_checkpoint_key_grades_the_log_classically_authentic() {
        let pair = ed_pair(3);
        let entries = entries();
        let document = export(&entries, Some(&proof(&entries, &pair)));
        let pinned = graded(&document, Some(&pair));
        assert_eq!(
            (pinned.checked, pinned.failed),
            (1, 0),
            "bug: the signed log is not checked, or fails: {:?}",
            pinned.lines
        );
        assert!(
            pinned.lines[0].contains(": classically authentic: 2 entries"),
            "bug: a pinned key does not grade the log classically authentic: {:?}",
            pinned.lines
        );
        let unpinned = graded(&document, None);
        assert!(
            unpinned.lines[0].contains(": integrity only, not authenticity: 2 entries"),
            "bug: the proof's own key reads as pinned: {:?}",
            unpinned.lines
        );
    }

    #[test]
    fn a_rewritten_entry_or_another_pinned_key_fails() {
        let pair = ed_pair(3);
        let entries = entries();
        let signed = proof(&entries, &pair);
        let mut rewritten = entries.clone();
        rewritten[1].content = Some(Sha256::of(b"rewritten"));
        let forged = graded(&export(&rewritten, Some(&signed)), None);
        assert_eq!(
            forged.failed, 1,
            "bug: a rewritten entry verifies: {:?}",
            forged.lines
        );
        assert!(
            forged.lines[0].contains(": fails: "),
            "bug: a failing log is not graded as failing: {:?}",
            forged.lines
        );
        let other = graded(&export(&entries, Some(&signed)), Some(&ed_pair(4)));
        assert_eq!(
            other.failed, 1,
            "bug: a log passes under a pinned key that did not sign it: {:?}",
            other.lines
        );
    }

    #[test]
    fn a_log_no_checkpoint_holds_is_reported_and_not_a_failure() {
        let document = export(&entries(), None);
        let unsigned = graded(&document, None);
        assert_eq!(
            (unsigned.checked, unsigned.failed),
            (0, 0),
            "bug: a log with no proof is checked or failed: {:?}",
            unsigned.lines
        );
        assert!(
            unsigned.lines[0].ends_with("2 entries, which no signed checkpoint holds."),
            "bug: an unsigned log is not reported: {:?}",
            unsigned.lines
        );
    }

    #[test]
    fn an_export_this_verifier_cannot_grade_is_refused() {
        let pair = ed_pair(3);
        let entries = entries();
        let document = export(&entries, Some(&proof(&entries, &pair)));
        let mut statements = document.clone();
        statements["key_transitions"] = json!([{ "payload": "a statement" }]);
        assert!(
            log_rows(&statements).is_err(),
            "bug: an export retiring #checkpoint is graded against it"
        );
        let mut unlisted = document.clone();
        unlisted.as_object_mut().unwrap().remove("key_transitions");
        assert!(
            log_rows(&unlisted).is_err(),
            "bug: a version-2 export without its statement list is read"
        );
        let mut later = document.clone();
        later["format_version"] = json!(3);
        assert!(
            log_rows(&later).is_err(),
            "bug: an export version this verifier does not know is read"
        );
        let mut first = document.clone();
        first["format_version"] = json!(1);
        first.as_object_mut().unwrap().remove("key_transitions");
        assert_eq!(
            log_rows(&first).unwrap().len(),
            1,
            "bug: a version-1 export is refused"
        );
        let mut other = document;
        other["format"] = json!("something-else");
        assert!(
            log_rows(&other).is_err(),
            "bug: a document that is no data export is read"
        );
    }
}
