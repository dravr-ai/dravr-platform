// ABOUTME: WebAuthn passkey ceremonies: register a passkey, and the assertion that approves one grant
// ABOUTME: Ceremony state lives server-side, taken once; a held passkey never approves; a proof is bound to one grant (carnet#1849)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Passkey ceremonies (carnet#1849).
//!
//! Two ceremonies run here, each in two halves:
//!
//! - **Registration** adds a passkey to the signed-in athlete's account.
//!   The caller decides when it may start approving: an emailed enrolment
//!   or recovery passes `approves_after` 24 h ahead.
//! - **Approval** is the assertion the consent page runs before a grant
//!   records `owner_verified`. It is offered only over the athlete's
//!   passkeys whose hold has ended, and it is bound to the grant: the
//!   caller passes the grant's review digest as `binding` when it starts,
//!   and the same digest when it finishes, so a proof made for one grant
//!   never approves another.
//!
//! The ceremony state (the challenge and what it was issued for) stays in
//! `passkey_ceremonies`; the browser holds only the ceremony id. Finishing
//! takes the row in the same statement that reads it, so a ceremony is
//! finished at most once, and only by the athlete who started it, within
//! [`CEREMONY_LIFETIME`]. Neither challenges, browser responses nor
//! credential material are logged.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_database::repositories::{
    PasskeyCeremony, PasskeyCeremonyKind, PasskeyCeremonyRepository,
    PasskeyEnrolmentLinkRepository, UserPasskey, UserPasskeyRepository,
};
use pierre_database::RepositoryRegistry;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tracing::{debug, info, warn};
use uuid::Uuid;
use webauthn_rs::prelude::{
    AuthenticationResult, CredentialID, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential,
};
use webauthn_rs::Webauthn;

use crate::config::PasskeyConfig;
use crate::oidc_rp;

pub use webauthn_rs::prelude::{CreationChallengeResponse, RequestChallengeResponse};

/// How long a ceremony may be finished after it starts.
pub const CEREMONY_LIFETIME: Elapsed = Elapsed::minutes(5);

/// The longest passkey name an athlete may type, in characters.
pub const MAX_PASSKEY_NAME_CHARS: usize = 64;

/// `name` as a passkey is stored under: trimmed, and `None` when that leaves
/// it blank or longer than [`MAX_PASSKEY_NAME_CHARS`].
#[must_use]
pub fn passkey_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= MAX_PASSKEY_NAME_CHARS).then_some(name)
}

/// Whether a registration adds the passkey beside the athlete's others or
/// replaces them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Registration {
    /// Beside the others
    Add,
    /// Recovery: the new passkey replaces every other one, in one transaction
    ReplaceOthers,
}

/// The options a ceremony hands the browser, and the id that finishes it.
#[derive(Debug, Clone, Serialize)]
pub struct PasskeyChallenge<T> {
    /// The id the browser sends back to finish the ceremony
    pub ceremony_id: String,
    /// The options for `navigator.credentials.create()` or `.get()`
    pub options: T,
}

/// Why a passkey ceremony was refused. Each names the check that failed;
/// none carries a challenge, a browser response or credential material.
#[derive(Debug, Clone)]
pub enum PasskeyError {
    /// The athlete has registered no passkey
    NoPasskey,
    /// Every passkey the athlete holds is still on hold; the first hold
    /// ends at `approves_after`
    OnlyHeldPasskeys {
        /// When the first of them may start approving
        approves_after: Timestamp,
    },
    /// No ceremony of this kind is open under this id for this athlete:
    /// unknown, another athlete's, already finished or expired
    CeremonyNotFound,
    /// The approval was started for another grant
    BindingMismatch,
    /// The passkey name is blank or longer than [`MAX_PASSKEY_NAME_CHARS`]
    InvalidName,
    /// The browser's response is not a `WebAuthn` credential
    MalformedResponse,
    /// The authenticator's response does not verify against the ceremony
    Rejected,
    /// The passkey that answered was removed or put on hold since the
    /// ceremony started
    PasskeyNotEligible,
    /// Reading or writing the stored passkeys or ceremonies failed
    Store(AppError),
}

