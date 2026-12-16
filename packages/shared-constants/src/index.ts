// ABOUTME: Main entry point for @pierre/shared-constants package
// ABOUTME: Re-exports all shared constants for convenient importing

// Onboarding step registry (pure decision logic shared by web + mobile)
export * from './onboarding';
export * from './brands';

// The chat-app offer outside the wizard (Getting started row, group card)
export { CHAT_APP_OFFER_STEP_ID, chatAppOfferAnswered, offeredChatApp } from './chat-app';

// The team-issued coach-seat invitation's settled steps on the progress bar
export { settledByInviteLine, settledByInviteSegments } from './coach-invite';

// The group invite link: the link a code is shared as, and the code its path names
export { groupInviteCodeFromPath, groupInviteLink } from './invite-link';

// Agent tuning bounds (mirrors the server-side range checks)
export {
  MIN_MAX_TOOL_ITERATIONS,
  MAX_MAX_TOOL_ITERATIONS,
  DEFAULT_MAX_TOOL_ITERATIONS,
  COACH_CATEGORY_LABEL_KEY,
  coachCategoryLabelKey,
  coachCategoryPillar,
  COACH_TOOL_TAG,
  isCoachFacing,
  groupAgentChoices,
  defaultGroupAgent,
} from './coaches';
export type { CategoryPillar } from './coaches';

// Design system (Boreal Editorial colors, typography, spacing, effects)
export {
  BOREAL_LIGHT,
  BOREAL_DARK,
  BOREAL,
  PIERRE_COLORS,
  PILLAR_COLORS,
  PRIMARY_PALETTE,
  SURFACE_HIERARCHY,
  BACKGROUND_COLORS,
  TEXT_COLORS,
  BORDER_COLORS,
  BORDER_INK,
  ghostBorder,
  PRIMARY_HOVER,
  SEMANTIC_COLORS,
  SEMANTIC_COLORS_DARK,
  CONTAINER_INKS,
  CONTAINER_INKS_DARK,
  PROVIDER_COLORS,
  PROVIDER_GLYPH_INK,
  providerGlyphInk,
  GRADIENT_COLORS,
  AMBIENT_SHADOW,
  BUTTON_GLOW,
  TYPOGRAPHY,
  BRAND_TRACKING,
  SPACING,
  BORDER_RADIUS,
  FONT_WEIGHT,
  DESIGN_SYSTEM,
} from './design-system';

export type { DesignSystem, BorealTokens, ColorScheme, ProviderGlyphInk } from './design-system';

// Notification constants (category metadata, time formatting)
export {
  NOTIFICATION_CATEGORY_COLORS,
  NOTIFICATION_CATEGORY_META,
  NOTIFICATION_CATEGORIES,
  NOTIFICATION_CATEGORY_BLURB_KEYS,
  NOTIFICATION_MAX_PER_DAY_CHOICES,
  NOTIFICATION_QUIET_HOUR_VALUES,
  defaultNotificationPreference,
  localTimezone,
  notificationCapLabel,
  displayNotificationCategory,
  mergeNotificationPreferences,
  notificationPreferenceUpdate,
  formatNotificationTime,
  formatCollapsedCount,
  isNotificationCategoryOffered,
} from './notifications';

export type { NotificationCategoryColors, NotificationCategoryMeta } from './notifications';

// Slash-command palette matching (one rule for both composers), and the
// command drafts every client affordance hands to the composer
export {
  COMMAND_PREFIX,
  COMMAND_DRAFTS,
  SLASH_HINT_KEY,
  isCommandDraft,
  matchCommands,
  commandDraftFor,
  COMMAND_DOMAIN_LABEL_KEY,
  commandDomainLabelKey,
} from './commands';

// @handle mention grammar (one rule for both composers, mirroring the server scanner)
export {
  MENTION_PREFIX,
  mentionDraftAt,
  matchMentionCoaches,
  insertMention,
} from './mentions';
export type { MentionDraft, MentionCandidate } from './mentions';

// User-facing surface registry (what the web app offers, and at which route)
export { USER_SURFACES, surfaceById, webNavLabels } from './surfaces';
export type { UserSurface } from './surfaces';

// Settings menu grouping (which panes, in what order, holding what)
export {
  SETTINGS_PANES,
  ADMIN_HIDDEN_PANES,
  settingsPane,
  settingsPaneSections,
  settingsPaneWebRoute,
  HELP_URL,
  LEGAL_URL,
  ANALYTICS_POLICY_URL,
  productUpdatesPolicyUrl,
  SITE_URL,
  APP_VERSION,
} from './surfaces';
export type { SettingsPane, SettingsPaneId, SettingsSectionId } from './surfaces';

