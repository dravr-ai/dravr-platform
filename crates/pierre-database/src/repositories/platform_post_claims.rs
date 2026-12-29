// ABOUTME: Repository trait for the once-claim on a post the coach makes to an athlete on its own initiative
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Which server-initiated coach posts an athlete has had.
//!
//! The coach speaks first once an athlete's data lands (carnet#831), and that
//! post is owed once per purpose: a second provider, a reconnect and the same
//! backfill finishing on two replicas all fire the same trigger. The trigger
//! *claims* `(tenant, athlete, purpose)` before it spends a model call; the
//! primary key decides which of any racing triggers posts. A trigger that
//! ended up posting nothing releases its claim, so the next landing tries
//! again, and one that posted marks it posted
//! ([`PlatformPostClaimRepository::mark_platform_post_posted`]). A claim
//! neither released nor marked was abandoned — the instance holding it
//! stopped mid-post — and is retaken once its lease has passed
//! ([`PlatformPostClaimRepository::claim_platform_post_once`], carnet#911).
//!
//! A check-in is owed once per period rather than once ever, so its claim is
//! the same row taken again once the period it was last taken in has passed
//! ([`PlatformPostClaimRepository::claim_platform_post_since`]): replicas
//! racing on one scheduler tick still post once, and the athlete keeps one
//! row however long they are checked in on.
//!
//! A purpose owed once per athlete claims its one row under
//! [`pierre_core::models::PostPurpose::NO_SUBJECT`]; a purpose owed per item
//! names the item as its `subject` — a landing reaction per ride claims
//! `<provider>:<activity_id>` (carnet#1486) — so each item has its own row.
//!
//! Every statement is keyed by `tenant_id` and `user_id` together.

use std::fmt;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use uuid::Uuid;

/// The once-claims on the coach's own posts.
#[async_trait]
pub trait PlatformPostClaimRepository: Send + Sync {
    /// Claim the post for `purpose` about `subject` to `user_id` in
    /// `tenant_id`, owed once ever, at `claimed_at`.
    ///
    /// Returns the claim's token when this call took it: none was held, or
    /// the one held never posted and was taken before `lease_expired_before`,
    /// so the trigger holding it is presumed gone. `None` when the post was
    /// made, or a trigger took the claim within its lease and is making it.
    async fn claim_platform_post_once(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
        subject: &str,
        lease_expired_before: Timestamp,
        claimed_at: Timestamp,
    ) -> AppResult<Option<String>>;

    /// Record that the post for `purpose` about `subject` to `user_id` in
    /// `tenant_id` landed,
    /// at `posted_at`, so its claim is never retaken. Applies only while the
    /// claim `lease_token` names still holds the row; returns whether it did.
    async fn mark_platform_post_posted(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
        subject: &str,
        lease_token: &str,
        posted_at: Timestamp,
    ) -> AppResult<bool>;

    /// Claim the post for `purpose` about `subject` to `user_id` in
    /// `tenant_id`, at `claimed_at`, unless it was already claimed at or after `since` — the
    /// start of the period the post is owed for.
    ///
    /// Returns the claim's token when this call took it: no claim was held,
    /// or the one held dates from an earlier period. `None` when a trigger
    /// already claimed it this period.
    async fn claim_platform_post_since(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
        subject: &str,
        since: Timestamp,
        claimed_at: Timestamp,
    ) -> AppResult<Option<String>>;

    /// Release the claim for `purpose` about `subject` to `user_id` in
    /// `tenant_id` after the
    /// trigger posted nothing, so the next trigger may post. Applies only
    /// while the claim `lease_token` names still holds the row: a trigger whose
    /// claim was retaken does not free the newer one's. Returns whether a claim
    /// was released.
    async fn release_platform_post(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
        subject: &str,
        lease_token: &str,
    ) -> AppResult<bool>;

    /// When the post for `purpose` to `user_id` in `tenant_id` last landed,
    /// about any subject: `None` when none was ever marked posted. A periodic
    /// post's claim is one row, so this is its latest post (carnet#1099 reads
    /// the day's check-in); a per-item purpose answers its latest item's.
    async fn platform_post_posted_at(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
    ) -> AppResult<Option<Timestamp>>;

    /// Every claim for `purpose` to `user_id` in `tenant_id` that never
    /// posted, oldest first: what a purpose that records a post still owed
    /// somewhere reads back (a routine post held off a closed chat,
    /// carnet#1949). A row holding no lease token cannot be released and is
    /// not listed.
    async fn unposted_platform_posts(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
    ) -> AppResult<Vec<UnpostedClaim>>;