impl fmt::Display for PasskeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPasskey => f.write_str("no passkey is registered on this account"),
            Self::OnlyHeldPasskeys { approves_after } => write!(
                f,
                "every passkey on this account is on hold until at least {approves_after}"
            ),
            Self::CeremonyNotFound => {
                f.write_str("passkey ceremony is unknown, expired or already finished")
            }
            Self::BindingMismatch => f.write_str("passkey proof was made for another approval"),
            Self::InvalidName => write!(
                f,
                "passkey name must be 1 to {MAX_PASSKEY_NAME_CHARS} characters"
            ),
            Self::MalformedResponse => f.write_str("passkey response is malformed"),
            Self::Rejected => f.write_str("passkey response does not verify"),
            Self::PasskeyNotEligible => f.write_str("passkey can no longer approve"),
            Self::Store(e) => write!(f, "passkey store failed: {e}"),
        }
    }
}

impl Error for PasskeyError {}

impl From<PasskeyError> for AppError {
    /// Each refusal under its structured code. The ones a client is shown
    /// verbatim (permission denied) are written out here, so the reviewed
    /// inventory of refusal messages reads them as they ship.
    fn from(error: PasskeyError) -> Self {
        let message = error.to_string();
        match error {
            PasskeyError::Store(e) => e,
            PasskeyError::NoPasskey => Self::new(
                ErrorCode::PermissionDenied,
                "No passkey is registered on this account",
            ),
            PasskeyError::OnlyHeldPasskeys { approves_after } => Self::new(
                ErrorCode::PermissionDenied,
                format!("Every passkey on this account is on hold until at least {approves_after}"),
            ),
            PasskeyError::CeremonyNotFound => Self::new(ErrorCode::ResourceNotFound, message),
            PasskeyError::InvalidName | PasskeyError::MalformedResponse => {
                Self::new(ErrorCode::InvalidInput, message)
            }
            // A passkey that did not confirm is a refused action, never an
            // unidentified caller: a 401 here would sign the web app out.
            PasskeyError::BindingMismatch => Self::new(
                ErrorCode::PermissionDenied,
                "This passkey confirmation was made for another action",
            ),
            PasskeyError::Rejected => Self::new(
                ErrorCode::PermissionDenied,
                "Your passkey did not confirm this",
            ),
            PasskeyError::PasskeyNotEligible => Self::new(
                ErrorCode::PermissionDenied,
                "This passkey can no longer confirm this",
            ),
        }
    }
}

impl From<AppError> for PasskeyError {
    fn from(error: AppError) -> Self {
        Self::Store(error)
    }
}

/// What one sweep of expired passkey rows removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasskeySweep {
    /// Expired ceremonies
    pub ceremonies: u64,
    /// Expired enrolment and recovery links
    pub enrolment_links: u64,
}

/// Runs passkey ceremonies against the configured relying party and the
/// stored passkeys.
#[derive(Clone)]
pub struct PasskeyService {
    webauthn: Webauthn,
    /// Shared with the repository registry, which every request handler reads
    passkeys: Arc<dyn UserPasskeyRepository>,
    /// Shared with the repository registry
    ceremonies: Arc<dyn PasskeyCeremonyRepository>,
    /// Shared with the repository registry
    enrolment_links: Arc<dyn PasskeyEnrolmentLinkRepository>,
}

impl fmt::Debug for PasskeyService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyService")
            .field("webauthn", &self.webauthn)
            .finish_non_exhaustive()
    }
}

