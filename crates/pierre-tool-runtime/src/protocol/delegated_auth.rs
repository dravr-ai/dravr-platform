// ABOUTME: Whose credential a coaching-platform read goes through, decided before the provider is built
// ABOUTME: A coach account's own read is refused where it keeps no calendar, a linked member reads through the coach's credential
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Coaching-platform read subject
//!
//! A coaching platform ([`CoachPlatform`]: a provider whose descriptor
//! declares a coach roster, such as `TrainingPeaks` or Intervals.icu) lets a
//! coach's own account read the athletes who share with it. This step
//! decides, for a read of such a platform, whose credential serves it.
//!
//! A `TrainingPeaks` coach account keeps no calendar of its own, so a read of
//! the account's own workouts has nothing to return. Once the connection is
//! known to be a coach account, [`AuthService::delegated_subject`] refuses
//! that read before any session read, with the platform's own words
//! ([`CoachPlatform::own_calendar_refusal`]). Until then the service answers
//! the read with its `athlete_required` refusal, and
//! [`AuthService::react_to_delegated_refusal`] records the role, so the next
//! read refuses at the first step. An Intervals.icu coach account trains too,
//! and its own calendar reads as any athlete's.
//!
//! A group member whose coach linked them, and who confirmed the link, reads
//! their workouts on the platform through the coach's own stored credential,
//! naming the member's athlete id on every read. The member's own connection
//! wins over a link. The link is found through its group, so a member who
//! left, an archived group or a replaced coach reads nothing even if the
//! eager end of the link was missed. It reads only while the roster athlete
//! it names is the member by email ([`member_read`], the decision every read
//! through a link shares): a link that stored no
//! athlete email, as one confirmed before links stored it, or one whose email
//! is not the member's verified email, is refused with the reason until the
//! coach proposes it again and the member confirms. The link is left
//! standing, so the coach and the member see why on the link itself.
//!
//! On a platform whose roster gates reads
//! ([`CoachPlatform::roster_gates_reads`]: Intervals.icu, where the athlete
//! lets their coaches' apps reach their data), a link also reads only while
//! the coach's roster lists its athlete. A roster that no longer does, read
//! once more live, ends the link as every live roster read does, and the
//! refusal names the setting the athlete turns on.
//!
//! None of these refusals is the member's authentication failure: signing in
//! again leaves a coach account a coach account, and a link's reader cannot
//! renew the coach's credential. So none carries the reconnect tag that would
//! send the reader to a login. A coach credential the platform reports dead
//! flags the coach's connection and tells the coach instead.

use std::collections::HashMap;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use futures_util::future::BoxFuture;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConnectionType, DelegatedConnection, DelegationEndReason, ProviderAccountRole,
    ProviderConnection, RosterAthlete, TenantId,
};
use pierre_core::untrusted::display_line;
use pierre_groups::delegation::{DelegationStore, UnbackedLink};
use pierre_providers::delegation::{is_athlete_off_roster, is_coach_credential_expired};
use pierre_providers::sciotte_error::is_coach_account_refusal;
use pierre_providers::CoreFitnessProvider;
use pierre_services::coach_platform::{check_roster_transport, coach_platform, CoachPlatform};
use pierre_services::delegated_connections::{
    coach_roster_entry, end_off_roster, person_name, unbound_link_reason,
};
use pierre_services::delegated_read::{member_read, CoachRead, CoachReadRefusal, MemberRead};
use pierre_services::trainingpeaks_accounts::{record_trainingpeaks_role, EmailBinding};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::protocol::auth::AuthService;
use crate::protocol::coach_calendar::{delegation_services, failed_in_storage, CoachSeat};
use crate::protocol::reauth_notice::flag_needs_reauth;
use crate::protocol::types::{UniversalResponse, META_OWN_CALENDAR_REFUSED};

/// What the delegated path answers for a read: the provider to read through,
/// or the refusal to return as is. `None` falls through to the ordinary path.
type DelegatedSubject = Option<Result<Box<dyn CoreFitnessProvider>, Box<UniversalResponse>>>;