// What's new: how a post is read on screen (carnet#2016)
export {
  WHATS_NEW_SURFACE_LABEL_KEY,
  PRODUCT_UPDATES_FREQUENCY_CHOICES,
  WHATS_NEW_PAGE_SIZE,
  whatsNewWeekNumber,
  whatsNewWeekDays,
  whatsNewSections,
  whatsNewCtaRoute,
} from './whats-new';
export type { WhatsNewSections } from './whats-new';

// Generated from the server's own capability table: what each chat surface
// renders, and the notification screen vocabulary. Never hand-edited —
// regenerate with `bun run generate` from this package.
export {
  REPLY_BLOCK_KINDS,
  SURFACE_CAPABILITY_IDS,
  SURFACE_CAPABILITIES,
  NOTIFICATION_SCREEN_SURFACES,
} from './surface-capabilities.generated';
export type {
  ReplyBlockKind,
  SurfaceCapabilities,
  SurfaceCapabilityId,
  NotificationScreen,
} from './surface-capabilities.generated';

// Notification → destination, resolved once for every surface.
export {
  WEB_DATA_ACCESS_SUBVIEW,
  WEB_THREAD_INFO_SUBVIEW,
  resolveNotificationDestination,
  webNotificationRoute,
} from './notification-routing';
export type { NotificationDestination } from './notification-routing';

// Memory fact kinds (the server's FactKind wire values and their label keys)
export { MEMORY_KIND_LABEL_KEY, memoryFactCountLabel } from './memory';

// Billing vocabulary both plan pages print (tier names, plan rows, quota
// counters and provider statuses as corpus keys, and the subscription statuses
// that ask the athlete to fix their payment)
export {
  PLAN_TIER_LABEL_KEY,
  planTierLabelKey,
  PLAN_LIMIT_ROWS,
  PLAN_PER_MONTH_KEY,
  PLAN_UNLIMITED_KEY,
  PLAN_CUSTOM_PRICE_KEY,
  quotaCounterLabelKey,
  subscriptionStatusLabelKey,
  invoiceStatusLabelKey,
  billingLabel,
  PAYMENT_PROBLEM_STATUSES,
  hasPaymentProblem,
  isLiveSubscription,
  portalSwitches,
  PORTAL_SWITCHABLE_TIERS,
} from './billing';

// Provider capability scopes (the wire slugs a provider card lists, and the
// catalogue key naming each one)
export {
  AGENT_CONSENT_PROMPT_KEYS,
  AI_CONSENT_KEYS,
  GARMIN_AI_CONSENT,
  GARMIN_CONSENT_KEYS,
  GARMIN_PRIVACY_URL,
  GARMIN_RELAY_CONSENT_KEYS,
  GARMIN_WORKOUT_TRANSFER_CONSENT,
  HISTORY_ACTION_KEYS,
  HISTORY_LINE_KEYS,
  PROVIDER_NOTICES,
  PROVIDER_SCOPES,
  PROVIDER_SCOPE_LABEL_KEY,
  SCIOTTE_CODE_REJECTED,
  SCIOTTE_NUMBER_MATCH_REPOLL_MS,
  SCIOTTE_RESUME_WINDOW_MS,
  SCIOTTE_STEP_IN_PROGRESS,
  SCIOTTE_ANOTHER_WAY_OPTION,
  SCIOTTE_PHONE_PROMPT_OPTION,
  SCIOTTE_LOGIN_CHALLENGE,
  SCIOTTE_LOGIN_FLOW_EXPIRED,
  SCIOTTE_LOGIN_PRESETS,
  SCIOTTE_SIGN_IN_NOT_REMEMBERED,
  SCIOTTE_TAKEOVER_ENDED,
  SCIOTTE_TAKEOVER_MAX_TEXT_BYTES,
  SENSITIVE_CONSENT_KEYS,
  SENSITIVE_T2_CONSENT,
  SENSITIVE_T3_CONSENT,
  TRANSFER_CONSENT_KEYS,
  aiConsentCards,
  aiConsentRelayNames,
  cardHistoryState,
  connectConsentBoxes,
  connectConsentCopy,
  intervalsConnectPath,
  intervalsKeyReplacesAuthorization,
  loginIdentifierField,
  noticeRequired,
  providerCardName,
  providerScopeLabelKey,
  sciotteTargetForBackend,
  syncAuthorizationOwed,
  transferConsentCards,
} from './providers';
export type {
  AiConsentCard,
  ConnectConsent,
  ConnectConsentCopy,
  IntervalsConnectCard,
  IntervalsConnectPath,
  LoginIdentifier,
  LoginIdentifierField,
  NamedProviderCard,
  ProviderNoticeKeys,
  ProviderScope,
  SciotteLoginPreset,
  TransferConsentCard,
} from './providers';

