// ABOUTME: The OAuth scope vocabulary this resource server defines, publishes and enforces
// ABOUTME: Five coarse names, each derived from a tool capability flag — never a per-tool table
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The OAuth 2.1 scope vocabulary.
//!
//! Three names — `fitness:read`, `activities:read`, `profile:read` — were
//! published in both metadata documents and enforced nowhere: an
//! advertised-but-empty surface. This module is the vocabulary those names
//! should have named, and it is deliberately *coarse*.
//!
//! Coarse, because the alternatives are worse. A scope per tool is ~110 names
//! no athlete can read on a consent screen. A scope per capability flag would
//! publish `requires_tenant` and `requires_provider` as things to consent to —
//! those flags are runtime requirements, not permissions. Only four of the
//! platform's flags describe *what a caller may do*, so those four are the
//! whole vocabulary, and the mapping from them is mechanical. A per-tool table
//! would drift from what the tools declare; a derivation cannot.
//!
//! `activities:read` is gone. Nothing mapped to it — activities are fitness
//! data, reached under `fitness:read` — so publishing it asked clients to
//! request a grant this server would never check.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};

/// The `OpenID` Connect Core §11 scope a client names to say it will act while
/// the athlete is away, which is what holding a refresh token is.
///
/// Not a member of [`OAuthScope`]: it grants no tool and no data, so it is
/// never enforced, never carried in a token's `scope` claim and never rendered
/// as a permission on the consent screen. This server issues a refresh token
/// to every authorization-code exchange, so the name changes nothing about
/// what is minted; it is accepted and published so a client that asks for it
/// (a spec-following one requests everything in `scopes_supported`) is not
/// refused with `invalid_scope`.
pub const OFFLINE_ACCESS: &str = "offline_access";

/// One name in this server's OAuth scope vocabulary.
///
/// The wire form is the `:`-separated string, which is what appears in an
/// authorization request, in the `scope` claim of a minted token, in
/// `scopes_supported` on both metadata documents, and in the `scope` parameter
/// of an RFC 6750 `insufficient_scope` challenge. [`Self::as_str`] is the one
/// place that spelling lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OAuthScope {
    /// Read the athlete's fitness data — activities, stats, sleep, analytics.
    #[serde(rename = "fitness:read")]
    FitnessRead,
    /// Create or modify the athlete's fitness data — goals, plans, logged work.
    #[serde(rename = "fitness:write")]
    FitnessWrite,
    /// Read who the athlete is — profile, configuration, which providers are linked.
    #[serde(rename = "profile:read")]
    ProfileRead,
    /// Change who the athlete is — profile fields, configuration, provider links.
    #[serde(rename = "profile:write")]
    ProfileWrite,
    /// Operate the server. Held by admins, never delegated to an integration.
    #[serde(rename = "admin")]
    Admin,
}

impl OAuthScope {
    /// Every scope this server defines, in declaration order.
    ///
    /// `scopes_supported` is served from this constant (its delegable part,
    /// [`Self::delegable_as_str`]) rather than a literal list, so a scope
    /// cannot be enforced without being published or published without being
    /// enforceable — which is exactly how the three names this replaces came
    /// to mean nothing. `admin` is the one name enforced but not published: a
    /// client can never be granted it, so advertising it would only invite a
    /// request the authorization server has to refuse.
    pub const ALL: [Self; 5] = [
        Self::FitnessRead,
        Self::FitnessWrite,
        Self::ProfileRead,
        Self::ProfileWrite,
        Self::Admin,
    ];

    /// The grant carried by a credential that is the athlete acting directly —
    /// a signed-in session, their own API key, a linked messaging channel —
    /// rather than a third party acting on their behalf.
    ///
    /// Every scope, `admin` included, and that is not a grant of admin. Scope
    /// answers *how narrow is this delegation*; the role gate answers *who is
    /// this*, and both still have to pass. A direct credential is not narrowed
    /// at all, so withholding `admin` here would encode the role decision in
    /// the wrong axis — and then an admin's own API key would be refused an
    /// admin tool for the wrong reason, or a non-admin's session would look
    /// like it had been granted something it had not.
    ///
    /// Only an OAuth grant is narrower than this, which is the whole point: the
    /// delegation axis exists for third parties.
    #[must_use]
    pub fn self_grant() -> Vec<Self> {
        Self::ALL.to_vec()
    }