    /// How many posts landed for the athlete at or after `since`, of every
    /// subject and of every purpose but
    /// [`pierre_core::models::PostPurpose::RoutineAboutAthlete`],
    /// [`pierre_core::models::PostPurpose::Announcement`],
    /// [`pierre_core::models::PostPurpose::SilenceReminder`],
    /// [`pierre_core::models::PostPurpose::AnswerPrivately`],
    /// [`pierre_core::models::PostPurpose::LegalAsk`] and
    /// [`pierre_core::models::PostPurpose::LeadOffer`] — the count the
    /// routine engine's daily cap reads (ADR-036). An admin's announcement,
    /// the reminder of a silent spell, the private answer to a question the
    /// athlete asked, the ask to accept the Terms and the offer to switch who
    /// leads are no routine's post,
    /// so none takes a routine's slot for the day.
    /// A claim taken again on a later day counts once, for the day it last
    /// landed.
    async fn platform_posts_landed_since(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        since: Timestamp,
    ) -> AppResult<u32>;

    /// The purpose of every claim taken for the athlete at or after `since`
    /// and before `until`, posted or not.
    ///
    /// What the landing reaction reads to see whether a post that could have
    /// read the workout is running or has just run (carnet#1998).
    async fn platform_post_purposes_claimed_between(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        since: Timestamp,
        until: Timestamp,
    ) -> AppResult<Vec<String>>;
}

/// A claim that never posted, as [`PlatformPostClaimRepository::unposted_platform_posts`]
/// lists it.
#[derive(Clone, PartialEq, Eq)]
pub struct UnpostedClaim {
    /// What the claim is about, within its purpose.
    pub subject: String,
    /// The token that releases it.
    pub lease_token: String,
    /// When it was taken.
    pub claimed_at: Timestamp,
}

/// Prints every field but the lease token, which grants the right to release
/// the claim and so stays out of logs and panics.
impl fmt::Debug for UnpostedClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnpostedClaim")
            .field("subject", &self.subject)
            .field("lease_token", &"[redacted]")
            .field("claimed_at", &self.claimed_at)
            .finish()
    }
}

/// The primary key is the claim: a row an earlier trigger inserted is left
/// alone unless it never posted and was taken before `$6`, and the affected
/// count says whether this call took it. `excluded` names the proposed row on
/// both engines.
pub(crate) const CLAIM_PLATFORM_POST_ONCE_SQL: &str = r"
            INSERT INTO platform_post_claims (tenant_id, user_id, purpose, subject, claimed_at_ms, lease_token)
            VALUES ($1, $2, $3, $4, $5, $7)
            ON CONFLICT (tenant_id, user_id, purpose, subject) DO UPDATE
                SET claimed_at_ms = excluded.claimed_at_ms, lease_token = excluded.lease_token
                WHERE platform_post_claims.posted_at_ms IS NULL
                  AND platform_post_claims.claimed_at_ms < $6
            ";

/// Mark the claim's post landed at `$5`, so the once-claim never retakes it.
pub(crate) const MARK_PLATFORM_POST_POSTED_SQL: &str = r"
            UPDATE platform_post_claims
            SET posted_at_ms = $5
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = $3 AND subject = $4
              AND lease_token = $6
            ";

/// The same row, retaken once the claim it holds predates `$6`: the update's
/// condition is the claim, and the affected count says whether this call took
/// it. `excluded` names the proposed row on both engines.
pub(crate) const CLAIM_PLATFORM_POST_SINCE_SQL: &str = r"
            INSERT INTO platform_post_claims (tenant_id, user_id, purpose, subject, claimed_at_ms, lease_token)
            VALUES ($1, $2, $3, $4, $5, $7)
            ON CONFLICT (tenant_id, user_id, purpose, subject) DO UPDATE
                SET claimed_at_ms = excluded.claimed_at_ms, lease_token = excluded.lease_token
                WHERE platform_post_claims.claimed_at_ms < $6
            ";

pub(crate) const RELEASE_PLATFORM_POST_SQL: &str = r"
            DELETE FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = $3 AND subject = $4
              AND lease_token = $5
            ";

/// The latest landing across every subject of the purpose; an aggregate
/// always returns one row, NULL when nothing was posted.
pub(crate) const PLATFORM_POST_POSTED_AT_SQL: &str = r"
            SELECT MAX(posted_at_ms) AS posted_at_ms FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = $3
            ";

pub(crate) const UNPOSTED_PLATFORM_POSTS_SQL: &str = r"
            SELECT subject, lease_token, claimed_at_ms FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = $3
              AND posted_at_ms IS NULL AND lease_token IS NOT NULL
            ORDER BY claimed_at_ms
            ";

/// `$4` to `$9` are the purposes left out of the count.
pub(crate) const PLATFORM_POSTS_LANDED_SINCE_SQL: &str = r"
            SELECT COUNT(*) FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2 AND posted_at_ms >= $3
              AND purpose NOT IN ($4, $5, $6, $7, $8, $9)
            ";

pub(crate) const PLATFORM_POST_PURPOSES_CLAIMED_BETWEEN_SQL: &str = r"
            SELECT purpose FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2
              AND claimed_at_ms >= $3 AND claimed_at_ms < $4
            ";

