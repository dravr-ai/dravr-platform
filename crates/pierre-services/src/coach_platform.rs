// ABOUTME: The coaching platforms a coach's own account reads group athletes through: every provider declaring COACH_ROSTER
// ABOUTME: Each platform reads its coach's roster and hands a delegated read the coach's credential; the link flow is shared
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Coach platforms
//!
//! A coach whose athletes train on a coaching platform reads them through
//! the coach's own account there: `TrainingPeaks` through the coach's signed-in
//! session, Intervals.icu through the coach's personal API key, any other
//! platform through the OAuth grant or API key stored by the human coach. The
//! linking flow (`crate::delegated_connections`) and the read path are the
//! same for all; what differs is behind [`CoachPlatform`]:
//!
//! - how the coach's roster is read, and what the account must be for it to
//!   be read at all ([`CoachPlatform::read_roster`]);
//! - which credential a delegated read is handed
//!   ([`CoachPlatform::coach_credentials`]);
//! - whether a coach account keeps a calendar of its own
//!   ([`CoachPlatform::own_calendar_refusal`]);
//! - whether the coach's credential reads a linked member's wellness, which
//!   a link then asks the member's consent for
//!   ([`CoachPlatform::reads_member_wellness`]).
//!
//! A provider is a coaching platform because its descriptor declares
//! [`COACH_ROSTER`](pierre_providers::spi::ProviderCapabilities::COACH_ROSTER),
//! never because of its name: the registry's
//! [`coach_roster_providers`](pierre_providers::registry::ProviderRegistry::coach_roster_providers)
//! is the one list ([`coach_platforms`](crate::coach_platform::coach_platforms)).
//! Its factory's delegated reads
//! ([`pierre_providers::delegation::DelegatedReads`]) build the provider fixed
//! to one athlete. `TrainingPeaks` and Intervals.icu keep their own rules
//! (a signed-in session and a coach account role; an API key only); every
//! other platform reads its roster with
//! [`read_coach_roster`](pierre_providers::CoreFitnessProvider::read_coach_roster)
//! through the coach's stored credential, as it was stored.

use async_trait::async_trait;
use dravr_sciotte::models::AuthSession;
use pierre_core::constants::oauth_providers::{INTERVALS_ICU, SCIOTTE_TRAININGPEAKS};
use pierre_core::errors::AppResult;
use pierre_core::models::{ProviderAccountRole, RosterAthlete, TenantId, UserOAuthToken};
use pierre_database::repositories::ProviderPurge;
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_providers::backend_resolver::user_facing_name;
use pierre_providers::delegation::CoachRoster;
use pierre_providers::registry::ProviderRegistry;
use pierre_providers::sciotte_provider::SciotteTarget;
#[cfg(doc)]
use pierre_providers::spi::ProviderCapabilities;
use pierre_providers::token_writeback::StoredTokenRow;
use pierre_providers::{credential_kind, CredentialKind, OAuth2Credentials};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use crate::coach_access_evidence::file_request_after_live_read;
use crate::delegation_refusal::Refusal;
use crate::trainingpeaks_accounts::{
    account_role, coach_binding, email_binding, record_trainingpeaks_profile,
    trainingpeaks_profile, EmailBinding,
};

/// What a roster read is given: the coach, their stored credential, and the
/// account role recorded on their connection (`None` while never read).
#[derive(Clone, Copy, Debug)]
pub struct RosterRead<'a> {
    /// Repositories the read records what it learns in.
    pub repos: &'a RepositoryRegistry,
    /// The provider purge the read deletes misfiled activities through.
    pub purge: &'a dyn ProviderPurge,
    /// Builds the provider an API-backed platform reads through.
    pub registry: &'a ProviderRegistry,
    /// The coach whose roster is read.
    pub coach_user_id: Uuid,
    /// The tenant holding the coach's credential.
    pub coach_tenant: TenantId,
    /// The coach's own stored credential for the platform.
    pub token: &'a UserOAuthToken,
    /// The account role recorded on the coach's connection.
    pub recorded_role: Option<ProviderAccountRole>,
}

/// A coaching platform whose coach account reads the athletes who share with
/// it.
#[async_trait]
pub trait CoachPlatform: Send + Sync {
    /// The backend whose stored credential, connection and links are the
    /// platform's (`sciotte_trainingpeaks`, `intervals_icu`).
    fn backend(&self) -> &'static str;