impl PasskeyService {
    /// Ceremonies for `config`'s relying party over `repositories`.
    #[must_use]
    pub fn new(config: &PasskeyConfig, repositories: &RepositoryRegistry) -> Self {
        Self {
            webauthn: config.webauthn().clone(),
            passkeys: repositories.user_passkeys.clone(),
            ceremonies: repositories.passkey_ceremonies.clone(),
            enrolment_links: repositories.passkey_enrolment_links.clone(),
        }
    }

    /// Start registering a passkey for `user_id`.
    ///
    /// `user_name` is the account name an authenticator files the passkey
    /// under (the account email), `display_name` the name it shows. The
    /// athlete's registered passkeys are excluded, so one authenticator is
    /// not registered twice. The ceremony may be finished until
    /// [`CEREMONY_LIFETIME`] after `now`.
    ///
    /// # Errors
    /// [`PasskeyError::Store`] when the passkeys cannot be read or the
    /// ceremony cannot be stored.
    pub async fn start_registration(
        &self,
        user_id: Uuid,
        user_name: &str,
        display_name: &str,
        now: Timestamp,
    ) -> Result<PasskeyChallenge<CreationChallengeResponse>, PasskeyError> {
        let registered = self.stored_passkeys(user_id).await?;
        let exclude: Vec<CredentialID> = registered
            .iter()
            .map(|(_, p)| p.cred_id().clone())
            .collect();
        let (options, state) = self
            .webauthn
            .start_passkey_registration(user_id, user_name, display_name, Some(exclude))
            .map_err(|e| internal(&format!("registration could not start: {e}")))?;
        let ceremony_id = self
            .open_ceremony(user_id, PasskeyCeremonyKind::Register, &state, None, now)
            .await?;
        debug!(user_id = %user_id, "Passkey registration started");
        Ok(PasskeyChallenge {
            ceremony_id,
            options,
        })
    }

    /// Finish registering a passkey: verify the browser's `response` to
    /// ceremony `ceremony_id` and store the passkey under `name`.
    ///
    /// The passkey signs in at once and approves from `approves_after`,
    /// which the caller sets (24 h ahead for an emailed enrolment or
    /// recovery). Answers the stored passkey's id, its credential id in
    /// base64url. The ceremony is spent whatever the outcome, except for an
    /// invalid name, which is refused before the ceremony is read.
    ///
    /// # Errors
    /// [`PasskeyError::InvalidName`], [`PasskeyError::CeremonyNotFound`],
    /// [`PasskeyError::MalformedResponse`], [`PasskeyError::Rejected`], or
    /// [`PasskeyError::Store`] (which includes a credential already
    /// registered to an account).
    pub async fn finish_registration(
        &self,
        user_id: Uuid,
        ceremony_id: &str,
        response: &str,
        name: &str,
        approves_after: Timestamp,
        now: Timestamp,
    ) -> Result<String, PasskeyError> {
        let finish = Finish {
            user_id,
            ceremony_id,
            response,
            name,
            approves_after,
            now,
        };
        self.finish_registering(finish, Registration::Add).await
    }

    /// Finish registering a passkey that recovers the account: as
    /// [`Self::finish_registration`], and the athlete's every other passkey
    /// is removed in the same transaction that stores this one, so a
    /// recovery never leaves the account with both or with neither.
    ///
    /// # Errors
    /// As [`Self::finish_registration`].
    pub async fn finish_recovery(
        &self,
        user_id: Uuid,
        ceremony_id: &str,
        response: &str,
        name: &str,
        approves_after: Timestamp,
        now: Timestamp,
    ) -> Result<String, PasskeyError> {
        let finish = Finish {
            user_id,
            ceremony_id,
            response,
            name,
            approves_after,
            now,
        };
        self.finish_registering(finish, Registration::ReplaceOthers)
            .await
    }