/// Longest coach name a refusal carries. A coach's name is their own Dravr
/// display name, typed by them, so it reaches the model as one defanged line.
const COACH_NAME_MAX_CHARS: usize = 60;

/// The coach a refusal names when their name cannot be read.
const UNNAMED_COACH: &str = "the coach";

/// The error class recorded on a coach's connection when a member's read
/// found the coach's credential dead. Token-free, as `mark_needs_reauth` needs.
const DELEGATED_SESSION_EXPIRED: &str = "delegated_session_expired";

/// A refusal in words, with no reconnect tag.
const fn refusal(text: String) -> UniversalResponse {
    UniversalResponse {
        success: false,
        result: None,
        error: Some(text),
        metadata: None,
    }
}

/// What a read of a coach account's own calendar answers on a platform whose
/// coach accounts keep none: `text`, tagged [`META_OWN_CALENDAR_REFUSED`] so
/// the caller can tell the account's standing state from a failed read.
fn own_calendar_refused(text: String) -> UniversalResponse {
    UniversalResponse {
        metadata: Some(HashMap::from([(
            META_OWN_CALENDAR_REFUSED.to_owned(),
            Value::Bool(true),
        )])),
        ..refusal(text)
    }
}

/// What a linked member's read answers once the link it went through ended.
fn link_ended(brand: &str) -> UniversalResponse {
    refusal(format!(
        "The {brand} link through the athlete's coach has ended. The athlete can ask the \
         coach to link again, or connect {brand} themselves."
    ))
}

/// What a linked member's read answers once the coach's roster on `platform`
/// stopped listing the athlete, which ended the link. Where the roster waits
/// on an opt-in the athlete can turn off without leaving the coach
/// ([`CoachPlatform::app_access_step`]), the answer names it before the way
/// back; elsewhere it is [`link_ended`]'s.
fn off_roster_link_ended(platform: &dyn CoachPlatform) -> UniversalResponse {
    let brand = platform.brand();
    let Some(step) = platform.app_access_step() else {
        return link_ended(brand);
    };
    refusal(format!(
        "The {brand} link through the athlete's coach has ended: the coach's {brand} roster \
         no longer lists the athlete. {step} Once that setting lets the coach in, the athlete \
         can ask the coach to link again, or connect {brand} themselves."
    ))
}

/// What a linked member's read answers when the link cannot be read just now.
fn link_unreadable(brand: &str) -> UniversalResponse {
    refusal(format!(
        "The athlete's {brand} link through their coach could not be read just now because \
         of a temporary failure on our side; a later request retries it."
    ))
}

/// What `link`'s read answers when checking the coach's roster failed with
/// `error`: refused as unreadable just now on a failure of Dravr's own
/// storage ([`failed_in_storage`]); `None`, the read going ahead to meet the
/// failure again, on one of the platform's.
fn unchecked_roster_answer(
    platform: &dyn CoachPlatform,
    link: &DelegatedConnection,
    error: &AppError,
) -> Option<Box<UniversalResponse>> {
    if failed_in_storage(error) {
        warn!(
            link_id = %link.id,
            provider = %link.provider,
            error = %error,
            "Delegated read refused: the coach's roster could not be checked just now"
        );
        return Some(Box::new(link_unreadable(platform.brand())));
    }
    warn!(
        link_id = %link.id,
        provider = %link.provider,
        error = %error,
        "Delegated read goes ahead: the platform could not serve the coach's roster"
    );
    None
}