    /// The platform as clients and the athlete name it (`trainingpeaks`,
    /// `intervals_icu`).
    fn user_facing(&self) -> &'static str {
        user_facing_name(self.backend())
    }

    /// The platform's brand, as words name it.
    fn brand(&self) -> &'static str;

    /// Whether a roster cached for a coach whose connection records
    /// `recorded_role` may be served without a live read. A live read is what
    /// checks the account, so a roster is served from the cache only once
    /// nothing is left to learn by reading it again.
    fn serves_cached_roster(&self, recorded_role: Option<ProviderAccountRole>) -> bool;

    /// The athletes the coach's account coaches, read live through the
    /// coach's stored credential, once the account is the coach's own.
    ///
    /// # Errors
    ///
    /// Returns a [`Refusal`] error with its reason when the account cannot
    /// serve a roster to this coach, the provider error when it cannot be
    /// read, or a repository error.
    async fn read_roster(&self, read: RosterRead<'_>) -> AppResult<Vec<RosterAthlete>>;

    /// The credentials a delegated read is handed from the coach's stored
    /// `token`, or `None` when that credential cannot read athletes.
    fn coach_credentials(&self, token: &UserOAuthToken) -> Option<OAuth2Credentials>;

    /// What a read of a coach account's own calendar answers on a platform
    /// whose coach accounts keep none; `None` where a coach account is also
    /// an athlete's, whose own calendar reads as any other.
    fn own_calendar_refusal(&self) -> Option<String>;

    /// Whether the coach's credential reads the wellness (sleep, HRV,
    /// resting heart rate, weight, daily note) of an athlete who shares with
    /// them, so a link can ask the member's consent to sync it. None does
    /// unless it says so.
    fn reads_member_wellness(&self) -> bool {
        false
    }

    /// Whether the coach's credential reads an athlete only while the
    /// coach's roster lists them, so every read through it checks the roster
    /// first ([`crate::delegated_connections::coach_roster_entry`]). Where
    /// the roster is the only place an athlete's leave shows, a read the
    /// platform still answers proves nothing. None does unless it says so.
    fn roster_gates_reads(&self) -> bool {
        false
    }

    /// What the athlete does on the platform so the coach's account may
    /// `access` their calendar, in words a refusal to the coach ends with;
    /// `None` where the platform names no such step.
    fn coach_access_step(&self, _access: CoachAccess) -> Option<String> {
        None
    }

    /// What an athlete does on the platform to let their coaches' apps reach
    /// their data, on a platform whose coach roster lists an athlete only
    /// once they have, in words a refusal on the athlete's side carries.
    /// A roster drops such an athlete when they turn the setting off, never
    /// only when they leave the coach. `None` where the platform asks no such
    /// opt-in.
    fn app_access_step(&self) -> Option<String> {
        None
    }
}

/// What a coach's account does with an athlete's calendar through a link,
/// which decides how a refusal words it and the step it names
/// ([`CoachPlatform::coach_access_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoachAccess {
    /// Reads the athlete's planned calendar.
    Read,
    /// Writes workouts onto it.
    Write,
}

impl CoachAccess {
    /// The verb, as "the link writes nothing".
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Read => "reads",
            Self::Write => "writes",
        }
    }

    /// The participle, as "the calendar cannot be written".
    #[must_use]
    pub const fn participle(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "written",
        }
    }

    /// The bare verb, as "to write their calendar".
    #[must_use]
    pub const fn infinitive(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// `TrainingPeaks`, read on the session-read service through the coach's session.
///
/// A `TrainingPeaks` coach account keeps no calendar of its own, and only an
/// account `TrainingPeaks` reports as a coach's lists a roster.
struct TrainingPeaksPlatform;

#[async_trait]
impl CoachPlatform for TrainingPeaksPlatform {
    fn backend(&self) -> &'static str {
        SCIOTTE_TRAININGPEAKS
    }

    fn brand(&self) -> &'static str {
        SciotteTarget::TrainingPeaks.brand()
    }

    fn serves_cached_roster(&self, recorded_role: Option<ProviderAccountRole>) -> bool {
        recorded_role == Some(ProviderAccountRole::Coach)
    }

    /// The roster the coach's session reads live, once the account it signed
    /// in to is a coach account whose email is the coach's verified Dravr
    /// email.
    ///
    /// The read records the account's role when it differs from the one
    /// recorded, which grants `manages_roster` to a bound coach account; an
    /// unchanged role re-grants nothing, and a coach account that is not the
    /// coach's own loses the grant either way.
    async fn read_roster(&self, read: RosterRead<'_>) -> AppResult<Vec<RosterAthlete>> {
        let session = serde_json::from_str::<AuthSession>(read.token.access_token.expose_secret())
            .map_err(|_| Refusal::ReconnectNeeded.error(Some(self)))?;
        let read_from = StoredTokenRow::of(read.token)?;
        let tokens = &*read.repos.oauth_tokens;
        let profile = match trainingpeaks_profile(read.registry, tokens, &read_from, &session).await
        {
            Ok(profile) => profile,
            Err(e) if e.provider_auth_required_provider().is_some() => {
                return Err(Refusal::ReconnectNeeded.error(Some(self)));
            }
            Err(e) => return Err(e),
        };
        let role = account_role(&profile);
        let binding = match (read.recorded_role == Some(role), role) {
            (true, ProviderAccountRole::Coach) => Some(
                coach_binding(read.repos, read.coach_user_id, read.coach_tenant, &profile).await?,
            ),
            (true, ProviderAccountRole::Athlete) => None,
            (false, _) => {
                record_trainingpeaks_profile(
                    read.repos,
                    read.purge,
                    read.coach_user_id,
                    read.coach_tenant,
                    &profile,
                )
                .await?
                .binding
            }
        };
        if role != ProviderAccountRole::Coach {
            return Err(Refusal::NotCoachAccount.error(Some(self)));
        }
        if let Some(refusal) = binding.and_then(Refusal::coach_account) {
            return Err(refusal.error(Some(self)));
        }
        Ok(profile
            .coached_athletes
            .into_iter()
            .map(|athlete| RosterAthlete::new(athlete.id, athlete.display_name, athlete.email))
            .collect())
    }

    /// The coach's signed-in session, stored as the token's access token.
    fn coach_credentials(&self, token: &UserOAuthToken) -> Option<OAuth2Credentials> {
        Some(OAuth2Credentials {
            client_id: String::new(),
            client_secret: SecretString::default(),
            access_token: Some(token.access_token.clone()),
            refresh_token: None,
            expires_at: token.expires_at,
            scopes: vec![],
            kind: CredentialKind::OAuthBearer,
            request_budget: None,
        })
    }

    fn own_calendar_refusal(&self) -> Option<String> {
        Some(SciotteTarget::TrainingPeaks.coach_account_refusal())
    }
}