    /// The body both registrations share.
    async fn finish_registering(
        &self,
        finish: Finish<'_>,
        registration: Registration,
    ) -> Result<String, PasskeyError> {
        use base64::Engine as _;

        let Finish {
            user_id,
            ceremony_id,
            response,
            name,
            approves_after,
            now,
        } = finish;
        let name = passkey_name(name).ok_or(PasskeyError::InvalidName)?;
        let ceremony = self
            .take_ceremony(user_id, ceremony_id, PasskeyCeremonyKind::Register, now)
            .await?;
        let state: PasskeyRegistration =
            decode_stored(ceremony.state.expose_secret(), "ceremony state")?;
        let credential: RegisterPublicKeyCredential =
            serde_json::from_str(response).map_err(|_| PasskeyError::MalformedResponse)?;
        let passkey = self
            .webauthn
            .finish_passkey_registration(&credential, &state)
            .map_err(|e| {
                warn!(user_id = %user_id, error = %e, "Passkey registration refused");
                PasskeyError::Rejected
            })?;
        let id = URL_SAFE_NO_PAD.encode(passkey.cred_id());
        let stored = UserPasskey {
            id: id.clone(),
            user_id,
            passkey: encode_stored(&passkey, "passkey")?,
            name: name.to_owned(),
            approves_after,
            created_at: now,
            last_used_at: None,
        };
        match registration {
            Registration::Add => {
                self.passkeys.insert_passkey(&stored).await?;
                info!(user_id = %user_id, approves_after = %approves_after, "Passkey registered");
            }
            Registration::ReplaceOthers => {
                let revoked = self
                    .passkeys
                    .insert_passkey_replacing_others(&stored)
                    .await?;
                info!(
                    user_id = %user_id,
                    approves_after = %approves_after,
                    revoked,
                    "Passkey registered by recovery; the others revoked"
                );
            }
        }
        Ok(id)
    }

    /// Whether the athlete holds a passkey that may approve a grant at
    /// `now`, read without opening a ceremony: the consent screen asks this
    /// before it offers Approve. The same rule as [`Self::start_approval`].
    ///
    /// # Errors
    /// [`PasskeyError::NoPasskey`], [`PasskeyError::OnlyHeldPasskeys`] or
    /// [`PasskeyError::Store`], as [`Self::start_approval`] refuses.
    pub async fn approval_ready(&self, user_id: Uuid, now: Timestamp) -> Result<(), PasskeyError> {
        approving_passkeys(self.stored_passkeys(user_id).await?, now).map(|_| ())
    }

    /// Start the assertion that approves one grant: `binding` is the grant's
    /// review digest, which [`Self::finish_approval`] must be given again.
    ///
    /// Only passkeys whose hold has ended by `now` are offered.
    ///
    /// # Errors
    /// [`PasskeyError::NoPasskey`] when the athlete has none,
    /// [`PasskeyError::OnlyHeldPasskeys`] when every one is still on hold,
    /// or [`PasskeyError::Store`].
    pub async fn start_approval(
        &self,
        user_id: Uuid,
        binding: &str,
        now: Timestamp,
    ) -> Result<PasskeyChallenge<RequestChallengeResponse>, PasskeyError> {
        let eligible = approving_passkeys(self.stored_passkeys(user_id).await?, now)?;
        let (options, state) = self
            .webauthn
            .start_passkey_authentication(&eligible)
            .map_err(|e| internal(&format!("approval could not start: {e}")))?;
        let ceremony_id = self
            .open_ceremony(
                user_id,
                PasskeyCeremonyKind::Authenticate,
                &state,
                Some(binding),
                now,
            )
            .await?;
        debug!(user_id = %user_id, passkeys = eligible.len(), "Passkey approval started");
        Ok(PasskeyChallenge {
            ceremony_id,
            options,
        })
    }

