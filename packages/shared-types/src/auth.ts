// ABOUTME: Shared TypeScript types for authentication and user management
// ABOUTME: User types, login responses, OAuth types

import type { PlanTier } from './billing.js';
import type { DelegationReadRefusal } from './groups.js';

// ========== USER TYPES ==========

/** User role */
export type UserRole = 'admin' | 'user';

/**
 * Whether an account holds the admin role: the one way the web app asks.
 *
 * `role` decides. The `is_admin` field the server sends beside it is derived
 * from `role`, and no gate reads it where `role` is sent: the two columns once
 * disagreed, and a gate left on the flag refused both founders (carnet#1574).
 * Takes the account, not a role string, so a group membership's own `admin`
 * role is never mistaken for this one.
 */
export function hasAdminRole(user: Pick<User, 'role'> | null | undefined): boolean {
  return user?.role === 'admin';
}

/**
 * How an admin chose to use the web app for this sign-in (carnet#1631): the
 * admin console, or the athlete app on their own account. A view, never an
 * authority: the server serves an admin's session the same either way.
 */
export type ViewMode = 'admin' | 'athlete';

/**
 * Whether the web app draws the admin console for this account. Only an admin
 * can, and an admin who chose the athlete mode gets the athlete app. A mode not
 * chosen yet reads as the console, so nothing personal is fetched for an admin
 * before they pick. Authority gates (impersonation, the reply model line) keep
 * reading `hasAdminRole`.
 */
export function actsAsAdmin(
  user: Pick<User, 'role'> | null | undefined,
  viewMode: ViewMode | null | undefined,
): boolean {
  return hasAdminRole(user) && viewMode !== 'athlete';
}

/** User account status */
export type UserStatus = 'pending' | 'active' | 'suspended';

/** User subscription tier: the same slugs a plan is named by. */
export type UserTier = PlanTier;

/**
 * Coaching persona — orthogonal to the chosen agent's personality.
 *
 * Controls output format / citation density / notification cadence:
 * - `casual` — friend-texting prose, no jargon, P0-only push
 * - `enthusiast` — prose with optional data citations, P0/P1 push
 * - `power_athlete` — Section 11 discipline, line-by-line numeric reports,
 *   framework citations on every numeric claim, full P0/P1/P2 push
 * - `coach` — inherits power_athlete + roster framing for managing other athletes
 *
 * Persisted as snake_case on the backend.
 */
export type CoachingPersona = 'casual' | 'enthusiast' | 'power_athlete' | 'coach';

/** A user in the system */
export interface User {
  /** Primary user identifier */
  id: string;
  /** Alternative identifier (alias for id) */
  user_id?: string;
  email: string;
  display_name?: string;
  is_admin: boolean;
  role: UserRole;
  /** Account status (use user_status or status) */
  user_status?: UserStatus;
  status?: UserStatus;
  /**
   * Whether the user has confirmed their email address.
   *
   * Absent means the surface that produced this user did not resolve it —
   * deliberately not `false`, which would claim the address is unconfirmed when
   * the server simply didn't look. Populated on login and session restore, which
   * is where the clients decide between "confirm your email" and "awaiting review".
   */
  email_verified?: boolean;
  /**
   * Why a pending account waits, when it is because its email belonged to a
   * deleted account: the live tombstone it clears to continue. Sent by sign-in
   * and session refresh for a pending account only; absent otherwise.
   */
  email_tombstone?: EmailTombstone;
  /** Subscription tier (always present in user listings) */
  tier: UserTier;
  /** Active tenant identifier for multi-tenant operations */
  tenant_id?: string;
  /** Account creation timestamp (always present) */
  created_at: string;
  /** Last activity timestamp */
  last_active?: string;
  /** Admin who approved this user */
  approved_by?: string;
  /** Approval timestamp */
  approved_at?: string;
  /**
   * Whether the user consented to anonymized analytics tracking. The web and
   * mobile clients start PostHog only when this is `true`. Every response that
   * hands a client its own user carries it (see `SessionUser`); absent on the
   * surfaces that build a `User` without reading the column (admin listings),
   * and on a user cached by a client build older than the field.
   */
  analytics_consent?: boolean;
  /** When the user last updated their analytics consent preference */
  analytics_consent_at?: string;
  /**
   * Whether the user has answered the analytics question, yes or no. `false`
   * means never asked, and onboarding asks once (carnet#1366). Sent with
   * `analytics_consent` on every response that hands a client its own user;
   * absent means unknown (an older server or cached user), which never asks.
   */
  analytics_consent_answered?: boolean;
  /**
   * What the account must accept, what it accepted and whether it owes an
   * acceptance (carnet#1081). Sent by `/oauth/token`, `/api/auth/session` and
   * the Firebase login; absent where the server did not resolve it, which
   * never shows the accept screen.
   */
  legal?: LegalStatus;
  /** Output-format / cadence preference. Defaults to `casual` for new users. */
  coaching_persona?: CoachingPersona;
  /** True when the user has access to the Coach-tier roster UI. */
  manages_roster?: boolean;
  /**
   * What a pending account waits on, as its sign-up was told: `confirm_email`
   * activates once the address is confirmed, `review` waits on an
   * administrator even after that. `active` for an active account. Sent with
   * the session so the waiting screen words it on any tab or device
   * (carnet#1650); absent for a suspended account, which waits on nothing.
   */
  activation?: 'active' | 'confirm_email' | 'review';
  /**
   * BCP-47 short locale the athlete is answered in (`fr`, `en`, `es`, `de`,
   * `pt`). Sent by `/oauth/token`, `/api/auth/session` and the Firebase login
   * as `UserInfo.locale`; absent on the surfaces that build a `User` without
   * reading the column (admin listings).
   */
  locale?: string;
}