/// Intervals.icu, read through the coach's personal API key.
///
/// Intervals.icu lists a coach's athletes (`GET /api/v1/athletes`) for an API
/// key only, and serves a coach each athlete who shares with them at that
/// athlete's own path. A coach account there trains too, so its own calendar
/// reads as any athlete's.
///
/// A key earns no `manages_roster`: a second account of one person's can give
/// their first edit access, so a roster proves no coaching and the grant
/// stays an admin's (ADR-018). Instead, a live read of a bound key whose
/// roster coaches an active athlete files the account's coach-access request,
/// once ([`crate::coach_access_evidence`]), for an admin to grant in one
/// tap.
struct IntervalsIcuPlatform;

#[async_trait]
impl CoachPlatform for IntervalsIcuPlatform {
    fn backend(&self) -> &'static str {
        INTERVALS_ICU
    }

    fn brand(&self) -> &'static str {
        "Intervals.icu"
    }

    // An Intervals.icu account carries no role to learn: every live read
    // checks the same email binding, so a cached roster is as good as one.
    fn serves_cached_roster(&self, _recorded_role: Option<ProviderAccountRole>) -> bool {
        true
    }

    /// The roster the coach's API key lists, once the account the key
    /// belongs to shares an email that is the coach's verified Dravr email.
    ///
    /// The live roster also files the account's coach-access request when it
    /// coaches an active athlete; a failure to file is logged and never fails
    /// the read.
    async fn read_roster(&self, read: RosterRead<'_>) -> AppResult<Vec<RosterAthlete>> {
        let credentials = self
            .coach_credentials(read.token)
            .ok_or_else(|| Refusal::ApiKeyRequired.error(Some(self)))?;
        let (roster, binding) = live_api_roster(self, read, credentials).await?;
        file_request_after_live_read(read.repos, read.coach_user_id, &roster, binding).await;
        bound_athletes(self, roster, binding)
    }

    /// The coach's API key, with the coach's own athlete id: an OAuth grant
    /// cannot list a coach's athletes, so it reads none of them.
    fn coach_credentials(&self, token: &UserOAuthToken) -> Option<OAuth2Credentials> {
        let athlete_id = token
            .provider_user_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        (credential_kind(&token.token_type) == CredentialKind::ApiKey).then(|| OAuth2Credentials {
            client_id: athlete_id.to_owned(),
            client_secret: SecretString::default(),
            access_token: Some(token.access_token.clone()),
            refresh_token: None,
            expires_at: None,
            scopes: vec![],
            kind: CredentialKind::ApiKey,
            request_budget: None,
        })
    }

    fn own_calendar_refusal(&self) -> Option<String> {
        None
    }

    // A coach's API key reads each athlete's wellness at that athlete's own
    // path, as it reads their activities.
    fn reads_member_wellness(&self) -> bool {
        true
    }

    // An athlete lets their coaches' apps reach their data on Intervals.icu
    // (Settings, Apps, "Who can access your data using apps"; "Only
    // yourself" by default). The roster a coach's key lists leaves out every
    // athlete who has not, while reads at those athletes' paths still answer.
    fn roster_gates_reads(&self) -> bool {
        true
    }

    // Intervals.icu has no API that makes a coach: the athlete picks the
    // Coach role for the coach on their Athletes page (Follower only reads),
    // and lets their coaches' apps reach their data, without which the
    // coach's key lists them nowhere, Coach or not. A follower reads once the
    // athlete lets their followers' apps in.
    fn coach_access_step(&self, access: CoachAccess) -> Option<String> {
        Some(match access {
            CoachAccess::Write => format!(
                "On Intervals.icu the athlete does both: on intervals.icu/athletes they click \
                 you and pick Coach (not Follower), and under Settings → Apps they set \
                 {INTERVALS_APP_ACCESS} to “Your coaches”."
            ),
            CoachAccess::Read => format!(
                "On Intervals.icu the athlete has you as their Coach or Follower on \
                 intervals.icu/athletes, and under Settings → Apps they set \
                 {INTERVALS_APP_ACCESS} to “Your coaches” (“Your followers” when you follow \
                 them)."
            ),
        })
    }

    fn app_access_step(&self) -> Option<String> {
        Some(format!(
            "Intervals.icu lists an athlete on their coach's roster only while their \
             {INTERVALS_APP_ACCESS}, under Settings → Apps, is set to “Your coaches”; “Only \
             yourself” is the default."
        ))
    }
}