    /// The grant a client gets when it registers or authorizes without asking
    /// for one (RFC 7591 §3.1.1, RFC 6749 §3.3), and the grant the `/mcp` 401
    /// challenge names.
    ///
    /// Read and write, never `admin` (JF, 2026-11-30): an assistant
    /// the athlete adds is asked once, on the consent screen, for everything it
    /// needs to act for them, so `connect_provider`, `set_goal` and the other
    /// writes are listed from its first connection. A read-only first grant
    /// hid those tools, and no host could then ask for more. The consent screen
    /// renders this same list, so what the athlete is shown and what the
    /// client is issued cannot disagree.
    #[must_use]
    pub fn default_grant() -> Vec<Self> {
        Self::delegable_grant()
    }

    /// Read access only: what a server-to-server client registered by the
    /// platform holds, and what a turn that may only suggest runs under.
    #[must_use]
    pub fn read_only_grant() -> Vec<Self> {
        vec![Self::FitnessRead, Self::ProfileRead]
    }

    /// The widest grant a third party can hold: every delegable scope, never
    /// `admin`.
    ///
    /// What a personal MCP token carries (carnet#788). The athlete minted it
    /// for one MCP client on purpose, so it reaches everything they can do
    /// over MCP, but it stays a delegation: every route that reads no scope
    /// refuses the token by its kind, not by the width of this grant.
    #[must_use]
    pub fn delegable_grant() -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|scope| scope.is_delegable())
            .collect()
    }

    /// Whether a third party may *ask* for this scope.
    ///
    /// Everything but `admin`. A client never asks for `admin` and it is never
    /// published: registration, a client metadata document and the
    /// client-credentials grant refuse it, and `scopes_supported` leaves it
    /// out. The one way an OAuth grant holds it is an admin ticking Admin
    /// access on the consent screen, for the platform's own `/mcp` or `/a2a`
    /// resource; the authorization server keeps it only while the user is an
    /// admin (`admin_grant` in pierre-auth, carnet#1511).
    #[must_use]
    pub const fn is_delegable(self) -> bool {
        !matches!(self, Self::Admin)
    }

    /// Whether `granted` is the whole [`Self::self_grant`].
    ///
    /// Half of how a route that reads no scope tells the athlete acting
    /// directly from a third party acting for them, and never the whole of it:
    /// a session is a token that names no third-party client *and* holds this
    /// (`Claims::is_session` in pierre-auth). The split is sound because
    /// every token the authorization server mints for an application names
    /// that application, and it mints none naming one of Dravr's own apps,
    /// not because no delegation holds `admin`: a delegated token holding
    /// every scope is still a delegation. What this half adds is the token
    /// that names no client: with a narrower grant it was minted before the
    /// `client_id` claim existed (a delegation) or before the `scope` claim
    /// did, and is not taken for a session.
    #[must_use]
    pub fn is_self_grant(granted: &[Self]) -> bool {
        Self::ALL.iter().all(|scope| granted.contains(scope))
    }

    /// The grant a client *asks for* — at registration (RFC 7591 §2) or at
    /// authorization (RFC 6749 §3.3) — or [`Self::default_grant`] when it
    /// names none.
    ///
    /// Stricter than [`Self::parse_granted`], which reads a grant that was
    /// already minted. A request is where an unknown name is the client's error
    /// to hear about, and where `admin` is refused outright: no client may ask
    /// for it. An authorization request drops `admin` before it reaches here,
    /// because there it is offered on the consent screen instead
    /// (`without_admin` in pierre-auth).
    ///
    /// # Errors
    ///
    /// [`AppError::invalid_input`] naming the first scope that is unknown or
    /// not delegable. The message is written for the client that sent it.
    pub fn requested_grant(scope: Option<&str>) -> AppResult<Vec<Self>> {
        let mut requested = Vec::new();
        for name in scope.unwrap_or_default().split_whitespace() {
            if name == OFFLINE_ACCESS {
                continue;
            }
            let parsed = Self::from_str(name)?;
            if !parsed.is_delegable() {
                return Err(AppError::invalid_input(format!(
                    "the '{parsed}' scope is never delegated to an application"
                )));
            }
            requested.push(parsed);
        }
        if requested.is_empty() {
            return Ok(Self::default_grant());
        }
        requested.sort_unstable();
        requested.dedup();
        Ok(requested)
    }

    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FitnessRead => "fitness:read",
            Self::FitnessWrite => "fitness:write",
            Self::ProfileRead => "profile:read",
            Self::ProfileWrite => "profile:write",
            Self::Admin => "admin",
        }
    }

    /// What holding this scope lets a client do, in one line.
    ///
    /// Published beside the name wherever a document maps scope names to
    /// descriptions — the A2A agent card's OAuth flow — so the vocabulary and
    /// its explanation live in one place.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::FitnessRead => {
                "Read the athlete's fitness data: activities, stats, sleep, analytics"
            }
            Self::FitnessWrite => {
                "Create or modify the athlete's fitness data: goals, plans, logged work"
            }
            Self::ProfileRead => "Read the athlete's profile, configuration and linked providers",
            Self::ProfileWrite => "Change the athlete's profile, configuration and provider links",
            Self::Admin => "Operate the server",
        }
    }

    /// The scopes a client can be granted, as wire strings — what
    /// `scopes_supported` publishes on both metadata documents.
    ///
    /// A spec-following MCP client requests exactly this list at registration
    /// and at authorization (the MCP scope-selection strategy falls back to the
    /// protected resource's `scopes_supported`), so a name listed here that the
    /// authorization server refuses would fail every such client's connection.
    #[must_use]
    pub fn delegable_as_str() -> Vec<&'static str> {
        Self::delegable_grant()
            .into_iter()
            .map(Self::as_str)
            .collect()
    }

    /// Every name `scopes_supported` publishes: the delegable scopes plus
    /// [`OFFLINE_ACCESS`], which [`Self::requested_grant`] accepts without
    /// granting anything.
    #[must_use]
    pub fn advertised_as_str() -> Vec<&'static str> {
        let mut names = Self::delegable_as_str();
        names.push(OFFLINE_ACCESS);
        names
    }

    /// Parse a space-delimited `scope` string, the RFC 6749 §3.3 wire form.
    ///
    /// This is how a third party's grant enters the system — an OAuth access
    /// token's claim, or an A2A client-credentials token's. Such a caller acts
    /// FOR the athlete rather than as them, so its grant is whatever it was
    /// issued and never [`Self::self_grant`]: the delegation axis exists for
    /// exactly this case.
    ///
    ///
    /// Unknown names are dropped rather than refused. A resource server reads
    /// this from a token another party minted; refusing the whole grant because
    /// one name is unrecognised would deny a caller whose remaining scopes are
    /// perfectly sufficient. The authorization endpoint is where an unknown
    /// scope is an `invalid_scope` error — that check already exists and runs
    /// against the client's registered scope.
    #[must_use]
    pub fn parse_granted(scope: &str) -> Vec<Self> {
        let mut granted: Vec<Self> = scope
            .split_whitespace()
            .filter_map(|name| Self::from_str(name).ok())
            .collect();
        granted.sort_unstable();
        granted.dedup();
        granted
    }

    /// Render a grant back to the space-delimited wire form.
    #[must_use]
    pub fn render_granted(granted: &[Self]) -> String {
        granted
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl fmt::Display for OAuthScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OAuthScope {
    type Err = AppError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "fitness:read" => Ok(Self::FitnessRead),
            "fitness:write" => Ok(Self::FitnessWrite),
            "profile:read" => Ok(Self::ProfileRead),
            "profile:write" => Ok(Self::ProfileWrite),
            "admin" => Ok(Self::Admin),
            other => Err(AppError::invalid_input(format!(
                "unknown OAuth scope '{other}'"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_access_is_accepted_and_grants_nothing() -> AppResult<()> {
        let granted = OAuthScope::requested_grant(Some("fitness:read offline_access"))?;
        assert_eq!(granted, vec![OAuthScope::FitnessRead]);
        assert_eq!(
            OAuthScope::requested_grant(Some("offline_access"))?,
            OAuthScope::default_grant(),
            "asking for nothing but offline_access is asking for the default grant"
        );
        Ok(())
    }

    #[test]
    fn the_default_grant_reads_and_writes_but_never_administers() {
        let default = OAuthScope::default_grant();
        for scope in [
            OAuthScope::FitnessRead,
            OAuthScope::FitnessWrite,
            OAuthScope::ProfileRead,
            OAuthScope::ProfileWrite,
        ] {
            assert!(default.contains(&scope), "the default lacks {scope}");
        }
        assert!(!default.contains(&OAuthScope::Admin));
        assert!(
            !OAuthScope::read_only_grant()
                .iter()
                .any(|scope| matches!(scope, OAuthScope::FitnessWrite | OAuthScope::ProfileWrite)),
            "the read-only grant writes"
        );
    }

    #[test]
    fn offline_access_is_published_but_is_not_a_scope() {
        assert!(OAuthScope::advertised_as_str().contains(&OFFLINE_ACCESS));
        assert!(!OAuthScope::delegable_as_str().contains(&OFFLINE_ACCESS));
        assert!(OAuthScope::from_str(OFFLINE_ACCESS).is_err());
    }

    #[test]
    fn unknown_and_admin_scopes_are_still_refused() {
        assert!(OAuthScope::requested_grant(Some("nonsense offline_access")).is_err());
        assert!(OAuthScope::requested_grant(Some("admin offline_access")).is_err());
    }
}
