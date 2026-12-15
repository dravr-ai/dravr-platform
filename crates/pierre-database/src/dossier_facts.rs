// ABOUTME: Groups pierre-memory UserFacts into the Dossier's pillar/north-star/medical buckets
// ABOUTME: Shared by the SQLite and Postgres compose_dossier impls so they stay identical
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::{BTreeMap, HashSet};

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{DossierFact, Pillar};
use pierre_memory::{FactKind, UserFact};

/// Upper bound on facts pulled for the per-user context bundle. Higher than the
/// flat-recall limit because facts now fan across six pillars + North Star +
/// medical. The renderer's token budget holds a window this size, so past it
/// this bound is what keeps a fact out of the prompt, unless it is one of
/// [`GUARANTEED_KINDS`] or an answer to a guided interview, which are read on
/// their own, each read under this bound too.
pub(crate) const FACT_BUNDLE_LIMIT: i64 = 40;

/// The kinds read on their own beside the recency window, so that newer facts
/// of another kind never keep one out of the dossier: who the athlete is and
/// what is unsafe for them (North Star, medical), then what the agent must not
/// plan without (what hurts, what they train for, when they can train). The
/// prompt admits the last three ahead of every other kind.
pub(crate) const GUARANTEED_KINDS: [FactKind; 5] = [
    FactKind::Medical,
    FactKind::NorthStar,
    FactKind::Injury,
    FactKind::Goal,
    FactKind::Schedule,
];

/// Whether a fact read for its kind ([`GUARANTEED_KINDS`]) is worth bringing
/// back from outside the recency window.
///
/// An injury, a goal or a training day past its horizon is not: the athlete has
/// replaced it, by answering the interview again or setting a new goal. A
/// medical flag is, marked stale, because it stays true until they say
/// otherwise; so is the North Star.
pub(crate) fn guaranteed_by_kind(fact: &UserFact, now: Timestamp) -> bool {
    matches!(fact.kind, FactKind::Medical | FactKind::NorthStar)
        || fact.valid_until.is_none_or(|until| until >= now)
}

/// The Dossier's pillar-context buckets, grouped from a flat fact list.
pub(crate) struct DossierFactBuckets {
    /// Pillar-tagged facts keyed by pillar.
    pub pillars: BTreeMap<Pillar, Vec<DossierFact>>,
    /// North Star (life-motivation) facts.
    pub north_star: Vec<DossierFact>,
    /// Medical / PAR-Q flags.
    pub medical: Vec<DossierFact>,
}

/// Fallback pillar for a fact recorded before pillar tagging (`pillar` is
/// `None`). Fuelling, sleep, resilience, and connection are not inferable from
/// an untagged legacy row, so untagged facts land on the broadest fitness
/// pillar rather than guessing — this just keeps them visible in the bundle.
/// New facts carry an explicit pillar set by their caller.
const FALLBACK_PILLAR: Pillar = Pillar::TrainingAndMovement;

/// Project a single `UserFact` into a `DossierFact`, computing staleness
/// against `now`.
fn project(fact: &UserFact, now: Timestamp) -> DossierFact {
    DossierFact {
        kind: fact.kind.as_str().to_owned(),
        predicate_code: fact.predicate_code.as_str().to_owned(),
        object: fact.object.clone(),
        confidence: fact.confidence,
        source: fact.source.as_str().to_owned(),
        created_at: fact.created_at,
        updated_at: fact.updated_at,
        valid_until: fact.valid_until,
        stale: fact.valid_until.is_some_and(|vu| vu < now),
    }
}

/// Group a flat fact list into the Dossier's pillar / north-star / medical
/// buckets. North Star and medical facts are routed to their own buckets;
/// every other fact lands in its pillar (or the kind's fallback pillar).
///
/// Facts are de-duplicated by id, so callers may safely concatenate several
/// fact reads (e.g. a recency-bounded general fetch unioned with by-kind
/// fetches that guarantee safety-critical kinds reach the renderer).
pub(crate) fn group_facts(facts: &[UserFact], now: Timestamp) -> DossierFactBuckets {
    let mut buckets = DossierFactBuckets {
        pillars: BTreeMap::new(),
        north_star: Vec::new(),
        medical: Vec::new(),
    };
    let mut seen: HashSet<&str> = HashSet::new();
    for fact in facts {
        if !seen.insert(fact.id.as_str()) {
            continue;
        }
        let projected = project(fact, now);
        match fact.kind {
            FactKind::NorthStar => buckets.north_star.push(projected),
            FactKind::Medical => buckets.medical.push(projected),
            _ => {
                let pillar = fact.pillar.unwrap_or(FALLBACK_PILLAR);
                buckets.pillars.entry(pillar).or_default().push(projected);
            }
        }
    }
    buckets
}
