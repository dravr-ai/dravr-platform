// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Main entry point for @pierre/api-client shared package
// ABOUTME: Exports API factories, domain APIs, and platform adapters

// Re-export types
export type {
  PlatformAdapter,
  AuthStorage,
  AuthFailureHandler,
  HttpClientConfig,
  ApiClientOptions,
  ApiMetadata,
  CursorPaginatedResponse,
  OffsetPaginatedResponse,
} from './types/platform';

// Re-export core
export { createApiClient, createAxiosClient } from './core/client';
export type { ApiClient } from './core/client';
export { ENDPOINTS } from './core/endpoints';
export type { EndpointKeys } from './core/endpoints';

// Re-export domain API factories
export { createAuthApi, readSignInCallback } from './domains/auth';
export type {
  AuthApi,
  RegisterCredentials,
  SignInRequest,
  SignInCallback,
  CompleteSignIn,
  RegistrationSignIn,
  RegistrationSignInRequest,
} from './domains/auth';
export { base64UrlEncode } from './core/pkce';
export type { PkceCrypto } from './core/pkce';

export { createChatApi, replySceneBlocks } from './domains/chat';
export type {
  ChatApi,
  Conversation,
  Message,
  ConversationsResponse,
  MessagesResponse,
  MessageWindow,
  TurnEnvelope,
  SendTurnOptions,
  ChatMessageAction,
  CreateConversationOptions,
  OpenTopicOptions,
  OpenTopicResponse,
  UseCaseStarter,
} from './domains/chat';
// The turn envelope's own shapes live in @pierre/shared-types, where the web
// reads them from one declaration; re-exported here so a client that
// already imports the chat API does not need a second import path.
export type {
  AssistantTurn,
  ReplyBlock,
  ReplyNotice,
  ReplyVerdictChip,
  TurnTelemetry,
  TurnProgress,
} from '@pierre/shared-types';
// Whether the transport already recovered a refusal by driving sign-in. Every
// app-wide error surface asks this before saying anything, so a permission
// message is never flashed at an athlete on their way to the login form.
export { droveReauthentication, LEGAL_ACCEPTANCE_REQUIRED_CODE } from './core/auth-challenge';
export {
  parseTurnBody,
  readEventStream,
  TurnFailedError,
  TurnIdleAbortedError,
  TurnQueuedError,
  TurnRequestError,
} from './core/turn-stream';
export type { TurnCallbacks, TurnProgressSink, SseFrame } from './core/turn-stream';
export type { ClaimVerdict, ChatVerdictsResponse } from './domains/chat';

export { createCoachesApi } from './domains/coaches';
export { createCoachRosterApi } from './domains/coachRoster';
export type { CoachRosterApi } from './domains/coachRoster';
export { createRoutinesApi } from './domains/routines';
export type { RoutinesApi } from './domains/routines';
export { createCoachRepliesApi } from './domains/coachReplies';
export type { CoachRepliesApi } from './domains/coachReplies';
export { createApiKeysApi } from './domains/apiKeys';
export type { ApiKeysApi } from './domains/apiKeys';
export type {
  AgentsApi,
  Agent,
  ListAgentsOptions,
} from './domains/coaches';

export { createOAuthApi, sciotteTakeoverSocketUrl } from './domains/oauth';
export type {
  OAuthApi,
} from './domains/oauth';

export { createStoreApi } from './domains/store';
export type { StoreApi, BrowseOptions } from './domains/store';

export { createUserApi, isSupersededDraftError } from './domains/user';
export type {
  UserApi,
  UserStats,
  SupportedLocale,
  UpdateLocaleResponse,
  McpToken,
  McpTokensResponse,
  CreateMcpTokenRequest,
  SaveLlmCredentialsRequest,
  SaveLlmCredentialsResponse,
  MemoryFactRow,
  MemoryFactListResponse,
  ApproveMemoryFactResponse,
  ForgetMemoryFactResponse,
  OnboardingStatusResponse,
} from './domains/user';

export { createMessagingApi } from './domains/messaging';
export type {
  MessagingApi,
  AvailableChannel,
  LinkInitResponse,
  ChannelLink,
} from './domains/messaging';