    /// Finish the approval assertion: the ceremony must have been started
    /// for `binding`, the browser's `response` must verify, and the passkey
    /// that answered must still be the athlete's and past its hold at `now`.
    /// Its counter and last use are stored. The ceremony is spent whatever
    /// the outcome.
    ///
    /// # Errors
    /// [`PasskeyError::CeremonyNotFound`], [`PasskeyError::BindingMismatch`],
    /// [`PasskeyError::MalformedResponse`], [`PasskeyError::Rejected`],
    /// [`PasskeyError::PasskeyNotEligible`] or [`PasskeyError::Store`].
    pub async fn finish_approval(
        &self,
        user_id: Uuid,
        ceremony_id: &str,
        binding: &str,
        response: &str,
        now: Timestamp,
    ) -> Result<(), PasskeyError> {
        let result = self
            .verify_approval(user_id, ceremony_id, binding, response, now)
            .await?;
        self.record_approval_use(user_id, &result, now).await?;
        info!(user_id = %user_id, "Passkey approval verified");
        Ok(())
    }

    /// Take ceremony `ceremony_id`, check it was opened for `binding`, and
    /// verify the browser's `response` against it.
    async fn verify_approval(
        &self,
        user_id: Uuid,
        ceremony_id: &str,
        binding: &str,
        response: &str,
        now: Timestamp,
    ) -> Result<AuthenticationResult, PasskeyError> {
        let ceremony = self
            .take_ceremony(user_id, ceremony_id, PasskeyCeremonyKind::Authenticate, now)
            .await?;
        if ceremony.binding.as_deref() != Some(binding) {
            warn!(user_id = %user_id, "Passkey proof offered for another approval");
            return Err(PasskeyError::BindingMismatch);
        }
        let state: PasskeyAuthentication =
            decode_stored(ceremony.state.expose_secret(), "ceremony state")?;
        let credential: PublicKeyCredential =
            serde_json::from_str(response).map_err(|_| PasskeyError::MalformedResponse)?;
        self.webauthn
            .finish_passkey_authentication(&credential, &state)
            .map_err(|e| {
                warn!(user_id = %user_id, error = %e, "Passkey approval refused");
                PasskeyError::Rejected
            })
    }

    /// Store the counter and last use of the passkey that answered `result`,
    /// refusing one removed or put back on hold since its ceremony started.
    async fn record_approval_use(
        &self,
        user_id: Uuid,
        result: &AuthenticationResult,
        now: Timestamp,
    ) -> Result<(), PasskeyError> {
        use base64::Engine as _;

        // The ceremony holds the credentials as they were when it started:
        // re-read the one that answered, so a passkey removed or put back
        // on hold since then does not approve.
        let id = URL_SAFE_NO_PAD.encode(result.cred_id());
        let Some(stored) = self.passkeys.get_passkey(&id, user_id).await? else {
            warn!(user_id = %user_id, "Passkey approval by a passkey since removed");
            return Err(PasskeyError::PasskeyNotEligible);
        };
        if stored.approves_after > now {
            warn!(user_id = %user_id, "Passkey approval by a passkey on hold");
            return Err(PasskeyError::PasskeyNotEligible);
        }
        let mut passkey: Passkey = decode_stored(&stored.passkey, "passkey")?;
        if passkey.update_credential(result).is_none() {
            return Err(PasskeyError::PasskeyNotEligible);
        }
        // Written on every approval, not only when the counter moved: a
        // synced passkey reports counter 0 forever, and its last use still
        // happened.
        if !self
            .passkeys
            .update_passkey_after_use(&id, user_id, &encode_stored(&passkey, "passkey")?, now)
            .await?
        {
            return Err(PasskeyError::PasskeyNotEligible);
        }
        Ok(())
    }

    /// Delete every ceremony and enrolment link expired at `now`.
    ///
    /// # Errors
    /// [`PasskeyError::Store`] when a sweep fails.
    pub async fn sweep_expired(&self, now: Timestamp) -> Result<PasskeySweep, PasskeyError> {
        let ceremonies = self
            .ceremonies
            .delete_expired_passkey_ceremonies(now)
            .await?;
        let enrolment_links = self
            .enrolment_links
            .delete_expired_passkey_enrolment_links(now)
            .await?;
        debug!(ceremonies, enrolment_links, "Expired passkey rows swept");
        Ok(PasskeySweep {
            ceremonies,
            enrolment_links,
        })
    }