/// Emit the whole [`PlatformPostClaimRepository`] implementation for one
/// backend type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]) for the tenant and user columns.
macro_rules! impl_platform_post_claim_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl PlatformPostClaimRepository for $ty {
            async fn claim_platform_post_once(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
                subject: &str,
                lease_expired_before: Timestamp,
                claimed_at: Timestamp,
            ) -> AppResult<Option<String>> {
                let token = uuid::Uuid::new_v4().to_string();
                let result = sqlx::query(CLAIM_PLATFORM_POST_ONCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(purpose)
                    .bind(subject)
                    .bind(claimed_at.epoch_millis())
                    .bind(lease_expired_before.epoch_millis())
                    .bind(&token)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to claim the platform post: {e}"))
                    })?;
                Ok((result.rows_affected() == 1).then_some(token))
            }

            async fn mark_platform_post_posted(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
                subject: &str,
                lease_token: &str,
                posted_at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(MARK_PLATFORM_POST_POSTED_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(purpose)
                    .bind(subject)
                    .bind(posted_at.epoch_millis())
                    .bind(lease_token)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to mark the platform post posted: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn claim_platform_post_since(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
                subject: &str,
                since: Timestamp,
                claimed_at: Timestamp,
            ) -> AppResult<Option<String>> {
                let token = uuid::Uuid::new_v4().to_string();
                let result = sqlx::query(CLAIM_PLATFORM_POST_SINCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(purpose)
                    .bind(subject)
                    .bind(claimed_at.epoch_millis())
                    .bind(since.epoch_millis())
                    .bind(&token)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to claim the periodic platform post: {e}"
                        ))
                    })?;
                Ok((result.rows_affected() == 1).then_some(token))
            }

            async fn release_platform_post(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
                subject: &str,
                lease_token: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(RELEASE_PLATFORM_POST_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(purpose)
                    .bind(subject)
                    .bind(lease_token)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to release the platform post: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn platform_post_posted_at(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
            ) -> AppResult<Option<Timestamp>> {
                let posted_at_ms: Option<Option<i64>> =
                    sqlx::query_scalar(PLATFORM_POST_POSTED_AT_SQL)
                        .bind($ids::bind(tenant_id.as_uuid()))
                        .bind($ids::bind(user_id))
                        .bind(purpose)
                        .fetch_optional(self.pool())
                        .await
                        .map_err(|e| {
                            AppError::database(format!(
                                "Failed to read when the platform post landed: {e}"
                            ))
                        })?;
                posted_at_ms
                    .flatten()
                    .map(|ms| {
                        Timestamp::from_epoch_millis(ms).ok().ok_or_else(|| {
                            AppError::database(format!(
                                "platform_post_claims.posted_at_ms {ms} is not a representable instant"
                            ))
                        })
                    })
                    .transpose()
            }

            async fn unposted_platform_posts(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
            ) -> AppResult<Vec<UnpostedClaim>> {
                let rows: Vec<(String, String, i64)> =
                    sqlx::query_as(UNPOSTED_PLATFORM_POSTS_SQL)
                        .bind($ids::bind(tenant_id.as_uuid()))
                        .bind($ids::bind(user_id))
                        .bind(purpose)
                        .fetch_all(self.pool())
                        .await
                        .map_err(|e| {
                            AppError::database(format!(
                                "Failed to list the posts still owed: {e}"
                            ))
                        })?;
                rows.into_iter()
                    .map(|(subject, lease_token, claimed_at_ms)| {
                        let claimed_at = Timestamp::from_epoch_millis(claimed_at_ms)
                            .ok()
                            .ok_or_else(|| {
                                AppError::database(format!(
                                    "platform_post_claims.claimed_at_ms {claimed_at_ms} is not a representable instant"
                                ))
                            })?;
                        Ok(UnpostedClaim {
                            subject,
                            lease_token,
                            claimed_at,
                        })
                    })
                    .collect()
            }

            async fn platform_posts_landed_since(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                since: Timestamp,
            ) -> AppResult<u32> {
                let landed: i64 = sqlx::query_scalar(PLATFORM_POSTS_LANDED_SINCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(since.epoch_millis())
                    .bind(PostPurpose::RoutineAboutAthlete.as_str())
                    .bind(PostPurpose::Announcement.as_str())
                    .bind(PostPurpose::SilenceReminder.as_str())
                    .bind(PostPurpose::AnswerPrivately.as_str())
                    .bind(PostPurpose::LegalAsk.as_str())
                    .bind(PostPurpose::LeadOffer.as_str())
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to count the posts that landed: {e}"))
                    })?;
                Ok(u32::try_from(landed).unwrap_or(u32::MAX))
            }

            async fn platform_post_purposes_claimed_between(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                since: Timestamp,
                until: Timestamp,
            ) -> AppResult<Vec<String>> {
                sqlx::query_scalar(PLATFORM_POST_PURPOSES_CLAIMED_BETWEEN_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(since.epoch_millis())
                    .bind(until.epoch_millis())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list the recent post claims: {e}"))
                    })
            }
        }
    };
}
pub(crate) use impl_platform_post_claim_repository;