/**
 * The user a sign-in or session restore hands the client — the server's
 * `UserInfo`, sent by `/oauth/token`, `/api/auth/session` and the Firebase
 * login. It always carries `analytics_consent`, the flag a client boots
 * analytics on, so a client that replaces its user with this copy never
 * loses the consent the user gave.
 */
export type SessionUser = User & { analytics_consent: boolean };

/** Extended user for admin views (deprecated: use User directly) */
export type AdminUser = User;

// ========== THEME PREFERENCE ==========

/**
 * The theme the user pinned across their devices (`users.theme`).
 * `null` means "follow the system" — the clients resolve the OS scheme
 * locally and the server stores that no pin exists.
 */
export type ThemePreference = 'light' | 'dark' | null;

/** Body of `PUT /api/user/theme`; the server answers `204 No Content`. */
export interface UpdateThemeRequest {
  theme: ThemePreference;
}

// ========== ACCOUNT DELETION ==========

/**
 * What blocks a self-serve account delete: something another person relies
 * on. The `kind` values are the server's `UserReferenceKind`; `detail` names
 * the row (a group name, a tenant, an agent title, a plan).
 */
export type AccountDeletionBlockerKind =
  | 'owns_coaching_group'
  | 'coaches_coaching_group'
  | 'created_group_invite'
  | 'admin_config_override'
  | 'admin_config_audit'
  | 'tenant_oauth_credentials'
  | 'llm_credentials'
  | 'approved_user'
  | 'owns_tenant'
  | 'authored_agent'
  | 'billing_subscription';

export interface AccountDeletionBlocker {
  kind: AccountDeletionBlockerKind;
  detail: string;
}

/** Body of `GET /api/user/account-deletion`. */
export interface AccountDeletionPreview {
  /** The email the confirmation must match. */
  email: string;
  /** False for an account that signs in only through Google or Apple. */
  requires_password: boolean;
  /** Providers the delete disconnects (revoked at the provider). */
  providers: string[];
  /** Empty when the account can be deleted now. */
  blockers: AccountDeletionBlocker[];
}

/** Body of `POST /api/user/account-deletion`. */
export interface DeleteAccountRequest {
  confirm_email: string;
  password?: string;
}

/** Success body of `POST /api/user/account-deletion`. */
export interface DeleteAccountResponse {
  message: string;
  disconnected_providers: string[];
}

/** The `error` code of a refused `POST /api/user/account-deletion`. */
export type AccountDeletionRefusal =
  | 'email_mismatch'
  | 'password_required'
  | 'password_incorrect'
  | 'too_many_attempts'
  | 'blocked';

// ========== IMPORT TOMBSTONES ==========

/**
 * The `details.error` of a refusal naming an identity a deleted account left
 * behind (a 409 from a provider link), and the OAuth return URL's `error`.
 */
export const IMPORT_TOMBSTONED_ERROR = 'import_tombstoned';

/** What an import tombstone names: a provider-side account, or an email. */
export type ImportTombstoneKind = 'provider_account' | 'email';

/** The live tombstone a deleted account left on the signed-in account's email. */
export interface EmailTombstone {
  /** The tombstone `POST /api/user/import-tombstones/clear` clears. */
  tombstone_id: string;
  /** When the deleted account's data was deleted (RFC 3339). */
  deleted_at: string;
}

/** One tombstone as `POST /api/user/import-tombstones/clear` left it. */
export interface ClearedImportTombstone {
  tombstone_id: string;
  kind: ImportTombstoneKind;
  provider: string | null;
  deleted_at: string;
  cleared_at: string | null;
}

/** Body of `POST /api/user/import-tombstones/clear`. */
export interface ClearImportTombstoneResponse {
  /** Every tombstone cleared; empty when the account's email names none. */
  cleared: ClearedImportTombstone[];
  /** The account's status after the admission re-run an email clear triggers. */
  user_status: UserStatus;
}

/** Body of `POST /api/user/signup-code/redeem` (carnet#1128). */
export interface RedeemSignupCodeResponse {
  /**
   * The account's status after the redemption: `active` when the code
   * activated it, `pending` while it waits on the email confirmation link.
   */
  user_status: UserStatus;
  /** Whether a coach's code joined the coach's group; `null` for an admin's code. */
  group_joined: boolean | null;
  /**
   * A group invite code that approves nothing: the server holds it until the
   * account is active and joins (carnet#1648). When true,
   * `user_status` is `pending` and `group_joined` is `null`.
   */
  group_invite_held?: boolean;
}