/// The Intervals.icu setting that lets apps reach an athlete's data, as its
/// settings page names it.
const INTERVALS_APP_ACCESS: &str = "“Who can access your data using apps”";

/// Any other coaching platform: a provider whose descriptor declares
/// [`ProviderCapabilities::COACH_ROSTER`], read through its API with the
/// credential stored by the human coach, an OAuth grant or an API key as its
/// token type says.
///
/// Its accounts carry no role to learn, and a coach account trains too, so
/// its own calendar reads as any athlete's.
#[derive(Debug, Clone, Copy)]
struct ApiCoachPlatform {
    backend: &'static str,
    brand: &'static str,
}

#[async_trait]
impl CoachPlatform for ApiCoachPlatform {
    fn backend(&self) -> &'static str {
        self.backend
    }

    fn brand(&self) -> &'static str {
        self.brand
    }

    // Every live read checks the same email binding, so a cached roster is
    // as good as one read again.
    fn serves_cached_roster(&self, _recorded_role: Option<ProviderAccountRole>) -> bool {
        true
    }

    /// The roster the coach's credential lists, once the account it belongs
    /// to shares an email that is the coach's verified Dravr email.
    async fn read_roster(&self, read: RosterRead<'_>) -> AppResult<Vec<RosterAthlete>> {
        api_roster(self, read, stored_credentials(read.token)).await
    }

    /// The coach's stored credential as it was stored. It carries no refresh
    /// token: an expired grant reads as the coach's to reconnect
    /// ([`crate::delegated_connections::CoachSession::NeedsReconnect`]), never
    /// as the reader's.
    fn coach_credentials(&self, token: &UserOAuthToken) -> Option<OAuth2Credentials> {
        Some(stored_credentials(token))
    }

    fn own_calendar_refusal(&self) -> Option<String> {
        None
    }
}

/// `credentials`, built from the coach's stored `token`, counted against
/// the key's own windows for a personal API key, and against the coach's
/// session-read windows for a signed-in session.
///
/// The windows are the ones its provider keeps for each key, under the
/// provider's id for the account the key belongs to: a coach's key reads
/// every athlete who shares with the coach, and every one of those reads
/// spends the one key's budget. A coach's session is read as the coach, so
/// every member read through it spends the coach's own session reads
/// (carnet#1661). Any other credential is returned as it is.
#[must_use]
pub fn with_request_budget(
    registry: &ProviderRegistry,
    token: &UserOAuthToken,
    mut credentials: OAuth2Credentials,
) -> OAuth2Credentials {
    if credentials.kind == CredentialKind::ApiKey {
        if let Some(account) = token.provider_user_id.as_deref() {
            credentials.request_budget = registry.api_key_budget(account);
        }
    } else if let Some(budget) = registry.session_read_budget(&token.provider, token.user_id) {
        credentials.request_budget = Some(budget);
    }
    credentials
}

/// `token`, the coach's stored credential, as a provider is handed it.
fn stored_credentials(token: &UserOAuthToken) -> OAuth2Credentials {
    OAuth2Credentials {
        client_id: String::new(),
        client_secret: SecretString::default(),
        access_token: Some(token.access_token.clone()),
        refresh_token: None,
        expires_at: token.expires_at,
        scopes: vec![],
        kind: credential_kind(&token.token_type),
        request_budget: None,
    }
}