// What a provider card offers — its connect or reconnect, the sign-in its
// history needs, where a refused grant goes, and what a failed sign-in moves
// on to: the sign-in extension's step, then the OAuth
export {
  CALENDAR_SOURCE_PROVIDER_PREFIX,
  OAUTH_NO_SEAT,
  cardForSlug,
  cardStatus,
  connectPlan,
  credentialFallbackOnRefusal,
  dravrAppConnectLink,
  dravrAppDevice,
  oauthFallbackTarget,
  refusalReturnsToCard,
  signInExtensionStep,
  signinExtensionBrowser,
} from './connect-plan';
export type { CardStatus, ConnectPlanCard, SignInExtensionStep, SigninExtensionBrowser } from './connect-plan';

// React Query keys (for consistent cache key management)
export { QUERY_KEYS } from './query-keys';
export type { QueryKeys } from './query-keys';

// The focus/idle contract the web app obeys — when a client may talk to the
// server, and when it must stop because nobody is driving it.
export {
  IDLE_STOP_AFTER_MS,
  PROVIDER_LINK_POLL_INTERVAL_MS,
  CHANNEL_LINK_POLL_INTERVAL_MS,
  HOME_STALE_REFETCH_DELAYS_MS,
  HOME_ROUTE_UNAVAILABLE_RECHECK_DELAYS_MS,
  HOME_ROUTE_PENDING_BACKOFF_MS,
  HOME_ROUTE_PENDING_SLACK_MS,
  QUERY_FOCUS_POLICY,
  IdleWatch,
} from './query-policy';
export type { IdleWatchOptions } from './query-policy';

// The send path's side of that contract: the abort signal an open turn rides,
// and the registered watch it holds active and asks whether the athlete left.
export {
  idleSignal,
  idleAbort,
  resetIdleAbort,
  registerIdleWatch,
  holdIdleWhileBusy,
  trackAbsence,
} from './idle-signal';

// Claim-verdict vocabulary: the status, evidence and category words both chat surfaces
// print, as corpus keys resolved with the client's own t()
export {
  VERDICT_STATUS_LABEL_KEY,
  EVIDENCE_STRENGTH_LABEL_KEY,
  VERDICT_CATEGORY_LABEL_KEY,
  VERDICT_CATEGORY_OTHER_KEY,
  verdictCategoryLabelKey,
  VERDICT_COUNT_LABEL_KEY,
  VERDICT_CHIP_SEPARATOR,
  VERDICT_SPOKEN_SEPARATOR,
  verdictChipLabel,
} from './verdicts';

// The human coach's reply review: page size, text limits, flag reasons and the week line,
// read by the web Replies page
export {
  COACH_REPLIES_PAGE_SIZE,
  MAX_FLAG_NOTE_CHARS,
  MAX_CORRECTION_CHARS,
  REPLY_FLAG_REASON_LABEL_KEY,
  REPLY_FLAG_REASONS,
  coachReviewWeekSummary,
} from './coach-review';

// Group health flags and the weekly report: the server sends evidence and
// stats, and the web app phrases them through these keys with its own t()
export {
  HEALTH_FLAG_DETAIL_KEY,
  WEEKLY_REPORT_KEY,
  signedWhole,
  oneDecimal,
  healthFlagDetail,
  healthFlagConcern,
  freshMemberLine,
  analyticsScopeLine,
  weeklyReportSummary,
  weeklyReportRecommendations,
  weeklyVolume,
  weeklyVolumeFigure,
  DIGEST_MODES,
  DIGEST_MODE_ORDER,
  canManageGroup,
} from './groups';