// ========== SIGNUP ATTRIBUTION ==========

/**
 * Where a sign-up arrived from: the `utm_*` campaign parameters of the link the
 * person landed on, and the `ref`, `placement` and `lang` a dravr.ai
 * create-account button adds to it. Sent, when known, in the register body and
 * the Firebase login body; the server attaches them to the `user.signed_up`
 * event and never stores them on the user.
 */
export interface SignupAttribution {
  utm_source?: string;
  utm_medium?: string;
  utm_campaign?: string;
  utm_term?: string;
  utm_content?: string;
  /** The site whose button sent the visitor, e.g. `dravr.ai`. */
  ref?: string;
  /** Which button on that site, e.g. `hero`. */
  placement?: string;
  /** The language of the page the button was on, e.g. `fr`. */
  lang?: string;
}

// ========== AUTH RESPONSE TYPES ==========

/** Response from login endpoint */
export interface LoginResponse {
  access_token: string;
  token_type: string;
  expires_in?: number;
  refresh_token?: string;
  user: SessionUser;
  csrf_token: string;
}

/** Response from registration endpoint */
export interface RegisterResponse {
  /**
   * The new account, named only when it is active at once. A registration that
   * waits answers the same whether or not the address already had an account.
   */
  user_id?: string;
  email: string;
  /** Account status at creation time ("pending" or "active") */
  user_status: 'pending' | 'active' | 'suspended';
  /** Display name, if the user supplied one at registration */
  display_name?: string;
  /**
   * What the account waits on. `message` says it in English; a client words
   * it in the athlete's language from this.
   */
  activation: 'active' | 'confirm_email' | 'review';
  message: string;
  /**
   * An authorization code for the account just created, present only when it
   * is active and the request carried `sign_in` (carnet#1147). Redeemed like
   * the hosted sign-in's code, with the verifier the app kept.
   */
  sign_in_code?: string;
}

/**
 * Response from `GET /api/auth/signup-config`, read before the register form renders.
 *
 * `open` is false while sign-up is paused (the admin's kill switch, or a
 * ceiling reached). `open_with_code` stays true while only a ceiling is: a
 * signup code is exempt from both. A non-null `turnstile_site_key` means the server checks
 * a Cloudflare Turnstile token on every registration, so the form must render
 * the widget and send its token as `turnstile_token`.
 */
export interface SignupConfig {
  open: boolean;
  open_with_code: boolean;
  turnstile_site_key: string | null;
  /** What the form's required legal box shows and sends back (carnet#1081). */
  legal: LegalRequirement;
}

// ========== LEGAL ACCEPTANCE ==========

/**
 * What every account must have accepted: the Terms of Service and Privacy
 * Policy versions (each the date of its page's "Updated" line), the minimum
 * age both state, and where the pages are. The server's `LegalRequirement`;
 * a client reads it from the server and never keeps its own copy.
 */
export interface LegalRequirement {
  terms_version: string;
  privacy_version: string;
  min_age: number;
  terms_url: string;
  privacy_url: string;
  /**
   * The day (`YYYY-MM-DD`, UTC) from which these versions block: until then
   * an acceptance of the versions they replaced stays in force (the notice a
   * version bump gives). `null` on an ask-only status (`LegalStatus.ask_only`),
   * which no day changes; a refusal and the sign-up config always name it.
   */
  effective_at: string | null;
}

/** The versions an account accepted last, and when (RFC 3339). */
export interface LegalAcceptedVersions {
  terms_version: string;
  privacy_version: string;
  accepted_at: string;
}

/**
 * An account's legal status, carried by the sign-in and session responses as
 * `user.legal`, and answered by `POST /api/user/legal-acceptance`.
 * `outstanding` is true when nothing was accepted or other versions were.
 */
export interface LegalStatus {
  required: LegalRequirement;
  /** `null` when the account never accepted. */
  accepted: LegalAcceptedVersions | null;
  outstanding: boolean;
  /**
   * True when the account's credentials are refused for it: it owes an
   * acceptance and none is in force (never accepted, or the notice of a
   * version bump has run out), and it did not exist before the Terms gate.
   * False while a bump's notice runs and for an `ask_only` account: those
   * are asked, not refused. Absent from a server that predates the
   * notice, and then read as `outstanding`.
   */
  blocking?: boolean;
  /**
   * True when the account is asked with no deadline: it existed before the
   * Terms gate, so owing them never refuses it, and `required.effective_at`
   * is `null`. Absent from a server that predates it.
   */
  ask_only?: boolean;
}

/**
 * The box a form or accept screen sends: the versions it showed (the current
 * ones, or the server refuses with `details.action` `accept_legal_terms`) and
 * the 16+ confirmation. `locale` is the language the words were shown in.
 */