/// The roster `platform`'s API lists for the coach's `credentials`, once the
/// account they belong to shares an email that is the coach's verified Dravr
/// email.
///
/// # Errors
///
/// Returns the `ReconnectNeeded` refusal when the platform no longer honours
/// the credentials, a [`Refusal::coach_account`] refusal when the account is
/// not the coach's own, the provider error when the roster cannot be read, or
/// a repository error.
async fn api_roster(
    platform: &dyn CoachPlatform,
    read: RosterRead<'_>,
    credentials: OAuth2Credentials,
) -> AppResult<Vec<RosterAthlete>> {
    let (roster, binding) = live_api_roster(platform, read, credentials).await?;
    bound_athletes(platform, roster, binding)
}

/// The roster `platform`'s API lists live for the coach's `credentials`, and
/// how the account they belong to binds to the coach's Dravr account.
///
/// # Errors
///
/// Returns the `ReconnectNeeded` refusal when the platform no longer honours
/// the credentials, the provider error when the roster cannot be read, or a
/// repository error.
pub(crate) async fn live_api_roster(
    platform: &dyn CoachPlatform,
    read: RosterRead<'_>,
    credentials: OAuth2Credentials,
) -> AppResult<(CoachRoster, EmailBinding)> {
    let provider = read.registry.create_provider(platform.backend())?;
    provider
        .set_credentials(with_request_budget(read.registry, read.token, credentials))
        .await?;
    let roster = match provider.read_coach_roster().await {
        Ok(roster) => roster,
        Err(e) if e.provider_auth_required_provider().is_some() => {
            return Err(Refusal::ReconnectNeeded.error(Some(platform)));
        }
        Err(e) => return Err(e),
    };
    let binding = email_binding(
        read.repos,
        read.coach_user_id,
        roster.account_email.as_deref(),
    )
    .await?;
    Ok((roster, binding))
}

/// `roster`'s athletes, once `binding` says its account is the coach's own.
///
/// # Errors
///
/// Returns a [`Refusal::coach_account`] refusal when the account is not the
/// coach's own.
fn bound_athletes(
    platform: &dyn CoachPlatform,
    roster: CoachRoster,
    binding: EmailBinding,
) -> AppResult<Vec<RosterAthlete>> {
    if let Some(refusal) = Refusal::coach_account(binding) {
        return Err(refusal.error(Some(platform)));
    }
    Ok(roster.athletes)
}

/// The coaching platforms chosen first when a coach holds a credential for
/// more than one, in that order; every other one follows by name.
const PREFERRED_PLATFORMS: [&str; 2] = [SCIOTTE_TRAININGPEAKS, INTERVALS_ICU];

/// Every coaching platform `registry` holds: each provider whose descriptor
/// declares [`ProviderCapabilities::COACH_ROSTER`], in the order a coach's
/// connected one is chosen.
#[must_use]
pub fn coach_platforms(registry: &ProviderRegistry) -> Vec<Box<dyn CoachPlatform>> {
    let mut backends = registry.coach_roster_providers();
    // Stable, so the platforms no preference names keep the registry's
    // order by name.
    backends.sort_by_key(|backend| {
        PREFERRED_PLATFORMS
            .iter()
            .position(|preferred| preferred == backend)
            .unwrap_or(PREFERRED_PLATFORMS.len())
    });
    backends
        .into_iter()
        .map(|backend| platform_of(registry, backend))
        .collect()
}

/// The platform `backend`, a provider declaring a coach roster, is read as.
fn platform_of(registry: &ProviderRegistry, backend: &'static str) -> Box<dyn CoachPlatform> {
    match backend {
        SCIOTTE_TRAININGPEAKS => Box::new(TrainingPeaksPlatform),
        INTERVALS_ICU => Box::new(IntervalsIcuPlatform),
        _ => Box::new(ApiCoachPlatform {
            backend,
            brand: registry.get_display_name(backend).unwrap_or(backend),
        }),
    }
}

/// The coaching platform `provider` names in `registry`, by backend or by
/// the name the user knows it under; `None` for a provider whose descriptor
/// declares no coach roster.
#[must_use]
pub fn coach_platform(
    registry: &ProviderRegistry,
    provider: &str,
) -> Option<Box<dyn CoachPlatform>> {
    coach_platforms(registry)
        .into_iter()
        .find(|platform| platform.backend() == provider || platform.user_facing() == provider)
}