export { createNotificationsApi } from './domains/notifications';
export type {
  NotificationsApi,
  NotificationPreferencesResponse,
  UpdateNotificationPreferenceRequest,
  NotificationPreferenceItem,
  NotificationFeedResponse,
  UnreadCountResponse,
  MarkAllReadResponse,
  ListNotificationsParams,
} from './domains/notifications';

export {
  createFeatureFlagsApi,
  FEATURE_KEYS,
  FALLBACK_FEATURE_FLAGS,
  mergeFeatureFlags,
} from './domains/featureFlags';
export type {
  FeatureFlagsApi,
  FeatureFlagMap,
  KnownFeatureFlag,
  MeFeaturesResponse,
} from './domains/featureFlags';

export { createAthleteApi } from './domains/athlete';
export type {
  AthleteApi,
  HomeActivity,
  PhysiologyResponse,
  RecentActivitiesResponse,
  ActivityRouteResponse,
  ActivityRouteUnavailableReason,
  TrainingPlanResponse,
  TrainingStatusResponse,
  TrainingVolumeResponse,
} from './domains/athlete';

export { createOwnPlanApi } from './domains/ownPlan';
export type {
  OwnPlanApi,
  OwnPlanHistory,
  OwnPlanResponse,
  PlanThreadResponse,
  SendRequest,
  SendResponse,
  SendReviewResponse,
} from './domains/ownPlan';

export { createGearApi } from './domains/gear';
export type {
  GearApi,
  ActivityGearResponse,
  CreateGearRequest,
  GearItem,
  GearListResponse,
  UpdateGearRequest,
} from './domains/gear';

export { createImportsApi } from './domains/imports';
export { createDataExportApi } from './domains/dataExport';
export type { DataExportApi, OriginalsBundle } from './domains/dataExport';
export { createAccessFeedApi } from './domains/accessFeed';
export type { AccessFeedApi } from './domains/accessFeed';
// Not built by createPierreApi: the web entry bundle has a gzip budget and only its lazy
// settings screen uses it, so the web app builds it over its own client
// (frontend/src/services/api/healthRecords.ts).
export { createHealthRecordsApi, LAB_DOCUMENT_UPLOAD_TIMEOUT_MS } from './domains/healthRecords';
export type { HealthRecordsApi, HealthRecordsWindow } from './domains/healthRecords';
// Not built by createPierreApi either: only the web's lazy proposals screen reaches it
// (frontend/src/services/api/agentProposals.ts).
export { createAgentProposalsApi } from './domains/agentProposals';
export type { AgentProposalsApi } from './domains/agentProposals';
// Not built by createPierreApi either: only the web's lazy Connected apps screen reaches it
// (frontend/src/services/api/stepUps.ts).
export { createStepUpsApi } from './domains/stepUps';
export type { StepUpsApi } from './domains/stepUps';
export { createDataAccessRequestsApi } from './domains/dataAccessRequests';
export type { DataAccessRequestsApi } from './domains/dataAccessRequests';
export { uploadExport } from './core/exportUpload';
export type { ExportUploadOptions } from './core/exportUpload';
export {
  ExportUploadError,
  UPLOAD_CHUNK_BYTES,
  UPLOAD_MAX_STALLED_ATTEMPTS,
  committedLength,
  uploadToSession,
} from './core/resumableUpload';
export type { SessionUploadOptions, UploadBytes, UploadFailure } from './core/resumableUpload';
export type {
  ImportsApi,
  ArchiveImport,
  ImportLinkCheck,
  ImportReportPage,
  ImportsOverview,
} from './domains/imports';

export { createGroupsApi } from './domains/groups';
export type {
  GroupsApi,
  CoachingGroup,
  GroupMember,
  GroupInvite,
  GroupAggregateStats,
  GroupWeeklyReport,
  GroupHealthFlag,
  GroupMembersResponse,
  GroupInvitesResponse,
  GroupStatsResponse,
  GroupWeeklyReportResponse,
  GroupHealthFlagsResponse,
} from './domains/groups';