export interface LegalAcceptanceInput {
  terms_version: string;
  privacy_version: string;
  age_16_plus: boolean;
  locale?: string;
}

/**
 * The `details.action` of a refusal that an acceptance answers: versions
 * other than the current ones on a form loaded before they moved, or an age
 * not confirmed. The server's `LEGAL_ACCEPTANCE_ACTION`; the refusal's
 * `details.required` carries the current `LegalRequirement`.
 */
export const LEGAL_ACCEPTANCE_ACTION = 'accept_legal_terms';

/** The client an accept screen ran in, as the server stores it. */
export type LegalAcceptanceSurface = 'web' | 'ios' | 'messaging' | 'mcp_client';

/**
 * What pressing the confirmation page's button came to, from
 * `POST /api/auth/verify-email`.
 *
 * `verified` and `verified_pending` are also the answer for a link already
 * used on a proven address, so a second press reads like the first.
 * `expired` is a genuine link on an unproven address: the page re-sends from
 * the same token. `invalid` is a link this server never issued.
 */
export type EmailConfirmationStatus = 'verified' | 'verified_pending' | 'expired' | 'invalid';

/** Response from `POST /api/auth/verify-email`. */
export interface EmailConfirmationResponse {
  status: EmailConfirmationStatus;
  /**
   * The single-use code for `POST /api/auth/complete-reset`, when confirming
   * from another browser than the one that registered replaced the password:
   * the page asks for a new one.
   */
  reset_token?: string;
}

/** Response from Firebase login */
export interface FirebaseLoginResponse {
  csrf_token: string;
  jwt_token: string;
  user: SessionUser;
  is_new_user: boolean;
}

/** Response from session restore endpoint */
export interface SessionResponse {
  user: SessionUser;
  access_token: string;
  csrf_token: string;
}

/** Response from forgot-password endpoint */
export interface ForgotPasswordResponse {
  message: string;
}

/** Response from complete-reset endpoint */
export interface ResetPasswordResponse {
  message: string;
}

// ========== OAUTH TYPES ==========

/** Extended provider status from /api/providers endpoint */
export interface ExtendedProviderStatus {
  provider: string;
  display_name: string;
  /**
   * The one line under the provider's name, in the reader's locale, as the
   * server resolves it. Every surface shows it as served.
   */
  description: string;
  requires_oauth: boolean;
  connected: boolean;
  /**
   * The backend whose stored connection serves a connected card — for the
   * Strava card `"strava"` (the native OAuth grant) or `"sciotte"` (the mirror
   * session). Compare it with the backend a re-auth is about to use to tell a
   * reconnect from a switch. Absent while the card is not connected.
   */
  connected_backend?: string;
  /**
   * How the connection behind a connected card was made: `"oauth"` for a
   * provider authorization, `"manual"` for a pasted credential (an
   * Intervals.icu API key), `"delegated"` for a card read through a group
   * coach's account. A reconnect goes back the same way — an Intervals.icu
   * card linked by API key reopens the key form, since a coach's roster
   * reads need the key (`intervalsConnectPath` in `@pierre/shared-constants`).
   * Absent while the card is not connected.
   */
  connection_type?: 'oauth' | 'synthetic' | 'manual' | 'delegated';
  /**
   * A connected provider whose session is no longer usable and needs the user
   * to reconnect (a dead signed-in session or a non-recoverable OAuth
   * refresh). Only meaningful when `connected` is true — render "Reconnect
   * needed" instead of a healthy "Connected".
   */
  needs_reauth: boolean;
  capabilities: string[];
  /**
   * For a user-facing provider with more than one auth backend (Strava and
   * Garmin can each be served by their OAuth or by the usr/pwd connection),
   * the backend a NEW connection should use: `"oauth"` while seats remain or
   * the athlete holds the grant, otherwise `"mirror"`. Absent for
   * single-backend providers.
   */
  recommended_backend?: 'oauth' | 'mirror';
  /**
   * Remaining OAuth seats for this provider when it is seat-limited: Strava's
   * shared apps and Garmin's Developer Program client. Absent for providers
   * without a seat cap.
   */
  seats_left?: number;
  /**
   * Connecting this provider first needs the account to accept its notice —
   * TrainingPeaks' and COROS' exposure notice, WHOOP's owner authorization —
   * until the current notice version is accepted. The client shows the notice
   * with a required checkbox before the credentials (and sends
   * `tos_consent: true` with the login) or before the OAuth start (and sends
   * `tos_consent=true` on it); either is refused without it.
   */
  consent_required: boolean;
  /**
   * Connecting needs an OAuth app of the athlete's own: no app of theirs, of
   * their tenant's or of the server's can authorize this provider for them,
   * so an OAuth start would reach the provider with no client it knows. Open
   * the own-app setup (`userApi.registerOAuthApp`) instead of starting the
   * OAuth flow. `false` for a provider without OAuth.
   *
   * Intervals.icu has no apps of an athlete's own, and an API key links it
   * without one: there `true` says only that its authorization is not
   * offered, and the client opens the key form, never an own-app setup.
   */
  own_app_required: boolean;
  /**
   * The redirect URL an athlete registers in their own OAuth app for this
   * provider: the server's callback, the one every authorization presents.
   * Absent for a provider without OAuth.
   */
  oauth_callback_url?: string;
  /**
   * The account's consent to AI use of this provider's data, for a provider
   * whose notice is one (WHOOP's owner authorization): `true` while given,
   * `false` while not given or withdrawn — then no model reads this
   * provider's data, though the athlete still sees it. Withdraw it with
   * `oauthApi.withdrawAiConsent`, give it back with `grantAiConsent`. Absent
   * for every provider that asks no such consent.
   */
  ai_consent?: boolean;
  /**
   * The athlete's connected backends that relay recordings of this card's
   * provider (`"intervals_icu"`, `"strava"`, `"sciotte"`,
   * `"sciotte_trainingpeaks"`), sorted: a Garmin-watch recording that reaches
   * Dravr through one of them is withheld from the AI until this card's
   * `ai_consent` is given, so the athlete can give it without connecting the
   * provider itself (carnet#1953). Absent when no connected backend relays
   * this provider; today only the Garmin card carries it.
   */
  relayed_by?: string[];
  /**
   * The account's consent to Dravr sending this provider its data, for a
   * provider that asks one (Garmin's workout transfer, carnet#1390): `true`
   * while given, `false` while not given or withdrawn — then Dravr writes
   * nothing to this provider. Withdraw it with
   * `oauthApi.withdrawTransferConsent`, give it back with
   * `grantTransferConsent`. Absent for every provider that asks no such
   * consent.
   */
  transfer_consent?: boolean;
  /**
   * The boxes a connect of this card still offers (carnet#1953): absent when
   * none. The server decides — none while the card is connected, so a
   * reconnect asks nothing, and none already given — and a client only
   * renders them.
   */
  connect_consents?: ConnectConsents;
  /**
   * What kind of account the user's own connection signed in with, once the
   * provider has reported it: `"coach"` for a TrainingPeaks coach account,
   * which keeps no calendar of its own. Absent until the role is read, and
   * for every provider that reports none.
   */
  account_role?: 'athlete' | 'coach';
  /**
   * The link through which the user's group coach reads this provider for
   * them (TrainingPeaks, read through the coach's own account once the user
   * confirms): the confirmed link, else the newest one awaiting the user's
   * answer. Absent when there is none.
   */
  delegation?: ProviderDelegation;
  /**
   * Where the card's past workouts stand, and how they can be brought in
   * (carnet#1386). Present on every card a current server serves; absent
   * from an older one.
   */
  history?: HistoryStatus;
}