/// The coaching platform a coach's roster read is about: the one `requested`
/// names, else the first in [`coach_platforms`] order the coach holds a
/// credential of their own for.
///
/// # Errors
///
/// Returns the `unsupported_provider` refusal when `requested` names no
/// coaching platform, the `coach_platform_not_connected` refusal when nothing
/// was requested and nothing is connected, or a repository error.
pub async fn roster_platform(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    requested: Option<&str>,
) -> AppResult<Box<dyn CoachPlatform>> {
    match requested {
        Some(name) => named_coach_platform(registry, name),
        None => connected_coach_platforms(repos, registry, coach_user_id, coach_tenant)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Refusal::NotConnected.error(None)),
    }
}

/// Every coaching platform a coach's roster read covers: the one `requested`
/// names, else each one the coach holds a credential of their own for, in
/// [`coach_platforms`] order.
///
/// # Errors
///
/// Returns the `unsupported_provider` refusal when `requested` names no
/// coaching platform, the `coach_platform_not_connected` refusal when nothing
/// was requested and nothing is connected, or a repository error.
pub async fn roster_platforms(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
    requested: Option<&str>,
) -> AppResult<Vec<Box<dyn CoachPlatform>>> {
    if let Some(name) = requested {
        return Ok(vec![named_coach_platform(registry, name)?]);
    }
    let connected = connected_coach_platforms(repos, registry, coach_user_id, coach_tenant).await?;
    if connected.is_empty() {
        return Err(Refusal::NotConnected.error(None));
    }
    Ok(connected)
}

/// Whether the coach's `platform` roster may be read for the call running.
///
/// The roster is the coach's platform data, with no provenance of its own per
/// athlete, so it is refused whole over an external transport when the
/// platform's terms keep its data first-party (carnet#724). Anywhere else the
/// read goes ahead, and a first-party-only platform stamps the turn, so what
/// the turn derives from the roster carries the same terms (carnet#769). Run
/// before the roster is read, from the cache as well as live, and before
/// anything derived from it is answered.
///
/// # Errors
///
/// Returns an unavailable-over-transport error when the roster is not served
/// over this transport.
pub fn check_roster_transport(
    registry: &ProviderRegistry,
    platform: &dyn CoachPlatform,
) -> AppResult<()> {
    for name in [platform.user_facing(), platform.backend()] {
        ai_scope::first_party_only_read(registry, name, None)?;
    }
    Ok(())
}

/// The coaching platform `name` names, or the `unsupported_provider` refusal.
fn named_coach_platform(
    registry: &ProviderRegistry,
    name: &str,
) -> AppResult<Box<dyn CoachPlatform>> {
    coach_platform(registry, name).ok_or_else(|| Refusal::UnsupportedProvider.error(None))
}