// Coaching-platform link vocabulary: each refusal the group's link routes
// send and each consent a member gives their coach, as corpus keys resolved
// with the client's own t(), and the platform name those keys carry
export {
  coachPlatformName,
  DELEGATION_REFUSAL_KEY,
  DELEGATION_ACTION_FAILED_KEY,
  DELEGATION_CONNECTION_REFUSALS,
  isDelegationRefusal,
  delegationRefusalKey,
  coachDelegationRefusalKey,
  DELEGATION_CONSENT_KEYS,
  consentPlatformName,
  WELLNESS_WIDENED_NOTICE_KEYS,
  DELEGATION_CONSENTS_NONE_KEY,
  WELLNESS_READ_SKIP_KEYS,
  offeredConsents,
  consentStateKeys,
  consentNoteKey,
  confirmConsents,
  DELEGATION_REVOKE_CONFIRM_KEYS,
  consentChangeConfirm,
  COACH_CONSENTS_KEYS,
  SENSITIVE_T2_FLAG_KEYS,
  SENSITIVE_WINDOW_DAYS,
} from './delegation';
export type { DelegationConsent, ConsentChangeConfirmKeys } from './delegation';
export {
  COACH_ASSISTANT_NOTICE_KEYS,
  COACH_READ_LOG_ALL_KEYS,
  COACH_READ_LOG_KEYS,
  MISSED_SESSION_NOTICE_KEYS,
  ROUTINE_DETECTION_NOTICE_KEYS,
  coachReadClassKey,
  coachReadSourceKey,
} from './coach-reads';

// The athlete's "Who read your data" card: its words, credential labels, the coach's day counts (carnet#1543)
export {
  ACCESS_FEED_ALL_KEYS,
  ACCESS_FEED_API_KEY_DAY_REQUESTS_KEYS,
  ACCESS_FEED_COACH_KEYS,
  ACCESS_FEED_DAY_READS_KEYS,
  ACCESS_FEED_DAY_VIEWS_KEYS,
  ACCESS_FEED_KEYS,
  ACCESS_FEED_PEER_DAY_READS_KEYS,
  ACCESS_FEED_PEER_DAY_VIEWS_KEYS,
  accessFeedCredentialKey,
} from './access-feed';

// The map layers both route cards draw over, and the ink the track is drawn in
export {
  BASEMAP_STYLE,
  DEFAULT_MAP_LAYER,
  MAP_LAYERS,
  ROUTE_INK,
  localizedLabel,
  mapLayerStyle,
} from './route-map';
export type {
  MapLayer,
  MapLayerLabelKey,
  RasterMapLayer,
  RasterStyle,
  StyleMapLayer,
} from './route-map';

// The line Garmin's brand guidelines owe a figure derived from Garmin-sourced data
export {
  GARMIN_CONNECT_TILE_WEB_PATH,
  connectCardName,
  garminContributionLine,
  isGarminConnectCard,
} from './garmin-attribution';

// The Home training status: form band names, the form line, load ratio and recovery days
export {
  FORM_BAND_DETAIL_KEY,
  FORM_BAND_LABEL_KEY,
  TRAINING_STATUS_KEY,
  formLine,
  loadRatioLine,
  recoveryLine,
  trendDayLine,
  trendLabelLine,
  trendSpanDays,
} from './training-status';

// The Home weekly volume: the card's keys, the activity count, the trend's label
export {
  ALL_SPORTS,
  TRAINING_VOLUME_KEY,
  activitiesLine,
  volumeChartLabel,
  weekMinutesSeconds,
} from './training-volume';

// Settings › Physiology: each anchor's label, each sport family's heading, each confidence (carnet#1516),
// the form that sets one, and the coach's view of one athlete's (carnet#1561)
export {
  ANCHOR_CONFIDENCE_LABEL_KEY,
  ANCHOR_KIND_LABEL_KEY,
  COACH_PHYSIOLOGY_KEY,
  PHYSIOLOGY_ANCHOR_LABEL_KEY,
  PHYSIOLOGY_EDIT_KEY,
  PHYSIOLOGY_KEY,
  PHYSIOLOGY_METHOD_MAX_CHARS,
  SPORT_FAMILY_LABEL_KEY,
} from './physiology';

// What every unread and notification badge prints for a count
export { badgeLabel } from './badge';

// The athlete's own API keys and MCP tokens: the window each key's usage line
// counts over, and the consent shown where each is created
export { API_KEY_USAGE_WINDOW_DAYS, CREDENTIAL_CONSENT_KEYS } from './api-keys';

// The catalogue key naming each account role (Account pane, sidebar badge)
export { ACCOUNT_ROLE_LABEL_KEY } from './roles';