/**
 * Where a provider card's history stands: `needed` while the grant serves and
 * nothing from before it is held, `imported` once rows a sign-in stored or an
 * imported export are held (the grant's own pushes never count), `not_applicable` for a card whose ongoing
 * source reads history itself.
 */
export type HistoryState = 'needed' | 'imported' | 'not_applicable';

/** The boxes a connect of a provider card still offers, as the server serves them. */
export interface ConnectConsents {
  /** The consent keys, in the server's order: `["garmin", "garmin_workout_transfer"]` or `["garmin"]`. */
  keys: readonly string[];
  /**
   * The boxes are about another provider's recordings that reach Dravr
   * through this card's service (Garmin's AI use at an Intervals.icu, Strava
   * or TrainingPeaks connect), so a client words them for that relay.
   */
  as_relay: boolean;
}

/** A provider card's history: where it stands and how it can be brought in. */
export interface HistoryStatus {
  state: HistoryState;
  /** The sign-in that copies the history once; `null` when not applicable. */
  sign_in_target: string | null;
  /** The export source this server offers for the provider (`GET /api/imports`), or `null`. */
  archive_source: string | null;
}

/** A group coach's link to the user's provider, as the provider card shows it. */
export interface ProviderDelegation {
  /** The link's id, which the group's link routes take. */
  connection_id: string;
  group_id: string;
  group_name: string;
  /** The coach's display name, else their email. */
  coach_display_name: string;
  /** `proposed` waits for the user's answer; `confirmed` is being read. */
  status: 'proposed' | 'confirmed';
  /**
   * The coach must reconnect their own account before the user's workouts
   * can be read again. The user has nothing to reconnect.
   */
  coach_needs_reauth: boolean;
  /**
   * Why a confirmed link reads nothing until the coach links the user again:
   * the roster athlete it names is not the user by email. `null` while it
   * reads, and for a proposal.
   */
  read_refused: DelegationReadRefusal | null;
}

/**
 * The platforms the credential login (`POST /api/providers/sciotte/login`)
 * takes as `target`: one per session-read backend, named as the athlete
 * knows the provider.
 */
export type SciotteTarget = 'strava' | 'garmin' | 'trainingpeaks' | 'coros';

/**
 * Answer of a credential sign-in step
 * (`/api/providers/sciotte/{login,select-2fa,submit-otp}`).
 */