/// What a linked member's read answers while the roster athlete the link
/// names is not the member by email, worded for `binding`; `None` for a link
/// that binds.
fn unbound_link_refusal(binding: EmailBinding, brand: &str) -> Option<UniversalResponse> {
    let why = match binding {
        EmailBinding::Bound => return None,
        EmailBinding::ProviderEmailMissing => format!(
            "the link lists no {brand} email for the roster athlete it names, so nothing \
             shows that athlete is this one"
        ),
        EmailBinding::Mismatch => format!(
            "the roster athlete the link names has a {brand} email that is not this \
             athlete's verified Dravr email"
        ),
        EmailBinding::DravrEmailUnverified => {
            "this athlete's Dravr email is not verified, so it cannot show the roster athlete \
             the link names is them"
                .to_owned()
        }
    };
    Some(refusal(format!(
        "This athlete's {brand} workouts are not read through their coach's account: {why}. \
         The coach links the athlete again from the group, and the athlete confirms."
    )))
}

/// What a linked member's read answers while the coach's credential needs
/// the coach to reconnect.
fn coach_reconnect_refusal(coach: &str, brand: &str) -> UniversalResponse {
    refusal(format!(
        "This athlete's {brand} workouts are read through {coach}'s {brand} connection, which \
         {coach} needs to reconnect. Nothing is wrong with the athlete's own account."
    ))
}