// Singular or plural catalogue key for a count, per locale (no Intl.PluralRules)
export { countKey } from '@pierre/chat-utils';
export type { CountKeys } from '@pierre/chat-utils';

// The singular and plural keys of every count the clients print
export {
  A2A_TOTAL_APPS_KEYS,
  ACTIVE_TOKEN_COUNT_KEYS,
  API_KEY_REQUESTS_KEYS,
  CLAIM_VERDICT_SUMMARY_KEYS,
  CLAIM_VERDICT_SUMMARY_STATUS_ONLY_KEYS,
  COLLAPSED_SIMILAR_KEYS,
  FEEDBACK_ACCOUNT_MENU_UNREAD_KEYS,
  GEAR_ACTIVITY_COUNT_KEYS,
  IMPORT_COMPLETED_KEYS,
  IMPORT_DELETE_CONFIRM_ACTION_KEYS,
  IMPORT_DELETE_CONFIRM_BODY_KEYS,
  IMPORT_HISTORY_LINE_KEYS,
  IMPORT_HISTORY_ON_CARD_KEYS,
  IMPORT_STOPPED_KEYS,
  INSTALL_COUNT_KEYS,
  INVITE_EXPIRY_DAY_KEYS,
  INVITE_USE_LIMIT_KEYS,
  MEMORY_FACT_COUNT_KEYS,
  NOTIFICATIONS_BELL_UNREAD_KEYS,
  NOTIFICATIONS_UNREAD_KEYS,
  PER_DAY_KEYS,
  PLAN_DAY_STEPS_KEYS,
  PLAN_HARD_PER_WEEK_KEYS,
  PLAN_MORE_WEEKS_KEYS,
  PROVIDERS_CONNECTED_KEYS,
  UNREAD_COUNT_ARIA_KEYS,
  WEEK_ACTIVITY_COUNT_KEYS,
  WEEK_CORRECTED_KEYS,
  WEEK_FLAGGED_KEYS,
} from './count-keys';

// The chat header's fallback line when there is no group and no handle to name:
// which providers the coach can see, or that none are connected.
export { providerStatusLine } from './provider-status';
export type { ProviderStatusRow } from './provider-status';

// Coach Home: what the roster endpoint's actions, sources, season states and phases are called, and its counts
export {
  COACH_ACTION_LABEL_KEY,
  COACH_AGENT_ALL_VERIFIED_KEYS,
  COACH_AGENT_COUNT_KEYS,
  COACH_BRIEF_REASON_LABEL_KEY,
  COACH_DAY_UNIT_KEYS,
  COACH_EVIDENCE_SOURCE_LABEL_KEY,
  COACH_MORNING_UNIT_KEYS,
  COACH_OPTIONAL_DAYS_KEYS,
  COACH_ORDINAL_TITLE_PARAM,
  COACH_PHASE_LABEL_KEY,
  COACH_PLURAL_LINE_PARAM,
  COACH_SCOPE_KEYS,
  COACH_SEASON_STATE_KEY,
  COACH_UNVERIFIED_KEYS,
} from './coach-home';

// The coach seat: who may ask for coach access from a group, where the request stands, what the
// onboarding seat step says (server state only), and its words
export {
  COACH_ACCESS_WAIT_POLL_MS,
  COACH_SEAT_CHECK_POLL_MS,
  COACH_SEAT_CHECK_WINDOW_MS,
  COACH_SEAT_KEYS,
  COACH_SEAT_SUBTITLE_KEY,
  canRequestCoachAccess,
  canRequestCoachAccessWithoutGroup,
  coachSeatDeclineReason,
  coachSeatListLine,
  coachSeatMoment,
  coachSeatState,
  coachSeatStepState,
} from './coach-seat';
export type {
  CoachSeatInputs,
  CoachSeatListLine,
  CoachSeatProvider,
  CoachSeatState,
  CoachSeatStepState,
} from './coach-seat';
// The pending coach's Home: who lands on it, whether they train too, and its words (carnet#1529)
export { COACH_SETUP_KEYS, coachTrainsToo, landsOnPendingCoachHome } from './coach-setup';

// The one WCAG contrast calculator (generators and the web tone tests).
export { GRAPHIC_FLOOR, TEXT_FLOOR, contrast, contrastHex, hexToRgb, luminanceHex, over } from './wcag';
export type { Rgb } from './wcag';