    /// The athlete's stored passkeys, each beside the `webauthn-rs` passkey
    /// it holds.
    async fn stored_passkeys(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<(UserPasskey, Passkey)>, PasskeyError> {
        self.passkeys
            .list_passkeys(user_id)
            .await?
            .into_iter()
            .map(|stored| {
                let passkey = decode_stored(&stored.passkey, "passkey")?;
                Ok((stored, passkey))
            })
            .collect()
    }

    /// Store a ceremony just begun, and answer its id.
    async fn open_ceremony<S: Serialize + Sync>(
        &self,
        user_id: Uuid,
        kind: PasskeyCeremonyKind,
        state: &S,
        binding: Option<&str>,
        now: Timestamp,
    ) -> Result<String, PasskeyError> {
        let id = oidc_rp::random_token()?;
        self.ceremonies
            .insert_passkey_ceremony(&PasskeyCeremony {
                id: id.clone(),
                user_id,
                kind,
                state: SecretString::from(encode_stored(state, "ceremony state")?),
                binding: binding.map(str::to_owned),
                expires_at: now + CEREMONY_LIFETIME,
            })
            .await?;
        Ok(id)
    }

    /// Take the athlete's open ceremony `id` of `kind`; any other is one
    /// refusal, whichever way it failed.
    async fn take_ceremony(
        &self,
        user_id: Uuid,
        id: &str,
        kind: PasskeyCeremonyKind,
        now: Timestamp,
    ) -> Result<PasskeyCeremony, PasskeyError> {
        match self
            .ceremonies
            .take_passkey_ceremony(id, user_id, now)
            .await?
        {
            Some(ceremony) if ceremony.kind == kind => Ok(ceremony),
            _ => {
                debug!(user_id = %user_id, kind = kind.as_str(), "No open passkey ceremony");
                Err(PasskeyError::CeremonyNotFound)
            }
        }
    }
}

/// The passkeys of `registered` that may approve at `now`: those whose hold
/// has ended. None: [`PasskeyError::NoPasskey`] when there are none at all,
/// else [`PasskeyError::OnlyHeldPasskeys`] naming the first hold's end.
fn approving_passkeys(
    registered: Vec<(UserPasskey, Passkey)>,
    now: Timestamp,
) -> Result<Vec<Passkey>, PasskeyError> {
    let first_hold_end = registered.iter().map(|(p, _)| p.approves_after).min();
    let eligible: Vec<Passkey> = registered
        .into_iter()
        .filter(|(stored, _)| stored.approves_after <= now)
        .map(|(_, passkey)| passkey)
        .collect();
    if eligible.is_empty() {
        return Err(
            first_hold_end.map_or(PasskeyError::NoPasskey, |approves_after| {
                PasskeyError::OnlyHeldPasskeys { approves_after }
            }),
        );
    }
    Ok(eligible)
}

/// The arguments of finishing a registration, one ceremony's worth.
struct Finish<'call> {
    user_id: Uuid,
    ceremony_id: &'call str,
    response: &'call str,
    name: &'call str,
    approves_after: Timestamp,
    now: Timestamp,
}

/// `value` as stored JSON. Names only `what` on failure, never the value.
fn encode_stored<T: Serialize>(value: &T, what: &str) -> Result<String, PasskeyError> {
    serde_json::to_string(value).map_err(|_| internal(&format!("{what} does not encode")))
}

/// Stored JSON read back. Names only `what` on failure, never the text.
fn decode_stored<T: DeserializeOwned>(text: &str, what: &str) -> Result<T, PasskeyError> {
    serde_json::from_str(text).map_err(|_| internal(&format!("stored {what} does not decode")))
}

/// An internal fault in a passkey ceremony.
fn internal(message: &str) -> PasskeyError {
    PasskeyError::Store(AppError::internal(format!("Passkeys: {message}")))
}