impl AuthService {
    /// Decide how a read of `provider_name` for `user_id` in `tenant_id` is
    /// served, when the answer is not the user's own stored credential.
    ///
    /// Returns `Some` with the outcome when this step answers the read, and
    /// `None` when the ordinary path — the user's own token — serves it. Only
    /// a coaching platform ([`coach_platform`]) is decided here:
    ///
    /// 1. a read of the user's own connection whose account is a coach's, on
    ///    a platform whose coach accounts keep no calendar, is refused before
    ///    any read;
    /// 2. the user's own stored credential wins over any link;
    /// 3. a confirmed link, found through its group, is read through the
    ///    coach's credential ([`Self::serve_through_coach`]) while its athlete
    ///    is the member by email; a delegated connection whose link no longer
    ///    reads is released and refused;
    /// 4. with neither, the ordinary path answers its missing-token refusal.
    ///
    /// Steps 2 and 3 are the delegated read decision ([`member_read`]), which
    /// every path that reads through a coach's link shares.
    ///
    /// A failed read of the user's connections falls through as well: the
    /// ordinary path reads them again and answers its own failure. So does a
    /// failed decision for a user with no delegated connection; one who has a
    /// delegated connection is refused as unreadable just now.
    ///
    /// Boxed rather than `async fn` so its body is compiled once, not again in
    /// every codegen unit that awaits it (binary size).
    pub(crate) fn delegated_subject<'a>(
        &'a self,
        provider_name: &'a str,
        user_id: Uuid,
        tenant_id: Option<TenantId>,
    ) -> BoxFuture<'a, DelegatedSubject> {
        Box::pin(async move {
            let platform = coach_platform(self.runtime().provider_registry(), provider_name)?;
            let platform = platform.as_ref();
            let tenant = tenant_id?;
            let connections = self.platform_connections(platform, user_id, tenant).await?;
            if let Some(own_calendar_refusal) = platform.own_calendar_refusal() {
                let own_coach_account = connections.iter().any(|connection| {
                    connection.connection_type != ConnectionType::Delegated
                        && connection.account_role == Some(ProviderAccountRole::Coach)
                });
                if own_coach_account {
                    return Some(Err(Box::new(own_calendar_refused(own_calendar_refusal))));
                }
            }
            let delegated_row = connections
                .iter()
                .any(|connection| connection.connection_type == ConnectionType::Delegated);
            let brand = platform.brand();
            match member_read(
                self.runtime().repos(),
                self.runtime().provider_registry(),
                platform,
                user_id,
                Some(tenant),
            )
            .await
            {
                Ok(MemberRead::NotLinked) if delegated_row => {
                    self.release_unreachable_link(platform, user_id, tenant)
                        .await;
                    Some(Err(Box::new(link_ended(brand))))
                }
                Ok(MemberRead::OwnCredential | MemberRead::NotLinked) => None,
                Ok(MemberRead::Refused { link, refusal }) => {
                    Some(Err(self.refused_read(platform, &link, refusal).await))
                }
                Ok(MemberRead::ThroughCoach(read)) => {
                    if let Some(refused) = self.unlisted_link_refusal(platform, &read).await {
                        return Some(Err(refused));
                    }
                    Some(self.serve_through_coach(*read).await)
                }
                Err(e) => {
                    warn!(
                        user_id = %user_id,
                        provider = platform.backend(),
                        error = %e,
                        "Could not decide whether the read goes through the member's coach link"
                    );
                    delegated_row.then(|| Err(Box::new(link_unreadable(brand))))
                }
            }
        })
    }

    /// The user's `platform` connections in `tenant` — their own and a
    /// delegated one — or `None` (logged) when they cannot be read.
    async fn platform_connections(
        &self,
        platform: &dyn CoachPlatform,
        user_id: Uuid,
        tenant: TenantId,
    ) -> Option<Vec<ProviderConnection>> {
        match self
            .runtime()
            .repos()
            .provider_connections
            .get_for_user(user_id, Some(tenant))
            .await
        {
            Ok(connections) => Some(
                connections
                    .into_iter()
                    .filter(|connection| connection.provider == platform.backend())
                    .collect(),
            ),
            Err(e) => {
                warn!(
                    user_id = %user_id,
                    provider = platform.backend(),
                    error = %e,
                    "Could not read the coaching-platform connection; the ordinary path decides"
                );
                None
            }
        }
    }

    /// What `read` answers instead of reading, on a platform whose roster
    /// gates reads ([`CoachPlatform::roster_gates_reads`]), when the coach's
    /// roster no longer lists the link's athlete ([`off_roster_link_ended`]);
    /// `None` when the read goes ahead.
    ///
    /// The roster is read once more, live, before the athlete counts as off
    /// it ([`coach_roster_entry`]), and that live read ends the link and
    /// tells both sides as every live roster read does. It is read under the
    /// link's coach tenant, never the request's. A roster the platform cannot
    /// serve shows nothing either way, so the read goes ahead and meets the
    /// same failure, which it reacts to: a dead coach key flags the coach. A
    /// failure of Dravr's own storage ([`failed_in_storage`]) refuses the read
    /// as unreadable just now, as a failed read decision does.
    async fn unlisted_link_refusal(
        &self,
        platform: &dyn CoachPlatform,
        read: &CoachRead,
    ) -> Option<Box<UniversalResponse>> {
        if !platform.roster_gates_reads() {
            return None;
        }
        let link = &read.link;
        match self.link_roster_entry(platform, read).await {
            Ok(Some(_)) => None,
            Ok(None) => {
                info!(
                    link_id = %link.id,
                    user_id = %link.member_user_id,
                    provider = %link.provider,
                    "Delegated read refused: the coach's roster no longer lists its athlete"
                );
                Some(Box::new(off_roster_link_ended(platform)))
            }
            Err(e) => unchecked_roster_answer(platform, link, &e),
        }
    }

    /// The coach's `platform` roster entry for `read`'s athlete, read under
    /// the link's coach tenant once the roster may be read for the call
    /// running ([`check_roster_transport`]); `None` when the roster, read
    /// once more live, no longer lists the athlete.
    ///
    /// # Errors
    ///
    /// Returns the transport refusal, or the [`coach_roster_entry`] errors.
    async fn link_roster_entry(
        &self,
        platform: &dyn CoachPlatform,
        read: &CoachRead,
    ) -> AppResult<Option<RosterAthlete>> {
        check_roster_transport(self.runtime().provider_registry(), platform)?;
        coach_roster_entry(
            delegation_services(self.runtime().as_ref()),
            platform,
            read.link.coach_user_id,
            read.coach_tenant,
            &read.link.provider_athlete_id,
            |_| true,
        )
        .await
    }

    /// Build the provider that reads `read`'s member through the coach's own
    /// stored credential, naming the member's athlete id on every read.
    async fn serve_through_coach(
        &self,
        read: CoachRead,
    ) -> Result<Box<dyn CoreFitnessProvider>, Box<UniversalResponse>> {
        let CoachRead {
            link, credentials, ..
        } = read;
        let provider = self
            .runtime()
            .provider_registry()
            .create_delegated_provider(&link.provider, &link.provider_athlete_id, credentials)
            .await
            .map_err(|e| {
                warn!(provider = %link.provider, error = %e, "delegated provider could not be created");
                Box::new(refusal(format!(
                    "Failed to create provider: {}",
                    e.tool_message()
                )))
            })?;
        info!(
            link_id = %link.id,
            user_id = %link.member_user_id,
            provider = %link.provider,
            "Read served through the coach's coaching-platform credential"
        );
        Ok(provider)
    }

    /// What a read through `link` answers once the delegated read decision
    /// refused it for `refusal`.
    ///
    /// - The roster athlete the link names is not the member by email: the
    ///   words say why, and the link is left standing; it reads again once
    ///   the coach proposes it anew and the member confirms.
    /// - The coach's credential needs the coach to reconnect, or cannot read
    ///   athletes at all: the words name the coach.
    /// - The coach holds no credential any more, which ended the link's only
    ///   way to read: the link ends ([`DelegationEndReason::CoachDisconnected`]).
    async fn refused_read(
        &self,
        platform: &dyn CoachPlatform,
        link: &DelegatedConnection,
        refusal: CoachReadRefusal,
    ) -> Box<UniversalResponse> {
        let brand = platform.brand();
        Box::new(match refusal {
            CoachReadRefusal::Unbound(binding) => {
                info!(
                    link_id = %link.id,
                    user_id = %link.member_user_id,
                    provider = %link.provider,
                    reason = unbound_link_reason(binding).unwrap_or_default(),
                    "Delegated link refused: its athlete is not the member by email"
                );
                // A link refused as unbound never binds, so its words exist.
                unbound_link_refusal(binding, brand).unwrap_or_else(|| link_unreadable(brand))
            }
            CoachReadRefusal::CoachNeedsReconnect => {
                coach_reconnect_refusal(&self.coach_name(link).await, brand)
            }
            CoachReadRefusal::CoachDisconnected => {
                let purge = Arc::clone(self.runtime().provider_purge());
                if let Err(e) = DelegationStore::new(self.runtime().repos(), purge)
                    .end_one(
                        link.id,
                        link.member_user_id,
                        None,
                        DelegationEndReason::CoachDisconnected,
                    )
                    .await
                {
                    warn!(
                        link_id = %link.id,
                        error = %e,
                        "Could not end a delegated link whose coach holds no credential"
                    );
                }
                link_ended(brand)
            }
        })
    }

    /// Release a member's delegated connection whose link no longer reads.
    ///
    /// Either the link is still confirmed but its group, the member's place
    /// in it or its coach no longer backs it — it ends now, for whichever of
    /// those broke — or it ended earlier and its release did not finish, and
    /// the connection row is removed on its own. A link the relation backs
    /// again by now is left as it is. Best-effort: the read is refused either
    /// way.
    async fn release_unreachable_link(
        &self,
        platform: &dyn CoachPlatform,
        member_user_id: Uuid,
        tenant: TenantId,
    ) {
        let repos = self.runtime().repos();
        let backend = platform.backend();
        let purge = Arc::clone(self.runtime().provider_purge());
        let released = match DelegationStore::new(repos, purge)
            .end_unbacked_for_member(member_user_id, tenant, backend)
            .await
        {
            Ok(UnbackedLink::Ended(link)) => {
                info!(
                    user_id = %member_user_id,
                    link_id = %link.id,
                    provider = backend,
                    reason = link.revoke_reason.map_or("", |reason| reason.as_str()),
                    "Ended a delegated link its group no longer backs"
                );
                Ok(())
            }
            Ok(UnbackedLink::Backed) => Ok(()),
            Ok(UnbackedLink::Gone) => repos
                .provider_connections
                .remove_delegated_connection(member_user_id, tenant, backend)
                .await
                .map(|_| {
                    info!(
                        user_id = %member_user_id,
                        provider = backend,
                        "Released a delegated connection whose link had ended"
                    );
                }),
            Err(e) => Err(e),
        };
        if let Err(e) = released {
            warn!(
                user_id = %member_user_id,
                provider = backend,
                error = %e,
                "Could not release a delegated connection whose link no longer reads"
            );
        }
    }

    /// The coach's name as a refusal carries it.
    async fn coach_name(&self, link: &DelegatedConnection) -> String {
        match self
            .runtime()
            .repos()
            .users
            .get_global(link.coach_user_id)
            .await
        {
            Ok(Some(coach)) => display_line(&person_name(&coach), COACH_NAME_MAX_CHARS),
            Ok(None) | Err(_) => UNNAMED_COACH.to_owned(),
        }
    }

    /// React to a failed coaching-platform read by `user_id` in `tenant_id`,
    /// whose credential was read from `attempt_started_at` on.
    ///
    /// - The coach's credential behind a linked member's read is dead: the
    ///   coach's own connection is flagged and, the first time, the coach is
    ///   told to reconnect. The member's connection stays as it is — the
    ///   member cannot renew the coach's credential.
    /// - The platform refused the athlete a linked read named: it no longer
    ///   lets the coach read the athlete, so the link ends and both sides are
    ///   told.
    /// - The service refused a `TrainingPeaks` read that named no athlete
    ///   because the session is a coach account's (`athlete_required`): the
    ///   connection is recorded as a coach account — which removes the
    ///   workouts misfiled under it (see [`record_trainingpeaks_role`]) — so
    ///   the next read is refused before any session read. The refusal carries no
    ///   email, so it grants no `manages_roster`: that waits for a profile
    ///   read binding the account to the user.
    ///
    /// Best-effort: the read has already failed with the platform's own
    /// words, and a write that fails here is logged.
    ///
    /// Boxed rather than `async fn` so its body is compiled once, not again in
    /// every codegen unit that awaits it (binary size).
    pub(crate) fn react_to_delegated_refusal<'a>(
        &'a self,
        user_id: Uuid,
        tenant_id: &'a str,
        provider: &'a dyn CoreFitnessProvider,
        error: &'a AppError,
        attempt_started_at: Timestamp,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(platform) =
                coach_platform(self.runtime().provider_registry(), provider.name())
            else {
                return;
            };
            let platform = platform.as_ref();
            let Ok(tenant) = TenantId::parse_str(tenant_id) else {
                return;
            };
            if is_coach_credential_expired(error) {
                self.flag_coach_session(platform, user_id, tenant, attempt_started_at)
                    .await;
            } else if is_athlete_off_roster(error) {
                self.end_off_roster_link(platform, user_id, tenant).await;
            } else if is_coach_account_refusal(error) {
                self.record_coach_account(user_id, tenant).await;
            }
        })
    }

    /// Flag the coach's connection behind `member_user_id`'s link after the
    /// platform found the coach's credential dead, and tell the coach once.
    async fn flag_coach_session(
        &self,
        platform: &dyn CoachPlatform,
        member_user_id: Uuid,
        tenant: TenantId,
        attempt_started_at: Timestamp,
    ) {
        let link = match self
            .runtime()
            .repos()
            .delegated_connections
            .find_active_for_member(member_user_id, tenant, platform.backend())
            .await
        {
            Ok(Some(link)) => link,
            Ok(None) => return,
            Err(e) => {
                warn!(
                    user_id = %member_user_id,
                    error = %e,
                    "Could not read the link behind a dead coach credential"
                );
                return;
            }
        };
        self.flag_coach(
            platform,
            CoachSeat {
                coach_user_id: link.coach_user_id,
                coach_tenant: link.coach_tenant_id,
                link_id: Some(link.id),
            },
            attempt_started_at,
        )
        .await;
    }

    /// Flag the connection of the coach `seat` names after the platform
    /// found the coach's credential dead, and tell the coach once.
    async fn flag_coach(
        &self,
        platform: &dyn CoachPlatform,
        seat: CoachSeat,
        attempt_started_at: Timestamp,
    ) {
        // The coach is the one who must reconnect, so the flag and its notice
        // are the coach's, under the coach's tenant.
        match flag_needs_reauth(
            self.runtime(),
            seat.coach_user_id,
            seat.coach_tenant,
            platform.backend(),
            DELEGATED_SESSION_EXPIRED,
            attempt_started_at,
        )
        .await
        {
            Ok((mark, notice)) => info!(
                link_id = ?seat.link_id,
                coach_user_id = %seat.coach_user_id,
                provider = platform.backend(),
                ?mark,
                notified = notice.claimed,
                "Coach's coaching-platform credential found dead on a coach's read or write"
            ),
            Err(e) => warn!(
                link_id = ?seat.link_id,
                error = %e,
                "Could not flag the coach's dead coaching-platform credential"
            ),
        }
    }

    /// React to a failed write or read a coach made of `athlete`'s calendar
    /// in `athlete_tenant`, through `seat`, whose credential was read from
    /// `attempt_started_at` on.
    ///
    /// Through a link, it reacts as every read through a link does
    /// ([`Self::react_to_delegated_refusal`]). For an athlete who connects
    /// the platform themselves there is no link to end: only a dead coach
    /// credential is reacted to, by flagging the coach's own connection.
    pub(crate) async fn react_to_coach_refusal(
        &self,
        athlete: Uuid,
        athlete_tenant: TenantId,
        seat: CoachSeat,
        provider: &dyn CoreFitnessProvider,
        error: &AppError,
        attempt_started_at: Timestamp,
    ) {
        if seat.link_id.is_some() {
            self.react_to_delegated_refusal(
                athlete,
                &athlete_tenant.to_string(),
                provider,
                error,
                attempt_started_at,
            )
            .await;
            return;
        }
        let Some(platform) = coach_platform(self.runtime().provider_registry(), provider.name())
        else {
            return;
        };
        if is_coach_credential_expired(error) {
            self.flag_coach(platform.as_ref(), seat, attempt_started_at)
                .await;
        }
    }

    /// End `member_user_id`'s link because the platform no longer lets the
    /// coach read the athlete, telling both sides.
    async fn end_off_roster_link(
        &self,
        platform: &dyn CoachPlatform,
        member_user_id: Uuid,
        tenant: TenantId,
    ) {
        #[cfg(feature = "client-notifications")]
        let notifications = self.runtime().notification_service();
        #[cfg(not(feature = "client-notifications"))]
        let notifications = None;
        match end_off_roster(
            self.runtime().repos(),
            self.runtime().provider_purge(),
            notifications,
            member_user_id,
            tenant,
            platform.backend(),
        )
        .await
        {
            Ok(ended) => info!(
                user_id = %member_user_id,
                provider = platform.backend(),
                ended = ended.len(),
                "The platform no longer lets the coach read the linked athlete; link ended"
            ),
            Err(e) => warn!(
                user_id = %member_user_id,
                provider = platform.backend(),
                error = %e,
                "Could not end a delegated link whose athlete left the coach's roster"
            ),
        }
    }

    /// Record `user_id`'s own `TrainingPeaks` connection as a coach account.
    async fn record_coach_account(&self, user_id: Uuid, tenant: TenantId) {
        match record_trainingpeaks_role(
            self.runtime().repos(),
            self.runtime().provider_purge().as_ref(),
            user_id,
            tenant,
            ProviderAccountRole::Coach,
        )
        .await
        {
            Ok(()) => info!(
                user_id = %user_id,
                "TrainingPeaks read refused as a coach account's; role recorded"
            ),
            Err(e) => warn!(
                user_id = %user_id,
                error = %e,
                "Could not record the TrainingPeaks coach account the service reported"
            ),
        }
    }
}