export type SciotteLoginResponse =
  | {
      status: 'connected';
      /** Backend provider the session was stored under (e.g. `sciotte_coros`) */
      provider: string;
      /** Set when a recent stored session answered without a new login */
      short_circuit?: boolean;
    }
  | {
      status: 'two_factor_choice';
      /** The verification methods the provider offers, in its own order */
      options: Array<{ id: string; label: string }>;
    }
  | {
      status: 'otp_required';
      /**
       * `code_rejected` when this answers a code the provider refused or did
       * not take as complete: the same sign-in takes another code. Absent
       * when the provider asks for the first code.
       */
      reason?: 'code_rejected';
    }
  | {
      status: 'number_match';
      /** The number to tap on the athlete's phone */
      number: string;
    }
  | {
      status: 'failed';
      /** The provider's own refusal, in English; clients word their own message */
      error: string;
    }
  | {
      /**
       * The provider stopped the sign-in at a robot check, and the browser it
       * runs in is parked for the athlete to answer it (ADR-034). Only a login
       * that named its window's `attempt_id` gets this answer.
       */
      status: 'takeover_required';
      /** Backend provider the sign-in is for (e.g. `sciotte_garmin`) */
      provider: string;
      /**
       * The web app's takeover page, `/sign-in-check#token=…`: the takeover
       * token rides in the fragment, read with the token-link parser. It
       * opens only for the account signing in: in a browser, its web session.
       */
      takeover_url: string;
      /**
       * A `Set-Cookie` value the iOS app puts in the web view it opens
       * `takeover_url` in, which holds no web session. Absent from a hosted
       * page's sign-in; a browser has no use for it.
       */
      takeover_cookie?: string;
    };

/**
 * One input message a takeover viewer sends on
 * `/ws/providers/sciotte/takeover`, as JSON text. Mirrors the service's
 * `wire::TakeoverInput`; anything else is dropped by the server. Coordinates
 * are the frame's own pixels, which are the page viewport's CSS pixels.
 */
export type SciotteTakeoverInput =
  | { type: 'pointer'; action: 'down' | 'up' | 'move'; x: number; y: number }
  | { type: 'wheel'; x: number; y: number; dx: number; dy: number }
  | { type: 'key'; action: 'down' | 'up'; key: SciotteTakeoverKey }
  /** Typed or pasted text, at most 1024 UTF-8 bytes (`SCIOTTE_TAKEOVER_MAX_TEXT_BYTES`). */
  | { type: 'text'; text: string }
  /** The viewer's area in whole CSS pixels; the server clamps it to 320–1920 × 480–1920. */
  | { type: 'resize'; width: number; height: number };

/** The non-printing keys a takeover forwards; printable text goes as `text`. */
export type SciotteTakeoverKey =
  | 'Backspace'
  | 'Tab'
  | 'Enter'
  | 'Escape'
  | 'Delete'
  | 'ArrowLeft'
  | 'ArrowUp'
  | 'ArrowRight'
  | 'ArrowDown';

/**
 * The step answer a takeover ends with: what `POST
 * /api/providers/sciotte/login` would have answered, with its HTTP status. A
 * status below 400 carries a {@link SciotteLoginResponse}; any other carries
 * the platform's error body (`details.reason`, e.g. `takeover_ended`), or
 * `null` when there was none to read.
 */
export interface SciotteTakeoverOutcome {
  type: 'outcome';
  status_code: number;
  body: unknown;
}

/**
 * One JSON text event a takeover sends. Frames are not events: each is a
 * binary message holding one JPEG of the page. Mirrors the service's
 * `wire::TakeoverEvent`; the outcome is always the last, then the socket
 * closes.
 */
export type SciotteTakeoverEvent =
  /** The page streams and takes input; its viewport, which is the frames' size. */
  | { type: 'status'; state: 'ready'; width: number; height: number }
  /** The page tried to open a window, which a takeover never follows. */
  | { type: 'popup_refused' }
  /** The page left the provider's sign-in and was sent back to it. */
  | { type: 'navigation_reset' }
  | SciotteTakeoverOutcome;

/**
 * What the `/sign-in-check` page posts, as JSON, to the iOS app that loaded it
 * in a web view, through the `dravrSignInCheck` script message handler
 * (`window.webkit.messageHandlers.dravrSignInCheck.postMessage`): the sign-in
 * connected, or the robot check is over without connecting. `closed` carries
 * the step answer the takeover ended with, when one arrived, so the app reads
 * it as it reads the same answer to the credential step (`otp_required`
 * continues the same sign-in). `connected` is the end of the connect: no
 * authorization follows a sign-in. dravr-ios reads it as `TakeoverEnd`.
 */
export type SignInCheckAppMessage =
  | { type: 'connected' }
  | { type: 'closed'; outcome?: SciotteTakeoverOutcome };

/**
 * Answer of `POST /api/providers/sciotte/cancel`: whether the cancel ended a
 * running step or released a parked flow. `false` also when there was
 * nothing to cancel, or the service could not be reached: a cancel is best
 * effort.
 */