// Re-export platform adapters
export { createWebAdapter, LEGAL_ACCEPTANCE_REQUIRED_EVENT } from './adapters/web';
export type { LegalAcceptanceRequiredDetail, WebAdapterOptions } from './adapters/web';

// Import for unified API service
import type { AxiosInstance } from 'axios';
import type { PlatformAdapter } from './types/platform';
import { createAxiosClient } from './core/client';
import { createAuthApi } from './domains/auth';
import { createChatApi } from './domains/chat';
import { createCoachesApi } from './domains/coaches';
import { createCoachRosterApi } from './domains/coachRoster';
import { createRoutinesApi } from './domains/routines';
import { createCoachRepliesApi } from './domains/coachReplies';
import { createApiKeysApi } from './domains/apiKeys';
import { createOAuthApi } from './domains/oauth';
import { createStoreApi } from './domains/store';
import { createUserApi } from './domains/user';
import { createMessagingApi } from './domains/messaging';
import { createNotificationsApi } from './domains/notifications';
import { createGroupsApi } from './domains/groups';
import { createFeatureFlagsApi } from './domains/featureFlags';
import { createAthleteApi } from './domains/athlete';
import { createOwnPlanApi } from './domains/ownPlan';
import { createGearApi } from './domains/gear';
import { createImportsApi } from './domains/imports';
import { createDataExportApi } from './domains/dataExport';
import { createAccessFeedApi } from './domains/accessFeed';
import { createDataAccessRequestsApi } from './domains/dataAccessRequests';
export { createPersonasApi } from './domains/personas';
export type { PersonasApi, PersonaCard, PersonaRule, PersonasResponse } from './domains/personas';
import { createPersonasApi } from './domains/personas';
export { createI18nApi } from './domains/i18n';
export type { I18nApi, I18nBundle, I18nBundleResult } from './domains/i18n';
import { createI18nApi } from './domains/i18n';
export { createUsageApi } from './domains/usage';
export type { UsageApi, LimitCheckResult, UsageStatusResponse } from './domains/usage';
import { createUsageApi } from './domains/usage';
export { createCalendarSourcesApi } from './domains/calendarSources';
export type { CalendarSourcesApi } from './domains/calendarSources';
import { createCalendarSourcesApi } from './domains/calendarSources';
export { createWhatsNewApi } from './domains/whatsNew';
export type { WhatsNewApi } from './domains/whatsNew';
import { createWhatsNewApi } from './domains/whatsNew';
export { createBillingApi } from './domains/billing';
export type {
  BillingApi,
  BillingPlanStep,
  BillingPlanStepChoice,
  BillingPlanStepResult,
  CheckoutRequest,
  CheckoutResponse,
  ExtraRepliesChoice,
  ExtraRepliesView,
  InvoicesResponse,
  MyQuotaResponse,
  PlansResponse,
  PortalRequest,
  PortalResponse,
  SubscriptionView,
} from './domains/billing';
import { createBillingApi } from './domains/billing';

/**
 * Complete API service combining all domain APIs.
 * Provides a unified interface for all Pierre API operations.
 */
