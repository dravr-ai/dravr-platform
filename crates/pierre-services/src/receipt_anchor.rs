// ABOUTME: The audit path that proves the deletion receipt chain's anchor is in a signed record_log checkpoint
// ABOUTME: The admin API serves it from dravr-barrage's anchor_proof; the verifier checks it against the anchor row
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Its leaf, index and audit path (carnet#1542, carnet#1959, carnet#2044).
//!
//! A checkpoint cut appends its anchor's leaf at a slot dravr-barrage
//! defines. [`anchor_inclusion`] serves barrage's `anchor_proof` for an
//! anchor row, once the row is shown to name that checkpoint's tree.
//! [`verify_anchor_inclusion`] checks such a path against the row, so a
//! verifier never takes the server's word that the anchored receipt is in
//! the signed tree.

use dravr_barrage::digest::Sha256;
use dravr_barrage::record_log::checkpoint::Anchor;
use dravr_barrage::record_log::{anchor_proof, merkle, RecordLog};
use pierre_core::errors::{AppError, AppResult};
use pierre_database::repositories::ReceiptAnchor;
use serde::{Deserialize, Serialize};

/// Where an anchor row's leaf sits in the signed tree, and its audit path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorInclusion {
    /// The anchor's leaf index in the global tree.
    pub leaf_index: u64,
    /// The leaf's RFC 6962 audit path under the anchored tree, bottom up,
    /// each node hex.
    pub path: Vec<String>,
}

/// The audit path of `anchor`'s leaf under the tree it names.
///
/// `None` when the anchored checkpoint, or the one before it, is not among
/// the newest [`LOG_PAGE`](dravr_barrage::record_log::LOG_PAGE)
/// checkpoints. The newest anchor row is written within the hour of its cut,
/// so it is `None` only for a row whose checkpoint has since been followed
/// by `LOG_PAGE - 1` hourly cuts or more.
///
/// # Errors
///
/// An internal error for a store failure, a tree that holds no leaf at the
/// anchor's slot or does not rebuild its checkpoint's head, and a row whose
/// tree size or root is not its checkpoint's.
pub async fn anchor_inclusion(
    log: &dyn RecordLog,
    anchor: &ReceiptAnchor,
) -> AppResult<Option<AnchorInclusion>> {
    let proof = anchor_proof(log, anchor.checkpoint_id)
        .await
        .map_err(|e| AppError::internal(format!("receipt anchor inclusion: {e}")))?;
    let Some(proof) = proof else {
        return Ok(None);
    };
    let checkpoint = &proof.anchor.checkpoint;
    if u64::try_from(anchor.tree_size).ok() != Some(checkpoint.size)
        || anchor.tree_root != checkpoint.root.to_hex()
    {
        return Err(AppError::internal(format!(
            "the anchor of checkpoint {} names a tree of {} leaves with head {}, not the checkpoint's {} leaves with head {}",
            checkpoint.id,
            anchor.tree_size,
            anchor.tree_root,
            checkpoint.size,
            checkpoint.root.to_hex()
        )));
    }
    Ok(Some(AnchorInclusion {
        leaf_index: proof.anchor.index,
        path: proof.inclusion.iter().map(Sha256::to_hex).collect(),
    }))
}

/// Whether `inclusion` proves `anchor`'s receipt is in the tree the row names.
///
/// The leaf is the anchored receipt's (`receipt_seq`, `receipt_hash`), at
/// `leaf_index`, under the row's `tree_size` and `tree_root`.
///
/// # Errors
///
/// Why it does not: a field that does not parse, or a path that does not
/// lead from that leaf to that root.
pub fn verify_anchor_inclusion(
    anchor: &ReceiptAnchor,
    inclusion: &AnchorInclusion,
) -> Result<(), String> {
    let seq = u64::try_from(anchor.receipt_seq).map_err(|_| {
        format!(
            "the anchored receipt seq {} is negative",
            anchor.receipt_seq
        )
    })?;
    let hash = Sha256::parse_hex(&anchor.receipt_hash)
        .map_err(|e| format!("the anchored receipt hash: {e}"))?;
    let size = u64::try_from(anchor.tree_size)
        .map_err(|_| format!("the anchor names a tree of {} leaves", anchor.tree_size))?;
    let root =
        Sha256::parse_hex(&anchor.tree_root).map_err(|e| format!("the anchored tree root: {e}"))?;
    let path = inclusion
        .path
        .iter()
        .map(|node| Sha256::parse_hex(node).map_err(|e| format!("an audit path node: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let leaf = Anchor { seq, hash }.leaf();
    if merkle::verify_inclusion(inclusion.leaf_index, size, &leaf, &path, &root) {
        Ok(())
    } else {
        Err(format!(
            "receipt {seq} is not at leaf {} of the signed tree of {size} leaves",
            inclusion.leaf_index
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;

    fn anchor_over(leaves: &[Sha256], seq: i64, hash: Sha256) -> ReceiptAnchor {
        ReceiptAnchor {
            receipt_seq: seq,
            receipt_hash: hash.to_hex(),
            checkpoint_id: 1,
            tree_size: i64::try_from(leaves.len()).unwrap(),
            tree_root: merkle::root(leaves).to_hex(),
            note: String::new(),
            anchored_at: Timestamp::now(),
        }
    }

    /// A path built from the tree verifies; a wrong index, a tampered node,
    /// another receipt or another root does not.
    #[test]
    fn an_audit_path_proves_the_anchored_receipt_and_nothing_else() {
        let hash = Sha256::of(b"receipt 4");
        let mut leaves: Vec<Sha256> = (0..7_u8).map(|i| Sha256::of(&[i])).collect();
        leaves[3] = Anchor { seq: 4, hash }.leaf();
        let anchor = anchor_over(&leaves, 4, hash);
        let proof = AnchorInclusion {
            leaf_index: 3,
            path: merkle::inclusion_proof(3, &leaves)
                .unwrap()
                .iter()
                .map(Sha256::to_hex)
                .collect(),
        };
        assert_eq!(
            verify_anchor_inclusion(&anchor, &proof),
            Ok(()),
            "bug: a path built from the anchored tree does not verify"
        );

        let moved = AnchorInclusion {
            leaf_index: 2,
            ..proof.clone()
        };
        assert!(
            verify_anchor_inclusion(&anchor, &moved).is_err(),
            "bug: the path verifies at another leaf index"
        );

        let mut tampered = proof.clone();
        tampered.path[0] = Sha256::of(b"forged").to_hex();
        assert!(
            verify_anchor_inclusion(&anchor, &tampered).is_err(),
            "bug: a path with a tampered node verifies"
        );

        let other_receipt = ReceiptAnchor {
            receipt_seq: 5,
            ..anchor.clone()
        };
        assert!(
            verify_anchor_inclusion(&other_receipt, &proof).is_err(),
            "bug: the path proves a receipt that is not the anchored one"
        );

        let other_root = ReceiptAnchor {
            tree_root: Sha256::of(b"another root").to_hex(),
            ..anchor
        };
        assert!(
            verify_anchor_inclusion(&other_root, &proof).is_err(),
            "bug: the path verifies under a root it does not lead to"
        );
    }
}
