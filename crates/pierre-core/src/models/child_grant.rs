// ABOUTME: A step-up child grant: the one-off T2 access an athlete approves under a live grant, confirmed with a passkey
// ABOUTME: Its step-up result and Host Profile basis, stored on the child row and stated in its receipts and introspection
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Step-up child grants (carnet#1544 slice 4b, owl PDPP §6.1, §6.2, §7.6)
//!
//! A step-up approval never edits the grant it is approved under: it records
//! a **child** of the client's live grant, an [`OAuthClientGrant`] row whose
//! [`StepUpTerms::parent_grant_id`] names that parent. The token the client
//! holds keeps naming the parent; the parent's ceiling then includes the
//! child's picked streams at the child's tier, window and budgets.
//!
//! A parent holds at most one live child: approving a new step-up revokes the
//! old child first. Revoking or replacing the parent revokes its child, and a
//! single-use child is consumed by the first call that reads data under it.
//!
//! `owner_verified` is owl's value for a passkey unlock with user
//! verification (PDPP §4.2), and that is what Dravr records it for: a passkey
//! assertion on the consent screen, bound to the screen's review digest,
//! from a passkey past its 24 h enrolment hold (carnet#1849).
//! [`StepUpTerms::auth_time`] is when that assertion verified.

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};

use super::OAuthClientGrant;

/// The `max_age` a step-up challenge names on the wire, in seconds.
///
/// RFC 9470; JF 2026-11-25: five minutes. A client reads it; approval does
/// not, since a passkey on the consent screen confirms a step-up
/// (carnet#1849).
pub const STEP_UP_MAX_AGE_SECS: i64 = 300;

/// How old a per-request Host Profile claim may be at a step-up approval, in seconds.
///
/// A `declared_request` basis stands on it: the host's round trip from the
/// challenge to the consent screen and the approval.
pub const HOST_PROFILE_CLAIM_MAX_AGE_SECS: i64 = 900;

/// How long an in-app step-up ask lives after the last refusal that
/// recorded it, in seconds (carnet#1833).
///
/// The Host Profile claim a read ask's approval may stand on lapses at the
/// same age, so a longer-lived ask would offer an approval that can no
/// longer succeed. Each refused retry records the ask again and moves its
/// expiry.
pub const PENDING_STEP_UP_TTL_SECS: i64 = HOST_PROFILE_CLAIM_MAX_AGE_SECS;

/// What an in-app step-up ask asks the athlete to approve (carnet#1833): the
/// kind of child grant an approval stores under the app's parent grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingStepUpKind {
    /// A single-use read of named T2 streams beyond the grant
    /// (a `one_off_question` read child)
    OneOffRead,
    /// Proposing records to named streams (a `pdpp:agent_write` child)
    AgentWrite,
}

impl PendingStepUpKind {
    /// The stored value (`pending_step_ups.kind`), as the table's CHECK
    /// lists it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneOffRead => "one_off_read",
            Self::AgentWrite => "agent_write",
        }
    }

    /// The kind a stored value names; `None` for a value this server never
    /// writes.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "one_off_read" => Some(Self::OneOffRead),
            "agent_write" => Some(Self::AgentWrite),
            _ => None,
        }
    }
}

/// A per-request Host Profile claim `/mcp` saw on a call a step-up would
/// cure (owl §6.2 carrier B): what a step-up of a client with no metadata
/// document stands on (`declared_request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProfileClaim {
    /// The live parent grant the call was made under
    pub client_grant_id: String,
    /// The tier the call declared (`T2`)
    pub tier_max: String,
    /// When `/mcp` saw it
    pub seen_at: Timestamp,
}

impl HostProfileClaim {
    /// Whether this claim declares T2 and is at most
    /// [`HOST_PROFILE_CLAIM_MAX_AGE_SECS`] old at `now`.
    #[must_use]
    pub fn stands_at(&self, now: Timestamp) -> bool {
        let age = now.epoch_seconds() - self.seen_at.epoch_seconds();
        self.tier_max.eq_ignore_ascii_case("t2")
            && (0..=HOST_PROFILE_CLAIM_MAX_AGE_SECS).contains(&age)
    }
}

/// The scope an agent-write grant's row and its tokens carry.
///
/// Owl PDPP §4.5, carnet#1544 slice 4c: a profile grant's, or a write
/// child's inside an MCP package. The authorization server sets it; it parses
/// to no `OAuthScope`, so it opens no tool.
pub const AGENT_WRITE_SCOPE: &str = "pdpp:agent_write";

/// The step-up assurance a child records (owl §4.2 `acr`).
pub const OWNER_VERIFIED_ACR: &str = "owner_verified";

/// How a host satisfied Host Profile T2 (owl §6.2 `basis`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostProfileBasis {
    /// A `mcp_host_profile` member in the client's CIMD document, read at
    /// consent (carrier A)
    DeclaredCimd,
    /// The per-request `_meta` host-profile extension, seen on the request
    /// that triggered consent and checked again on every call (carrier B)
    DeclaredRequest,
    /// Dravr's own assessment of the host, which outranks its declaration
    Assessed,
}