export interface PierreApiService {
  /** Authentication API */
  auth: ReturnType<typeof createAuthApi>;
  /** Chat API */
  chat: ReturnType<typeof createChatApi>;
  /** Coaches API */
  coaches: ReturnType<typeof createCoachesApi>;
  /** The human coach's roster for Coach Home */
  coachRoster: ReturnType<typeof createCoachRosterApi>;
  /** Every routine the caller has: the list, a change, a removal */
  routines: ReturnType<typeof createRoutinesApi>;
  /** The human coach's review of the agent's group replies */
  coachReplies: ReturnType<typeof createCoachRepliesApi>;
  /** The caller's own API keys */
  apiKeys: ReturnType<typeof createApiKeysApi>;
  /** OAuth API */
  oauth: ReturnType<typeof createOAuthApi>;
  /** Store API */
  store: ReturnType<typeof createStoreApi>;
  /** User API */
  user: ReturnType<typeof createUserApi>;
  /** Messaging API (end-user channel linking for onboarding) */
  messaging: ReturnType<typeof createMessagingApi>;
  /** Notifications API */
  notifications: ReturnType<typeof createNotificationsApi>;
  /** Groups API */
  groups: ReturnType<typeof createGroupsApi>;
  /** Feature flags API */
  featureFlags: ReturnType<typeof createFeatureFlagsApi>;
  /** The athlete's own training data, read for the Home page: recent activities, routes, the plan for today */
  athlete: ReturnType<typeof createAthleteApi>;
  /** The athlete's own plan as their Plan tab reads and edits it: day writes, their agent's proposals, « Envoyer », history, thread */
  ownPlan: ReturnType<typeof createOwnPlanApi>;
  /** The athlete's shoes, their distance, and the pair each activity was run in */
  gear: ReturnType<typeof createGearApi>;
  imports: ReturnType<typeof createImportsApi>;
  /** The originals bundle the data export leaves out: ask for it, follow it */
  dataExport: ReturnType<typeof createDataExportApi>;
  /** The athlete's "Who read your data" feed: outside apps' reads and the coach's reads per day */
  accessFeed: ReturnType<typeof createAccessFeedApi>;
  /** Statutory access requests to a company: the letter the athlete sends, and its legal deadline */
  dataAccessRequests: ReturnType<typeof createDataAccessRequestsApi>;
  /** The « Style de coaching » cards, rendered from the live persona-contract registry */
  personas: ReturnType<typeof createPersonasApi>;
  /** The live string catalogue, overlaid on the embedded copy at start-up and on language change */
  i18n: ReturnType<typeof createI18nApi>;
  /** The calling user's quota counters, read by the chat banner and the settings usage cards */
  usage: ReturnType<typeof createUsageApi>;
  /** The calendars Dravr reads when it plans: connect, list, choose, disconnect */
  calendarSources: ReturnType<typeof createCalendarSourcesApi>;
  /** What's new: the email choice, Home's one question, and the published posts */
  whatsNew: ReturnType<typeof createWhatsNewApi>;
  /** Subscription, invoices, plans, the quota snapshot, hosted checkout and portal */
  billing: ReturnType<typeof createBillingApi>;
  /** Underlying axios instance for custom requests */
  axios: AxiosInstance;
  /** Platform adapter */
  adapter: PlatformAdapter;
}

/**
 * Creates a complete API service with all domain APIs.
 *
 * @example
 * // Web usage
 * import { createPierreApi } from '@pierre/api-client';
 * import { createWebAdapter } from '@pierre/api-client/adapters/web';
 *
 * const adapter = createWebAdapter();
 * const api = createPierreApi(adapter);
 *
 * // Use domain APIs
 * const coaches = await api.coaches.list();
 * const signIn = await api.auth.beginSignIn(redirectUri, pkceCrypto);
 */
export function createPierreApi(adapter: PlatformAdapter): PierreApiService {
  const axios = createAxiosClient(adapter);

  return {
    auth: createAuthApi(axios, adapter.authStorage, adapter.platform),
    chat: createChatApi(axios, adapter),
    coaches: createCoachesApi(axios),
    coachRoster: createCoachRosterApi(axios),
    routines: createRoutinesApi(axios),
    coachReplies: createCoachRepliesApi(axios),
    apiKeys: createApiKeysApi(axios),
    oauth: createOAuthApi(axios),
    store: createStoreApi(axios),
    user: createUserApi(axios),
    messaging: createMessagingApi(axios),
    notifications: createNotificationsApi(axios),
    groups: createGroupsApi(axios),
    featureFlags: createFeatureFlagsApi(axios),
    athlete: createAthleteApi(axios),
    ownPlan: createOwnPlanApi(axios),
    gear: createGearApi(axios),
    imports: createImportsApi(axios),
    dataExport: createDataExportApi(axios),
    accessFeed: createAccessFeedApi(axios),
    dataAccessRequests: createDataAccessRequestsApi(axios),
    personas: createPersonasApi(axios),
    i18n: createI18nApi(axios),
    usage: createUsageApi(axios),
    calendarSources: createCalendarSourcesApi(axios),
    whatsNew: createWhatsNewApi(axios),
    billing: createBillingApi(axios),
    axios,
    adapter,
  };
}