/// Every coaching platform `coach_user_id` holds a credential of their own
/// for in `coach_tenant`, in [`coach_platforms`] order; empty when they hold
/// none.
///
/// # Errors
///
/// Returns the repository error when the credentials cannot be read.
pub(crate) async fn connected_coach_platforms(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    coach_user_id: Uuid,
    coach_tenant: TenantId,
) -> AppResult<Vec<Box<dyn CoachPlatform>>> {
    let mut connected = Vec::new();
    for platform in coach_platforms(registry) {
        if repos
            .oauth_tokens
            .get_token(coach_user_id, coach_tenant, platform.backend())
            .await?
            .is_some()
        {
            connected.push(platform);
        }
    }
    Ok(connected)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dravr_tronc::dates::Timestamp;
    use pierre_core::errors::ErrorCode;
    use pierre_core::models::API_KEY_TOKEN_TYPE;
    use pierre_providers::request_budget::{
        api_key_counter_key, budget_period, ProviderRateLimiter, FIFTEEN_MINUTES, PLATFORM_SCOPE,
    };
    use pierre_providers::spi::{
        OAuthEndpoints, OAuthParams, OAuthRefresh, ProviderCapabilities, ProviderDescriptor,
    };
    use pierre_test_support::db::create_test_db;

    use super::*;

    /// A descriptor declaring `capabilities` under `name`.
    struct Declared {
        name: &'static str,
        display_name: &'static str,
        capabilities: ProviderCapabilities,
    }

    impl ProviderDescriptor for Declared {
        fn name(&self) -> &'static str {
            self.name
        }

        fn display_name(&self) -> &'static str {
            self.display_name
        }

        fn capabilities(&self) -> ProviderCapabilities {
            self.capabilities
        }

        fn oauth_endpoints(&self) -> Option<OAuthEndpoints> {
            None
        }

        fn oauth_params(&self) -> Option<OAuthParams> {
            None
        }

        fn oauth_refresh(&self) -> Option<OAuthRefresh> {
            None
        }

        fn api_base_url(&self) -> &'static str {
            "http://127.0.0.1:9"
        }

        fn default_scopes(&self) -> &'static [&'static str] {
            &[]
        }
    }

    /// A registry holding exactly the providers named, each declaring its
    /// capabilities: whatever the build's provider features, it decides.
    fn registry(
        declared: &[(&'static str, &'static str, ProviderCapabilities)],
    ) -> ProviderRegistry {
        let mut registry = ProviderRegistry::new();
        for (name, display_name, capabilities) in declared {
            registry.register_descriptor(
                name,
                Box::new(Declared {
                    name,
                    display_name,
                    capabilities: *capabilities,
                }),
            );
        }
        registry
    }

    fn coach_roster() -> ProviderCapabilities {
        ProviderCapabilities::ACTIVITIES.union(ProviderCapabilities::COACH_ROSTER)
    }

    fn token(token_type: &str, provider_user_id: Option<&str>) -> UserOAuthToken {
        let mut token = UserOAuthToken::new(
            Uuid::new_v4(),
            TenantId::generate().to_string(),
            INTERVALS_ICU.to_owned(),
            "the-key".to_owned(),
            None,
            None,
            None,
        );
        token.token_type = token_type.to_owned();
        token.provider_user_id = provider_user_id.map(str::to_owned);
        token
    }

    #[test]
    fn a_platform_is_found_by_backend_and_by_the_name_users_know() {
        let registry = registry(&[
            (SCIOTTE_TRAININGPEAKS, "TrainingPeaks", coach_roster()),
            (INTERVALS_ICU, "Intervals.icu", coach_roster()),
            ("strava", "Strava", ProviderCapabilities::activity_only()),
        ]);
        for (name, backend) in [
            ("trainingpeaks", SCIOTTE_TRAININGPEAKS),
            (SCIOTTE_TRAININGPEAKS, SCIOTTE_TRAININGPEAKS),
            (INTERVALS_ICU, INTERVALS_ICU),
        ] {
            assert_eq!(
                coach_platform(&registry, name).map(|platform| platform.backend()),
                Some(backend)
            );
        }
        for other in ["strava", "sciotte", "garmin", "sciotte_garmin"] {
            assert!(coach_platform(&registry, other).is_none(), "{other}");
        }
    }

    #[test]
    fn a_platform_is_one_because_it_declares_a_coach_roster_not_by_its_name() {
        let registry = registry(&[
            ("coachhub", "CoachHub", coach_roster()),
            (
                INTERVALS_ICU,
                "Intervals.icu",
                ProviderCapabilities::ACTIVITIES,
            ),
        ]);
        let platform = coach_platform(&registry, "coachhub").expect("it declares a coach roster");
        assert_eq!(platform.backend(), "coachhub");
        assert_eq!(platform.brand(), "CoachHub");
        assert!(platform.own_calendar_refusal().is_none());
        assert!(
            coach_platform(&registry, INTERVALS_ICU).is_none(),
            "a provider that stops declaring the roster is no coaching platform"
        );
    }

    #[test]
    fn the_preferred_platforms_come_first_and_the_rest_by_name() {
        let registry = registry(&[
            ("zeta_coach", "Zeta", coach_roster()),
            (INTERVALS_ICU, "Intervals.icu", coach_roster()),
            ("alpha_coach", "Alpha", coach_roster()),
            (SCIOTTE_TRAININGPEAKS, "TrainingPeaks", coach_roster()),
        ]);
        let order: Vec<&str> = coach_platforms(&registry)
            .iter()
            .map(|platform| platform.backend())
            .collect();
        assert_eq!(
            order,
            [
                SCIOTTE_TRAININGPEAKS,
                INTERVALS_ICU,
                "alpha_coach",
                "zeta_coach"
            ]
        );
    }

    #[test]
    fn an_api_platform_hands_the_coachs_credential_as_it_was_stored() {
        let platform = ApiCoachPlatform {
            backend: "coachhub",
            brand: "CoachHub",
        };
        let key = platform
            .coach_credentials(&token(API_KEY_TOKEN_TYPE, None))
            .expect("a stored key reads athletes");
        assert_eq!(key.kind, CredentialKind::ApiKey);
        assert_eq!(
            key.access_token.as_ref().map(ExposeSecret::expose_secret),
            Some("the-key")
        );
        assert!(key.refresh_token.is_none());

        let grant = platform
            .coach_credentials(&token("Bearer", Some("c1")))
            .expect("a stored OAuth grant reads athletes");
        assert_eq!(grant.kind, CredentialKind::OAuthBearer);
        assert_eq!(
            grant.access_token.as_ref().map(ExposeSecret::expose_secret),
            Some("the-key")
        );
    }

    #[test]
    fn an_intervals_coach_reads_athletes_through_their_api_key_only() {
        let key = IntervalsIcuPlatform
            .coach_credentials(&token(API_KEY_TOKEN_TYPE, Some("i100")))
            .expect("an API key with its athlete id reads athletes");
        assert_eq!(key.kind, CredentialKind::ApiKey);
        assert_eq!(key.client_id, "i100");
        assert_eq!(
            key.access_token.as_ref().map(ExposeSecret::expose_secret),
            Some("the-key")
        );

        assert!(IntervalsIcuPlatform
            .coach_credentials(&token("Bearer", Some("i100")))
            .is_none());
        assert!(IntervalsIcuPlatform
            .coach_credentials(&token(API_KEY_TOKEN_TYPE, None))
            .is_none());
    }

    /// A coach's key is counted in the windows of that key, under the
    /// coach's own athlete id: with its 15-minute window spent, a read
    /// through it is refused before it is sent. A stored grant is handed
    /// over as it was.
    #[tokio::test]
    async fn a_coachs_api_key_is_counted_in_the_windows_of_that_key() {
        let db = create_test_db().await.expect("test db");
        let counters = Arc::clone(&db.repositories().usage_counters);
        let registry =
            ProviderRegistry::new().with_request_limiter(Arc::new(ProviderRateLimiter::new(
                Arc::clone(&counters),
                Arc::clone(&db.repositories().provider_connections),
            )));
        counters
            .increment_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                &api_key_counter_key(INTERVALS_ICU, "i100"),
                &budget_period(Timestamp::now(), FIFTEEN_MINUTES),
                2_500,
            )
            .await
            .expect("count the spent window");

        let stored_key = token(API_KEY_TOKEN_TYPE, Some("i100"));
        let key = with_request_budget(
            &registry,
            &stored_key,
            IntervalsIcuPlatform
                .coach_credentials(&stored_key)
                .expect("an API key with its athlete id reads athletes"),
        );
        let refused = key
            .request_budget
            .expect("a coach's key carries its budget")
            .admit(INTERVALS_ICU)
            .await
            .expect_err("the key's window is spent");
        assert_eq!(refused.code, ErrorCode::ExternalRateLimited);

        let stored_grant = token("Bearer", Some("i100"));
        let grant =
            with_request_budget(&registry, &stored_grant, stored_credentials(&stored_grant));
        assert!(grant.request_budget.is_none());
    }

    #[test]
    fn only_a_trainingpeaks_coach_account_keeps_no_calendar_of_its_own() {
        assert!(TrainingPeaksPlatform.own_calendar_refusal().is_some());
        assert!(IntervalsIcuPlatform.own_calendar_refusal().is_none());
    }

    /// Intervals.icu lists an athlete on a coach's roster only once they let
    /// their coaches' apps in, so every step it names carries that setting:
    /// a write needs the Coach role besides, a read lets a follower in too.
    #[test]
    fn intervals_steps_name_the_app_access_setting_its_roster_waits_on() {
        let write = IntervalsIcuPlatform
            .coach_access_step(CoachAccess::Write)
            .expect("bug: Intervals.icu names no step for a coach's write");
        for words in [
            "intervals.icu/athletes",
            "Coach (not Follower)",
            "Who can access your data using apps",
            "Your coaches",
        ] {
            assert!(
                write.contains(words),
                "bug: the write step leaves out {words:?}: {write}"
            );
        }

        let read = IntervalsIcuPlatform
            .coach_access_step(CoachAccess::Read)
            .expect("bug: Intervals.icu names no step for a coach's read");
        for words in ["Who can access your data using apps", "Your followers"] {
            assert!(
                read.contains(words),
                "bug: the read step leaves out {words:?}: {read}"
            );
        }
        assert!(
            !read.contains("(not Follower)"),
            "bug: the read step asks for the Coach role a read does not need: {read}"
        );

        let opt_in = IntervalsIcuPlatform
            .app_access_step()
            .expect("bug: Intervals.icu names no app-access opt-in");
        for words in ["Who can access your data using apps", "Your coaches"] {
            assert!(
                opt_in.contains(words),
                "bug: the app-access step leaves out {words:?}: {opt_in}"
            );
        }
    }

    #[test]
    fn trainingpeaks_names_no_step_for_its_athletes_to_take() {
        for access in [CoachAccess::Read, CoachAccess::Write] {
            assert!(
                TrainingPeaksPlatform.coach_access_step(access).is_none(),
                "bug: TrainingPeaks names a step for a coach's {access:?}"
            );
        }
        assert!(
            TrainingPeaksPlatform.app_access_step().is_none(),
            "bug: TrainingPeaks names an app-access opt-in it does not ask"
        );
    }
}