export interface SciotteCancelResponse {
  cancelled: boolean;
}

/**
 * How one provider is signed in to from the athlete's own browser (the Dravr
 * extension or the app's WebView), as `GET /api/providers/browser-signin`
 * serves it from the session-read service: the page to open, the URLs that
 * say the athlete is signed in, and the domain of the session's cookies
 * (carnet#1617).
 */
export interface BrowserSignin {
  /** The service's provider name: `garmin`, `strava`, `trainingpeaks`, `coros` */
  provider: string;
  login_url: string;
  success_patterns: string[];
  cookie_domain: string;
  /**
   * The cookie only a sign-in the athlete asked to be remembered carries
   * (Garmin's `CASRMC`). A hand-over without it is refused; absent where the
   * provider's sessions need none.
   */
  remember_cookie?: string;
}

/**
 * Where each browser adds the Dravr sign-in extension, as the server serves
 * them (its one constant): Chrome's Web Store listing, Firefox's
 * addons.mozilla.org listing, and Edge's, which is the Chrome Web Store
 * listing until an Edge Add-ons listing exists (Edge installs from it).
 */
export interface ExtensionStoreUrls {
  chrome: string;
  firefox: string;
  edge: string;
}

/** Answer of `GET /api/providers/browser-signin`. */
export interface BrowserSigninCatalog {
  providers: BrowserSignin[];
  /**
   * The extension's store pages, which a failed sign-in links to where the
   * extension is not installed. Absent from a server older than that step,
   * which then offers no store link.
   */
  extension_store_urls?: ExtensionStoreUrls;
}

/**
 * One cookie the athlete's browser read after signing in, as
 * `POST /api/providers/browser-signin/{target}` takes it.
 */
export interface BrowserSigninCookie {
  name: string;
  value: string;
  domain: string;
  path: string;
  secure: boolean;
  http_only: boolean;
  /** Seconds since the Unix epoch; absent for a session cookie. */
  expires?: number;
}

/** Response from /api/providers endpoint */
export interface ProvidersStatusResponse {
  providers: ExtendedProviderStatus[];
}

/**
 * `GET /api/providers/{provider}/ai-consent`: the account's answer to one
 * consent to AI use, a provider's or a consent class's (`sensitive_t2`).
 * `ai_consent` is `true` while given in the current version, `false` while
 * not, `null` for a key that asks no such consent of this account.
 */
export interface AiConsentStateResponse {
  provider: string;
  ai_consent: boolean | null;
}

/**
 * `GET` and `POST /api/consents/agent-prompt`: the one-time question asking
 * the athlete to let Dravr's own agent read its memory and their notes
 * (`sensitive_t3`, `memory`) and their health records (`sensitive_t2`,
 * `medical`). `due` while not yet answered and one of them is not given
 * (carnet#1544).
 */
export interface AgentConsentPromptState {
  due: boolean;
  memory: boolean;
  medical: boolean;
}

/**
 * The athlete's answer: give each ticked consent (one left unticked is not
 * withdrawn), or dismiss, which gives neither. Either way it is not asked
 * again.
 */
export type AgentConsentPromptAnswer = { memory: boolean; medical: boolean } | { dismissed: true };

/** OAuth app credentials (user-provided) */
export interface OAuthApp {
  provider: string;
  client_id: string;
  /**
   * The redirect URL registered in the provider app: the server's callback,
   * which every authorization under the app presents.
   */
  redirect_uri: string;
  created_at: string;
}

/**
 * OAuth app credentials with secret (only for registration). The redirect is
 * not the client's to name: the server registers its own callback
 * (`ExtendedProviderStatus.oauth_callback_url`).
 */
export interface OAuthAppCredentials {
  provider: string;
  client_id: string;
  client_secret: string;
}

/** Known OAuth providers */
export interface OAuthProvider {
  id: string;
  name: string;
  color: string;
}

/**
 * A connected MCP OAuth app — an external MCP client (e.g. Claude Desktop) the
 * user approved on the OAuth consent screen. Surfaced in the "Connected apps"
 * settings section; revoking one forces that client to re-consent on its next
 * authorization. Mirrors the server's `GrantView` in `routes/oauth_grants.rs`.
 */
export interface OAuthGrant {
  /** Grant id — pass to the revoke endpoint. */
  id: string;
  /** OAuth client the user approved. */
  client_id: string;
  /** The name the client registered, which it chose for itself; show it with `client_host`. */
  client_name: string | null;
  /** Where the client is: its metadata document's host, else where it receives its code. */
  client_host: string | null;
  /** Scope the grant covers (space-delimited). */
  scope: string;
  /** When the grant was made (RFC 3339). */
  granted_at: string;
  /**
   * The preset a detailed grant was approved for (`training_coach`, `sleep_coach`); `null` for a plain
   * grant, which reaches what it always did. A preset this client does not know yet is shown unlabelled.
   */
  preset: string | null;
  /** The highest sensitivity tier a detailed grant reads; `null` for a plain grant. */
  max_tier: 'T0' | 'T1' | 'T2' | 'T3' | null;
  /** When the grant stops admitting a token (RFC 3339); `null` never expires. A past value is an expired grant. */
  expires_at: string | null;
  /**
   * The grant's live one-off T2 question (a step-up child): listed under its app and revocable on its
   * own, by its own id; `null` when it has none. Absent from a server that predates it.
   */
  step_up?: OAuthGrantStepUp | null;
  /**
   * Whether the app may propose records for the athlete to review: an agent-write grant, or one
   * holding a live write child. Absent from a server that predates it.
   */
  agent_write?: boolean;
}