impl HostProfileBasis {
    /// The stored value (`oauth_client_grants.host_profile_basis`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeclaredCimd => "declared_cimd",
            Self::DeclaredRequest => "declared_request",
            Self::Assessed => "assessed",
        }
    }

    /// The basis a stored value names; `None` for a value this server never
    /// writes, which then opens nothing.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "declared_cimd" => Some(Self::DeclaredCimd),
            "declared_request" => Some(Self::DeclaredRequest),
            "assessed" => Some(Self::Assessed),
            _ => None,
        }
    }
}

/// What a step-up child records beside an ordinary grant's columns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepUpTerms {
    /// The live grant the child was approved under
    pub parent_grant_id: String,
    /// When the athlete's passkey confirmed the approval on the consent
    /// screen (RFC 9470 `auth_time`)
    pub auth_time: Timestamp,
    /// The assurance recorded: [`OWNER_VERIFIED_ACR`]
    pub acr: String,
    /// How the host satisfied Host Profile T2
    pub host_profile_basis: HostProfileBasis,
    /// The highest tier the host declared it handles (`T2`)
    pub host_profile_tier: String,
}

impl StepUpTerms {
    /// Whether these terms open T2: the athlete stepped up as owl asks and the
    /// host declared T2. The athlete's own `sensitive_t2` switch, and the
    /// per-request claim, are asked on every call besides.
    #[must_use]
    pub fn opens_t2(&self) -> bool {
        self.acr == OWNER_VERIFIED_ACR && self.host_profile_tier.eq_ignore_ascii_case("t2")
    }
}

/// A child grant: its row, and its step-up terms.
#[derive(Debug, Clone)]
pub struct ChildGrant {
    /// The row, as every grant's
    pub grant: OAuthClientGrant,
    /// What the step-up recorded
    pub terms: StepUpTerms,
}

/// An agent-write child grant: the writes a host's MCP package may propose
/// (owl PDPP §7.3, carnet#1544 slice 4c binding B).
///
/// Its row carries scope [`AGENT_WRITE_SCOPE`] and the approved agent-write
/// document, whose `step_up_result` holds the passkey confirmation it stood on; it
/// records no Host Profile and none of a step-up child's columns. A parent
/// holds at most one live write child beside its step-up child.
#[derive(Debug, Clone)]
pub struct WriteChildGrant {
    /// The row, as every grant's
    pub grant: OAuthClientGrant,
    /// The live read grant of the package it is approved under
    pub parent_grant_id: String,
}

/// The step-up a receipt or introspection states (owl §4.2 `step_up_result`):
/// when and how the athlete stepped up. `device` is always null: no device
/// key signs a Dravr approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepUpResult {
    /// When the athlete signed in, RFC 3339
    pub satisfied_at: String,
    /// The assurance recorded
    pub acr: String,
    /// The approving device; none
    pub device: Option<String>,
}

impl StepUpResult {
    /// The result `terms` record.
    #[must_use]
    pub fn of(terms: &StepUpTerms) -> Self {
        Self {
            satisfied_at: terms.auth_time.to_rfc3339(),
            acr: terms.acr.clone(),
            device: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(acr: &str, tier: &str) -> StepUpTerms {
        StepUpTerms {
            parent_grant_id: "parent".to_owned(),
            auth_time: Timestamp::now(),
            acr: acr.to_owned(),
            host_profile_basis: HostProfileBasis::DeclaredCimd,
            host_profile_tier: tier.to_owned(),
        }
    }

    #[test]
    fn only_owner_verified_and_a_t2_host_open_t2() {
        assert!(terms(OWNER_VERIFIED_ACR, "T2").opens_t2(), "bug: closed");
        assert!(terms(OWNER_VERIFIED_ACR, "t2").opens_t2(), "bug: case");
        assert!(
            !terms("password", "T2").opens_t2(),
            "bug: any acr opened T2"
        );
        assert!(
            !terms(OWNER_VERIFIED_ACR, "T1").opens_t2(),
            "bug: a T1 host opened T2"
        );
    }

    #[test]
    fn a_stored_basis_reads_back_and_an_unknown_one_opens_nothing() {
        for basis in [
            HostProfileBasis::DeclaredCimd,
            HostProfileBasis::DeclaredRequest,
            HostProfileBasis::Assessed,
        ] {
            assert_eq!(
                HostProfileBasis::parse(basis.as_str()),
                Some(basis),
                "bug: round trip"
            );
        }
        assert_eq!(
            HostProfileBasis::parse("verified_somehow"),
            None,
            "bug: a basis this server never writes read"
        );
    }

    #[test]
    fn a_stored_step_up_kind_reads_back_and_an_unknown_one_reads_none() {
        for kind in [PendingStepUpKind::OneOffRead, PendingStepUpKind::AgentWrite] {
            assert_eq!(
                PendingStepUpKind::parse(kind.as_str()),
                Some(kind),
                "bug: round trip"
            );
        }
        assert_eq!(
            PendingStepUpKind::parse("profile_write"),
            None,
            "bug: a kind this server never writes read"
        );
    }

    #[test]
    fn a_step_up_result_names_no_device() {
        let result = StepUpResult::of(&terms(OWNER_VERIFIED_ACR, "T2"));
        assert_eq!(result.acr, OWNER_VERIFIED_ACR, "bug: acr");
        assert_eq!(result.device, None, "bug: a device was claimed");
    }
}