/** A connected app's live one-off T2 question, approved after a fresh sign-in on Dravr's page. */
export interface OAuthGrantStepUp {
  /** The child grant's id — pass to the revoke endpoint to end it alone. */
  id: string;
  /** When it ends (RFC 3339). */
  expires_at: string | null;
  /**
   * How the app satisfied Host Profile T2: its published metadata (`declared_cimd`), only its own
   * requests (`declared_request`), or Dravr's assessment. Absent from a server that predates it.
   */
  host_profile_basis?: OAuthHostProfileBasis;
  /** The streams the athlete left ticked on the step-up screen (`labs.summary`): all it reads. Absent from a server that predates it. */
  streams?: string[];
}

/** How an app satisfied Host Profile T2 for a one-off question (owl §6.2). */
export type OAuthHostProfileBasis = 'declared_cimd' | 'declared_request' | 'assessed';

/**
 * One of the athlete's standing policies (`GET /api/me/oauth-standing-policies`):
 * "Always allow this app this preset". While it stands, the preset grant it
 * names is renewed without the consent screen; removing it stops the renewals
 * and leaves the grants it renewed as they are.
 */
export interface OAuthStandingPolicy {
  /** Policy id — pass to the remove endpoint. Every grant it renewed cites it. */
  id: string;
  /** The client it always allows. */
  client_id: string;
  /** The name the client registered, which it chose for itself; show it with `client_host`. */
  client_name: string | null;
  /** Where the client is, as Connected apps shows it. */
  client_host: string | null;
  /** The preset it renews (`training_coach`, `sleep_coach`). */
  preset: string;
  /** When the athlete ticked the box (RFC 3339). */
  created_at: string;
}

/**
 * What happened to a grant: given (or re-consented to), ended early, reached its expiry, used by the one
 * call a single-use grant allows (`consume`), or approved as a one-off question after a fresh sign-in
 * (`step_up`).
 */
export type OAuthGrantEventKind = 'issue' | 'revoke' | 'expire' | 'consume' | 'step_up';

/** Who caused a grant event: the athlete, the client (RFC 7009, its owner deleting it), or Dravr itself (a standing policy, a sweep). */
export type OAuthGrantActor = 'user' | 'client' | 'auto';

/**
 * One signed receipt of a consent grant's event (`GET /api/me/oauth-grant-receipts`,
 * `GET /api/me/oauth-grants/{id}/receipts`), newest first. A grant deleted with
 * its client keeps its receipts.
 */
export interface OAuthGrantReceipt {
  /** The receipt's id (`receipt_id` in its payload). */
  id: string;
  /** The grant it is about. */
  client_grant_id: string;
  event: OAuthGrantEventKind;
  actor: OAuthGrantActor;
  /** When it happened (RFC 3339). */
  at: string;
  /** The receipt payload, as signed. */
  payload: Record<string, unknown>;
  /**
   * The name the receipt's client registered, read when listed, so a revoked
   * app's history still names it; `null` when it registered none or is deleted.
   * Not part of what was signed.
   */
  client_name?: string | null;
  /** Hex SHA-256 of the stored payload bytes: the athlete's record_log entry names it. */
  payload_sha256: string;
  /** The compact JWS over the payload; `null` until it is signed. */
  jws: string | null;
  /** When its record_log entry was appended (RFC 3339); `null` until then. */
  logged_at: string | null;
}

/** A page of receipts: the server holds `limit` to 1..100 (50 when absent). */
export interface OAuthGrantReceiptPage {
  limit?: number;
  offset?: number;
}

// ========== MCP TOKEN TYPES ==========

/** An MCP token for API access */
export interface McpToken {
  id: string;
  name: string;
  token_prefix: string;
  /** Only returned once on creation */
  token_value?: string;
  expires_at: string | null;
  last_used_at: string | null;
  usage_count: number;
  is_revoked: boolean;
  created_at: string;
}

// ========== USER MANAGEMENT TYPES ==========

/** Response for user management operations (approve, suspend) */
export interface UserManagementResponse {
  success: boolean;
  message: string;
  data?: {
    user: Pick<AdminUser, 'id' | 'email' | 'user_status'>;
    reason: string;
  };
}

/** Request to approve a user */
export interface ApproveUserRequest {
  reason?: string;
}

/** Request to suspend a user */
export interface SuspendUserRequest {
  reason?: string;
}
