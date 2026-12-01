// ABOUTME: Comprehensive user settings with tabbed navigation
// ABOUTME: Includes Profile, Connections, Tokens, About, and Account sections
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { lazy, Suspense, useState, useMemo, useEffect, useRef, useCallback } from 'react';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { useAuth } from '../hooks/useAuth';
import { useTheme } from '../hooks/useTheme';
import { useTranslation } from '@pierre/i18n';
import { userApi, pierreApi, oauthApi, importsApi } from '../services/api';
import { useImportResultRefresh } from './import/useImportResultRefresh';
import ImportOwnDataLink from './import/ImportOwnDataLink';
import ProviderRow from './settings/ProviderRow';
import {
  OAUTH_RESULT_FRESH_MS,
  OAUTH_RESULT_KEY,
  historySignInAfterGrant,
  offeredConsents,
  refusalAnswer,
  startOAuthInNewTab,
  startOAuthInThisTab,
  type OAuthResult,
} from '../utils/oauthReturn';
import type { ProviderStatus } from '../services/api';
import { actsAsAdmin } from '@pierre/shared-types';
import type {
  LimitCheckResult,
  McpToken,
  OAuthApp,
  OAuthGrant,
  SciotteTarget,
  ThemePreference,
} from '@pierre/shared-types';
import {
  ACCOUNT_ROLE_LABEL_KEY,
  ACTIVE_TOKEN_COUNT_KEYS,
  AI_CONSENT_KEYS,
  APP_VERSION,
  countKey,
  CREDENTIAL_CONSENT_KEYS,
  HELP_URL,
  LEGAL_URL,
  providerGlyphInk,
  settingsPaneSections,
  QUERY_KEYS,
} from '@pierre/shared-constants';
import { Button, Badge, ConfirmDialog, Input, Modal, ModalActions, Select, useErrorToast, Section, EmptyState, Alert, ALERT_TONE } from './ui';
import { clsx } from 'clsx';
import A2AClientList from './A2AClientList';
import CreateA2AClient from './CreateA2AClient';
import CoachingPersonaTab from './CoachingPersonaTab';
import { CoachAccessSettings } from './CoachAccessPanel';
import type { SettingsTab } from './settings/settingsTabs';
import { visibleSettingsTabs } from './settings/visibleSettingsTabs';
import ApiKeysSettings from './settings/ApiKeysSettings';
import GearSettings from './settings/GearSettings';
import PhysiologySettings from './settings/PhysiologySettings';
import MessagingSettingsTab from './MessagingSettingsTab';
import NotificationSettingsTab from './NotificationSettingsTab';
import PrivacySettingsTab from './PrivacySettingsTab';
import MemoryPanel from './memory/MemoryPanel';
import {
  PROVIDER_BRAND,
  cardForSlug,
  cardStatus,
  connectConsentsFor,
  connectPlan,
  intervalsKeyReplacesAuthorization,
  oauthFallbackTarget,
  noticeRequired,
  providerName,
  signInStartsWithExtension,
} from '@pierre/shared-constants';
import { formatCompactNumber, formatCount, formatDate, formatDateTime, formatResetTime } from '@pierre/chat-utils';
import { useUsageStatus } from '../hooks/useUsageStatus';
import { useAiConsent } from '../hooks/useAiConsent';
import { useConnectedApps, useRevokeConnectedApps } from '../hooks/useAccessFeed';
import { useStandingPolicies } from '../hooks/useGrantHistory';
import StandingPoliciesSection from './settings/StandingPoliciesSection';
import AgentProposalsSection, { AGENT_PROPOSALS_ANCHOR } from './settings/AgentProposalsSection';
import GrantHistorySection from './settings/GrantHistorySection';
import { useFeatureFlags, FEATURE_KEYS } from '../hooks/useFeatureFlags';
import SciotteLoginModal from './SciotteLoginModal';
import { ProviderNoticeDialog } from './ProviderNotice';
import { LanguageSwitcher } from './LanguageSwitcher';
import UnitsSettings from './settings/UnitsSettings';
import RoutinesSettings from './settings/RoutinesSettings';
import PreferredCalendarSettings from './settings/PreferredCalendarSettings';
import IntervalsIcuLinkModal from './IntervalsIcuLinkModal';
import OAuthAppSetupModal from './OAuthAppSetupModal';
import { ownAppDevPortal } from '@pierre/domain-utils';
import {
  alwaysAllowedClients,
  connectedAppPresetLabel,
  describeApiError,
  stepUpLines,
  followConnectPlan,
  MIN_PASSWORD_LENGTH,
  isPasswordLongEnough,
  type IntervalsDialog,
} from '@pierre/ui-logic';

// Garmin's offered consents, asked before its connect: loaded on the first
// connect that offers them, so the dialog stays out of the entry bundle.
const ConnectConsentDialog = lazy(() => import('./ConnectConsentDialog'));

// BYO-OAuth-app credentials are only collected for WHOOP. Strava and Garmin
// use the session-read hosted-login flow (credentials handled in SciotteLoginModal)
// and have no developer-app registration step the user controls.
const PROVIDERS = [{ id: 'whoop', name: PROVIDER_BRAND.whoop }];

/** Whether a connected app's grant, ending at `expiresAt`, has already ended. */
function grantHasExpired(expiresAt: string): boolean {
  return Date.parse(expiresAt) <= Date.now();
}

/** Return Tailwind color class based on usage percentage: green < 70%, amber 70-90%, red > 90% */
function getUsageBarColor(current: number, limit: number): string {
  if (limit <= 0) return 'bg-success';
  const pct = (current / limit) * 100;
  if (pct > 90) return 'bg-error';
  if (pct > 70) return 'bg-warning';
  return 'bg-success';
}

interface UserSettingsProps {
  initialTab?: SettingsTab;
  hideTabNav?: boolean;
  /** The data access request a reminder opens in the privacy section, once. */
  dataAccessRequest?: string | null;
  /** Called once that request is open, or found gone. */
  onDataAccessRequestOpened?: () => void;
}

export default function UserSettings({
  initialTab = 'profile',
  hideTabNav = false,
  dataAccessRequest = null,
  onDataAccessRequestOpened,
}: UserSettingsProps) {
  const { user, logout, isAuthenticated, viewMode } = useAuth();
  const { scheme, toggle: toggleTheme } = useTheme();
  const { t, language } = useTranslation();
  const showErrorToast = useErrorToast();
  const queryClient = useQueryClient();
  const aiConsent = useAiConsent();

  // Flip the theme locally, then tell the server which scheme was pinned so
  // the preference follows the athlete to their other devices. The write is
  // fire-and-forget: the local flip has already happened and must never be
  // undone or delayed by a failed request — failure only surfaces as a toast.
  const handleThemeToggle = () => {
    const next: ThemePreference = scheme === 'dark' ? 'light' : 'dark';
    toggleTheme();
    userApi.updateTheme(next).catch(() => {
      showErrorToast(t('settings.theme'), t('settings.themeSyncFailed'));
    });
  };
  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab);

  // The admin console doesn't get the panes about an athlete's own account.
  // The role decides, as in Dashboard.tsx, with the admin's chosen mode
  // (carnet#1631); the `is_admin` flag has disagreed with it before
  // (migration 20260518000001).
  const isAdminUser = actsAsAdmin(user, viewMode);
  const { flags: featureFlags } = useFeatureFlags();
  // API Tokens and API keys tabs are gated behind the per-tenant/per-user flag; default
  // off until an admin flips it on.
  const visibleTabs = useMemo(
    () => visibleSettingsTabs(isAdminUser, Boolean(featureFlags[FEATURE_KEYS.apiTokens])),
    [isAdminUser, featureFlags],
  );

  // Snap activeTab back to a visible tab when the API Tokens flag flips off
  // while the user is sitting on that tab.
  useEffect(() => {
    if (!hideTabNav && !visibleTabs.some(tab => tab.id === activeTab)) {
      setActiveTab('profile');
    }
  }, [hideTabNav, visibleTabs, activeTab]);

  // Profile state
  const [displayName, setDisplayName] = useState(user?.display_name || '');
  const [isSaving, setIsSaving] = useState(false);
  const [message, setMessage] = useState<{ type: 'success' | 'error'; text: string } | null>(null);

  // OAuth App state
  const [showAddCredentials, setShowAddCredentials] = useState(false);
  const [selectedProvider, setSelectedProvider] = useState('');
  const [clientId, setClientId] = useState('');
  const [clientSecret, setClientSecret] = useState('');
  const [credentialMessage, setCredentialMessage] = useState<{ type: 'success' | 'error'; text: string } | null>(null);
  const [providerToDelete, setProviderToDelete] = useState<string | null>(null);

  // Token state
  const [tokenToRevoke, setTokenToRevoke] = useState<McpToken | null>(null);
  const [showCreateForm, setShowCreateForm] = useState(false);
  const [newTokenName, setNewTokenName] = useState('');
  const [expiresInDays, setExpiresInDays] = useState<number | undefined>(undefined);
  const [createdToken, setCreatedToken] = useState<{ token_value: string; name: string } | null>(null);
  const [copied, setCopied] = useState(false);
  const [showCreateA2AClient, setShowCreateA2AClient] = useState(false);
  const [showSetupInstructions, setShowSetupInstructions] = useState(false);

  // Fitness provider connection state
  const [connectingProvider, setConnectingProvider] = useState<string | null>(null);
  // The id goes to the API; the card's display name is what the user reads.
  const [providerToDisconnect, setProviderToDisconnect] = useState<{ id: string; name: string } | null>(null);
  // One disconnect at a time: a slow DELETE left Confirm clickable, and one
  // athlete's taps sent 23 of them in 26 s (carnet#1837). The ref refuses a
  // second call before React re-renders; the state drives the dialog.
  const disconnectInFlight = useRef(false);
  const [isDisconnecting, setIsDisconnecting] = useState(false);
  const [providerMessage, setProviderMessage] = useState<{ type: 'success' | 'error'; text: string } | null>(null);
  // The account sign-in on screen: its target, whether the card still needs
  // its exposure notice accepted, whether it is the one-time history copy, and
  // the OAuth provider a sign-in that cannot complete falls back to
  // (`oauthFallbackTarget`, carnet#1477) — `null` for a history copy or a
  // sign-in a refused grant opened.
  const [signIn, setSignIn] = useState<{
    target: SciotteTarget;
    consentRequired: boolean;
    historyMode: boolean;
    fallback: SciotteTarget | null;
    /** The offered consents the athlete ticked before this connect (`ConnectConsentDialog`). */
    consents?: readonly string[];
  } | null>(null);
  // The OAuth provider whose notice is on screen before its authorization
  // page opens (WHOOP, until the account accepts its owner authorization).
  const [noticeProvider, setNoticeProvider] = useState<string | null>(null);
  // The provider whose own-app setup is on screen: no app of the server's can
  // authorize it for this athlete (`own_app_required`).
  const [ownAppSetup, setOwnAppSetup] = useState<{
    provider: ProviderStatus;
    devPortalUrl: string;
    consents: readonly string[];
  } | null>(null);
  // The card whose offered consents (Garmin's AI use and workout transfer)
  // are on screen before its connect starts; Continue starts it either way.
  const [consentCard, setConsentCard] = useState<ProviderStatus | null>(null);
  // The Intervals.icu dialog: whether it leads with the authorization
  // (`intervalsConnectPath` answered `'choose'`) or is the key form alone, and
  // whether a key linked there replaces the athlete's authorization.
  const [intervalsModal, setIntervalsModal] = useState<IntervalsDialog | null>(null);

  // Connected OAuth apps (external MCP clients) revoke-confirmation target
  const [appToRevoke, setAppToRevoke] = useState<OAuthGrant | null>(null);

  // Change Password state
  const [showChangePassword, setShowChangePassword] = useState(false);
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [passwordMessage, setPasswordMessage] = useState<{ type: 'success' | 'error'; text: string } | null>(null);

  // Fetch fitness provider connection status
  const { data: providersResponse, isLoading: isLoadingProviders, refetch: refetchProviders } = useQuery({
    queryKey: QUERY_KEYS.providers.status(),
    queryFn: () => oauthApi.getProvidersStatus(),
    enabled: isAuthenticated,
    // Always refetch when the Data Providers tab is opened — a provider connected
    // in another tab or by the OAuth popup would otherwise show a stale
    // t('app.connect') here until a manual reconnect.
    refetchOnMount: 'always',
  });

  // The cards render as the server serves them: it withholds the raw rows a
  // mirror card covers and coalesces both backends onto that card.
  const fitnessProviders: ProviderStatus[] = providersResponse?.providers ?? [];
  // Which providers are connected, in a stable form: the calendar choice reads
  // its calendars again when a connection is made or removed here.
  const connectedProviders = fitnessProviders
    .filter((provider) => provider.connected)
    .map((provider) => provider.provider)
    .sort()
    .join(',');

  // The history the athlete imported from each export, shown on its card.
  const { data: importsOverview } = useQuery({
    queryKey: QUERY_KEYS.imports.overview(),
    queryFn: () => importsApi.getImports(),
    enabled: activeTab === 'connections',
  });
  // An import the import window finishes reloads the cards and their counts.
  useImportResultRefresh();

  // Fetch OAuth apps
  const { data: oauthAppsResponse, isLoading: isLoadingApps } = useQuery({
    queryKey: QUERY_KEYS.user.oauthApps(),
    queryFn: () => userApi.getOAuthApps(),
  });

  // Fetch user stats
  const { data: stats, isLoading: statsLoading } = useQuery({
    queryKey: QUERY_KEYS.user.stats(),
    queryFn: () => userApi.getStats(),
    staleTime: 30000,
  });

  // Fetch MCP tokens
  const { data: tokensResponse, isLoading: tokensLoading } = useQuery({
    queryKey: QUERY_KEYS.mcpTokens.list(),
    queryFn: () => userApi.getMcpTokens(),
    enabled: isAuthenticated,
  });

  // Fetch connected OAuth apps (external MCP clients the user approved on the
  // consent screen, e.g. Claude Desktop). Revoking one forces that client to
  // re-consent on its next authorization.
  const {
    data: connectedApps,
    isLoading: isLoadingConnectedApps,
    error: connectedAppsError,
  } = useConnectedApps(isAuthenticated);

  // Fetch usage quota status
  const { data: usageData, isLoading: usageLoading } = useUsageStatus();


  const oauthApps: OAuthApp[] = oauthAppsResponse?.apps || [];
  const tokens: McpToken[] = tokensResponse?.tokens || [];
  const activeTokens = tokens.filter((t) => !t.is_revoked);

  // Register OAuth app mutation
  const registerMutation = useMutation({
    mutationFn: (data: { provider: string; client_id: string; client_secret: string }) =>
      userApi.registerOAuthApp(data),
    onSuccess: (data) => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.oauthApps() });
      // The provider card's `own_app_required` follows the app just saved.
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.providers.status() });
      setCredentialMessage({ type: 'success', text: data.message });
      setShowAddCredentials(false);
      setSelectedProvider('');
      setClientId('');
      setClientSecret('');
    },
    onError: (error: Error) => {
      setCredentialMessage({ type: 'error', text: error.message || t('app.failedToSaveCredentials') });
    },
  });

  // Delete OAuth app mutation
  const deleteMutation = useMutation({
    mutationFn: (provider: string) => userApi.deleteOAuthApp(provider),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.oauthApps() });
      // Without the app, the provider card may ask for one again.
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.providers.status() });
      setCredentialMessage({ type: 'success', text: t('settingsErr.credentialsRemoved') });
      setProviderToDelete(null);
    },
    onError: (error: Error) => {
      setCredentialMessage({ type: 'error', text: error.message || t('app.failedRemoveCredentials') });
      setProviderToDelete(null);
    },
  });

  // Profile update mutation
  const profileMutation = useMutation({
    mutationFn: (data: { display_name: string }) => userApi.updateProfile(data),
    onSuccess: (response) => {
      setMessage({ type: 'success', text: response.message });
      pierreApi.adapter.authStorage.setUser(response.user);
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.all });
    },
    onError: (error: Error) => {
      setMessage({ type: 'error', text: error.message || t('app.failedToUpdateProfile') });
    },
    onSettled: () => {
      setIsSaving(false);
    },
  });

  // Token mutations
  const createTokenMutation = useMutation({
    mutationFn: (data: { name: string; expires_in_days?: number }) => userApi.createMcpToken(data),
    onSuccess: (data) => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.mcpTokens.list() });
      setCreatedToken({ token_value: data.token_value ?? '', name: data.name });
      setShowCreateForm(false);
      setNewTokenName('');
      setExpiresInDays(undefined);
    },
  });

  const revokeTokenMutation = useMutation({
    mutationFn: (tokenId: string) => userApi.revokeMcpToken(tokenId),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.mcpTokens.list() });
      setTokenToRevoke(null);
    },
  });

  // Revoke a connected OAuth app (external MCP client): the shared revoke
  // rereads this list and the privacy pane's access feed alike.
  const revokeConnectedAppMutation = useRevokeConnectedApps();
  // An always-allowed app's row says so; revoking its grant also ends the policy.
  const { data: standingPolicies } = useStandingPolicies(isAuthenticated);
  const alwaysAllowed = useMemo(() => alwaysAllowedClients(standingPolicies ?? []), [standingPolicies]);

  // Change password mutation
  const changePasswordMutation = useMutation({
    mutationFn: (data: { current_password: string; new_password: string }) =>
      userApi.changePassword(data.current_password, data.new_password),
    onSuccess: () => {
      setPasswordMessage({ type: 'success', text: t('settingsErr.passwordChanged') });
      setCurrentPassword('');
      setNewPassword('');
      setConfirmPassword('');
      setTimeout(() => {
        setShowChangePassword(false);
        setPasswordMessage(null);
      }, 2000);
    },
    onError: (error: Error) => {
      setPasswordMessage({ type: 'error', text: error.message || t('app.failedChangePassword') });
    },
  });

  const handleSaveProfile = async () => {
    setIsSaving(true);
    setMessage(null);
    profileMutation.mutate({ display_name: displayName.trim() });
  };

  const handleAddCredentials = () => {
    if (!selectedProvider || !clientId.trim() || !clientSecret.trim()) {
      setCredentialMessage({ type: 'error', text: t('settingsErr.credentialsRequired') });
      return;
    }
    // The server registers the app at its own callback, shown in the form.
    registerMutation.mutate({
      provider: selectedProvider,
      client_id: clientId.trim(),
      client_secret: clientSecret.trim(),
    });
  };

  const handleCreateToken = () => {
    if (!newTokenName.trim()) return;
    createTokenMutation.mutate({
      name: newTokenName.trim(),
      expires_in_days: expiresInDays,
    });
  };

  const handleChangePassword = () => {
    setPasswordMessage(null);
    if (!currentPassword || !newPassword || !confirmPassword) {
      setPasswordMessage({ type: 'error', text: t('settingsUi.allFieldsRequired') });
      return;
    }
    if (!isPasswordLongEnough(newPassword)) {
      setPasswordMessage({ type: 'error', text: t('frag.passwordMinError', { n: MIN_PASSWORD_LENGTH }) });
      return;
    }
    if (newPassword !== confirmPassword) {
      setPasswordMessage({ type: 'error', text: t('settingsErr.passwordMismatch') });
      return;
    }
    changePasswordMutation.mutate({
      current_password: currentPassword,
      new_password: newPassword,
    });
  };

  // The Connect button's start: an app of the athlete's own first when no app
  // of the server's can authorize the provider for them, then the provider's
  // notice while it is owed, then the OAuth flow, carrying the offered
  // consents the athlete ticked (`ConnectConsentDialog`).
  const startOAuthConnect = (provider: ProviderStatus, consents: readonly string[] = []) => {
    const devPortalUrl = ownAppDevPortal(provider.provider);
    if (provider.own_app_required && devPortalUrl) {
      setOwnAppSetup({ provider, devPortalUrl, consents });
      return;
    }
    if (noticeRequired(provider.provider, provider.consent_required)) {
      setNoticeProvider(provider.provider);
      return;
    }
    handleConnectProvider(provider.provider, false, consents);
  };

  // A card's Connect follows what it shows (`cardStatus`) and how it connects
  // (`connectPlan`): a card owing its authorization shows its notice first;
  // Intervals.icu opens its dialog; an authorization goes to the provider the
  // plan names (`garmin`, `strava`, `whoop`…); an account sign-in opens the
  // sign-in window for its target. A reconnect goes back the way the card is
  // connected, so it never switches a card's backend.
  const connectCard = (provider: ProviderStatus) => {
    if (cardStatus(provider) === 'authorize_owed') {
      startOAuthConnect(provider);
      return;
    }
    // A card whose connect offers consents (Garmin's two) asks them first;
    // its Continue starts the connect with the boxes ticked, or none.
    if (connectConsentsFor(provider.provider).length > 0) {
      setConsentCard(provider);
      return;
    }
    startCardConnect(provider, []);
  };

  // The card's connect by its plan's primary way in, carrying the offered
  // consents the athlete ticked.
  const startCardConnect = (provider: ProviderStatus, consents: readonly string[]) => {
    followConnectPlan(provider, {
      // Intervals.icu's dialog: a key-linked card (a coach's: only the key
      // reads the athletes they coach) reopens the key form, and a new link
      // offers the authorization first with the key form beside it. A card
      // the athlete authorized goes straight back through `authorize` while
      // the server offers it, and through the key form, which says the key
      // replaces the authorization, when it does not.
      intervalsDialog: setIntervalsModal,
      authorize: (name) => {
        if (name === provider.provider) startOAuthConnect(provider, consents);
        else handleConnectProvider(name, false, consents);
      },
      signIn: (target) =>
        setSignIn({
          target,
          consentRequired: provider.consent_required,
          historyMode: false,
          fallback: oauthFallbackTarget(provider),
          consents,
        }),
    });
  };

  // A sign-in that could not complete hands over to its provider's OAuth
  // (carnet#1477), a reconnect's too (carnet#1667): the window closes and the
  // authorization opens in a new tab, so this one stays on Settings, which
  // reads the grant the other tab leaves (`answerOAuthResult`).
  // The consents ticked before the sign-in travel on to the authorization.
  const fallBackToOAuth = (provider: SciotteTarget, consents: readonly string[] = []) => () => {
    setSignIn(null);
    setProviderMessage(null);
    startOAuthInNewTab(oauthApi.authorizeUrl(provider, { signInBlocked: true, ...offeredConsents(consents) }));
  };

  const handleConnectProvider = (providerId: string, tosConsent = false, consents: readonly string[] = []) => {
    // Go, in this tab, to the server's launch route, which 302s to the
    // provider and returns here; the result is read when Settings mounts
    // again (below). `tosConsent` carries the provider notice the athlete just
    // accepted (WHOOP's owner authorization), `consents` the offered consents
    // ticked (Garmin's, `ConnectConsentDialog`).
    setConnectingProvider(providerId);
    setProviderMessage(null);
    startOAuthInThisTab(oauthApi.authorizeUrl(providerId, { tosConsent, ...offeredConsents(consents) }));
  };

  // The result a connect started here came back with (`settleOAuthReturn`).
  // Settings answers it and removes it — a grant with its message, a refusal
  // with the way in that is left — so a later remount within the freshness
  // window (Settings remounts on every section change) does not repeat it.
  // It is read once, as Settings opens on the connect's return, after the
  // provider list has answered so the message names the provider by its card;
  // and again whenever another tab leaves a result — the fallback's
  // authorization runs in a new tab (carnet#1667) — once the cards are reloaded.
  const answerOAuthResult = useCallback(
    (providers: readonly ProviderStatus[]) => {
      let result: OAuthResult;
      try {
        const stored = localStorage.getItem(OAUTH_RESULT_KEY);
        if (!stored) return;
        result = JSON.parse(stored);
      } catch {
        return;
      }
      if (!result.timestamp || Date.now() - result.timestamp > OAUTH_RESULT_FRESH_MS) return;
      // The card's display name for the backend the connect launched. The
      // server withholds the raw card of a backend with a session-read mirror (native
      // `garmin`), so that backend is matched to the card it serves through the
      // card's `connected_backend`. Native `strava` reads as the Strava card's
      // label, and a backend no card serves by the brand table's name for its id.
      const card = providers.find(
        (p) => p.provider === result.provider || p.connected_backend === result.provider,
      );
      const name =
        result.provider === 'strava'
          ? t('shell.sciotteTargetStrava')
          : (card?.display_name ?? providerName(result.provider));
      localStorage.removeItem(OAUTH_RESULT_KEY);
      if (result.success) {
        setProviderMessage({ type: 'success', text: t('app.providerConnected', { provider: name }) });
        // A grant whose card still needs its history (Garmin pushes only what
        // comes after it) opens the sign-in that copies it, at once (carnet#1472).
        const chained = historySignInAfterGrant(result, providers);
        if (chained) {
          setSignIn({ target: chained.target, consentRequired: chained.card.consent_required, historyMode: true, fallback: null });
        }
        return;
      }
      // The account belonged to a deleted Dravr account: the callback page
      // worded it and offered to start fresh. Another way in to the same
      // account would only be refused the same way.
      if (result.tombstoned) return;
      // A refused Strava grant falls back to its sign-in, same data; a refused
      // Garmin grant signs in only while the seats are out, and otherwise says
      // it failed, the card's Connect trying again (`refusalAnswer`).
      const answer = refusalAnswer(result, providers);
      if (answer?.kind === 'sign_in') {
        setSignIn({
          target: answer.target,
          consentRequired: answer.card?.consent_required ?? false,
          historyMode: false,
          fallback: null,
        });
      } else {
        setProviderMessage({ type: 'error', text: t('frag.failedConnectProvider', { provider: name }) });
      }
    },
    [t]
  );
  const oauthReturnRead = useRef(false);
  useEffect(() => {
    if (oauthReturnRead.current || isLoadingProviders) return;
    oauthReturnRead.current = true;
    answerOAuthResult(providersResponse?.providers ?? []);
  }, [isLoadingProviders, providersResponse, answerOAuthResult]);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key !== OAUTH_RESULT_KEY || !event.newValue) return;
      void refetchProviders().then(({ data }) => answerOAuthResult(data?.providers ?? []));
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [refetchProviders, answerOAuthResult]);

  // Disconnect a fitness provider
  const handleDisconnectProvider = async (providerId: string, displayName: string) => {
    if (disconnectInFlight.current) return;
    disconnectInFlight.current = true;
    setIsDisconnecting(true);
    try {
      setProviderMessage(null);
      // Intervals.icu has its own disconnect endpoint, which withdraws an
      // authorization upstream and deletes a pasted key.
      if (providerId === 'intervals_icu') {
        await oauthApi.disconnectIntervalsIcu();
      } else {
        await oauthApi.disconnectProvider(providerId);
      }
      setProviderToDisconnect(null);
      setProviderMessage({ type: 'success', text: t('app.providerDisconnected', { provider: displayName }) });
      refetchProviders();
    } catch (error) {
      setProviderToDisconnect(null);
      setProviderMessage({
        type: 'error',
        text: describeApiError(error, { t, fallbackKey: 'settingsErr.disconnectFailed' }),
      });
    } finally {
      disconnectInFlight.current = false;
      setIsDisconnecting(false);
    }
  };

  // Withdraw the consent to AI use of a provider's data from its card
  const handleWithdrawAiConsent = (providerId: string, displayName: string) => {
    setProviderMessage(null);
    aiConsent.mutate(
      { provider: providerId, allow: false },
      {
        onSuccess: () =>
          setProviderMessage({ type: 'success', text: t(AI_CONSENT_KEYS.withdrawn, { provider: displayName }) }),
        onError: () => setProviderMessage({ type: 'error', text: t(AI_CONSENT_KEYS.failed) }),
      },
    );
  };

  const copyToClipboard = async (text: string) => {
    await navigator.clipboard.writeText(text);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  const getProviderInfo = (providerId: string) => {
    return PROVIDERS.find((p) => p.id === providerId) || { id: providerId, name: providerId };
  };

  const configuredProviders = oauthApps.map((app) => app.provider);
  const availableProviders = PROVIDERS.filter((p) => !configuredProviders.includes(p.id));

  return (
    <div className="space-y-6">
      {/* Horizontal Tab Navigation. On mobile the strip overflows
          horizontally with scroll-snap so the active tab always lands at
          a clean offset; a right-edge gradient fade hints that more tabs
          live off-screen.
          From `md` it wraps instead of scrolling. Scrolling at desktop width
          silently clipped the last tab as soon as the labels stopped being
          English — French runs long enough that "Compte" fell off the edge —
          and a strip that scrolls inside its own box is invisible to the page
          gutter gate, which only measures the document. Wrapping cannot clip. */}
      {!hideTabNav && (
      <div className="relative border-b ghost-border">
        <nav
          className="flex gap-1 -mb-px overflow-x-auto scroll-smooth snap-x snap-mandatory md:flex-wrap md:overflow-x-visible md:snap-none"
          aria-label={t('settings.tabsLabel')}
        >
          {visibleTabs.map((tab) => (
            <button
              key={tab.id}
              onClick={() => setActiveTab(tab.id)}
              className={clsx(
                'snap-start flex items-center gap-2 px-4 py-3 text-sm font-medium whitespace-nowrap transition-all duration-200 border-b-2 touch-target',
                activeTab === tab.id
                  ? 'border-primary text-on-surface'
                  : 'border-transparent text-on-surface-variant hover:text-on-surface hover:ghost-border'
              )}
            >
              <span className={clsx('flex-shrink-0', activeTab === tab.id ? 'text-primary' : '')}>{tab.icon}</span>
              {t(tab.nameKey)}
            </button>
          ))}
        </nav>
        {/* Right-edge fade: 24px linear gradient from transparent to surface,
            hides under tabs at >=md so only mobile sees it. */}
        <div
          aria-hidden="true"
          className="md:hidden pointer-events-none absolute top-0 bottom-0 right-0 w-6 bg-gradient-to-l from-surface to-transparent"
        />
      </div>
      )}

      {/* Settings Content */}
      <div className="space-y-10">
        {/* Profile Tab */}
        {activeTab === 'profile' && (
          <>
            <Section title={t('profile.title')}>
              <div className="space-y-4">
                {/* The identity row: a 40px initials avatar on the tint, the
                    name, the email, and the account status as a dot and a word. */}
                <div className="flex items-center gap-3 pb-4 border-b ghost-border-faint">
                  <span
                    aria-hidden="true"
                    className="flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-primary-container font-display text-sm font-semibold text-on-primary-container"
                  >
                    {(user?.display_name || user?.email)?.charAt(0).toUpperCase()}
                  </span>
                  <div className="min-w-0">
                    <p className="text-sm font-semibold text-on-surface break-words">{user?.display_name || t('app.noNameSet')}</p>
                    <p className="flex flex-wrap items-center gap-x-2 text-xs text-on-surface-variant">
                      <span className="break-all">{user?.email}</span>
                      {/* Only an active account holds a session (pierre-auth's status gate refuses the others), so the badge names that one state. */}
                      {user?.user_status === 'active' && (
                        <span className="inline-flex items-center gap-1.5">
                          <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-success" />
                          {t('common.active')}
                        </span>
                      )}
                    </p>
                  </div>
                </div>

                <Input
                  variant="dark"
                  label={t('profile.displayName')}
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  placeholder={t('profile.displayNamePlaceholder')}
                  size="lg"
                />

                <div>
                  <p className="block text-sm font-medium text-on-surface-variant mb-2">{t('common.email')}</p>
                  <p className="border-b border-outline-variant py-2 text-base text-on-surface-variant">{user?.email}</p>
                  <p className="text-xs text-outline mt-1.5">{t('profile.emailLocked')}</p>
                </div>

                {message && (
                  <Alert tone={message.type} className="border">
                    {message.text}
                  </Alert>
                )}

                <Button
                  variant="gradient"
                  onClick={handleSaveProfile}
                  loading={isSaving}
                  disabled={displayName === user?.display_name}
                  className=""
                >
                  {t('settings.saveChanges')}
                </Button>
              </div>
            </Section>

            {/* Appearance — the theme control's only reachable home once a
                user is signed in; the Login screen's toggle is gone by then. */}
            <Section title={t('settings.appearance')}>
              <div className="flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <p className="font-medium text-on-surface">{t('settings.theme')}</p>
                  <p className="text-sm text-on-surface-variant">
                    {scheme === 'dark' ? t('settings.themeCurrentDark') : t('settings.themeCurrentLight')}
                  </p>
                </div>
                <button
                  type="button"
                  onClick={handleThemeToggle}
                  aria-label={scheme === 'dark' ? t('settings.themeSwitchToLight') : t('settings.themeSwitchToDark')}
                  className="btn-base btn-outline gap-2"
                >
                  {scheme === 'dark' ? (
                    <svg className="h-5 w-5" fill="none" stroke="currentColor" strokeWidth={1.75} viewBox="0 0 24 24" aria-hidden="true">
                      <circle cx="12" cy="12" r="4" />
                      <path strokeLinecap="round" d="M12 3v2M12 19v2M3 12h2M19 12h2M5.6 5.6l1.4 1.4M17 17l1.4 1.4M5.6 18.4l1.4-1.4M17 7l1.4-1.4" />
                    </svg>
                  ) : (
                    <svg className="h-5 w-5" fill="none" stroke="currentColor" strokeWidth={1.75} viewBox="0 0 24 24" aria-hidden="true">
                      <path strokeLinecap="round" strokeLinejoin="round" d="M21 12.79A9 9 0 1111.21 3a7 7 0 009.79 9.79z" />
                    </svg>
                  )}
                  <span className="text-sm font-medium">
                    {scheme === 'dark' ? t('settings.themeSwitchToLight') : t('settings.themeSwitchToDark')}
                  </span>
                </button>
              </div>

              {/* Language — the switcher's only reachable home. It sets the
                  chrome language AND `users.locale`, so the agent answers in
                  the language the athlete reads the app in. */}
              <div className="mt-5 pt-5 border-t ghost-border-faint flex items-start justify-between gap-4">
                <div className="min-w-0">
                  <p className="font-medium text-on-surface">{t('settings.language')}</p>
                  <p className="text-sm text-on-surface-variant">{t('settings.languageDescription')}</p>
                </div>
                <LanguageSwitcher serverLocale={user?.locale} />
              </div>
              <UnitsSettings />
            </Section>

            {/* Two numbers, label over value, set apart by space — not two
                boxes with gradient text. */}
            <div className="flex gap-10">
              <div>
                <p className="text-xs text-outline">{t('providers.connectedTitle')}</p>
                <p className="mt-0.5 font-mono text-lg text-on-surface">{statsLoading ? '...' : (stats?.connected_providers ?? 0)}</p>
              </div>
              <div>
                <p className="text-xs text-outline">{t('profile.daysActive')}</p>
                <p className="mt-0.5 font-mono text-lg text-on-surface">{statsLoading ? '...' : (stats?.days_active ?? 0)}</p>
              </div>
            </div>
          </>
        )}

        {/* Connections Tab */}
        {activeTab === 'connections' && (
          <>
            {/* Fitness Providers - Connection Status */}
            <Section title={t('providers.fitnessTitle')} description={t('providers.fitnessHint')}>

              {providerMessage && (
                <Alert tone={providerMessage.type} className="mb-4 border">
                  {providerMessage.text}
                </Alert>
              )}

              {isLoadingProviders ? (
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner w-6 h-6"></div>
                </div>
              ) : fitnessProviders.length === 0 ? (
                <EmptyState>{t('providers.none')}</EmptyState>
              ) : (
                <div>
                  {fitnessProviders.map((provider) => (
                    <ProviderRow
                      key={provider.provider}
                      provider={provider}
                      importsOverview={importsOverview}
                      isConnecting={connectingProvider === provider.provider}
                      aiConsentPending={aiConsent.isPending}
                      onConnect={() => connectCard(provider)}
                      onAddHistory={() => {
                        const target = connectPlan(provider).history.signIn;
                        if (target) setSignIn({ target, consentRequired: provider.consent_required, historyMode: true, fallback: null });
                      }}
                      onDisconnect={() => setProviderToDisconnect({ id: provider.provider, name: provider.display_name })}
                      onLinkKey={() =>
                        setIntervalsModal({
                          offersAuthorize: false,
                          replacesAuthorization: intervalsKeyReplacesAuthorization(provider),
                        })
                      }
                      onWithdrawAiConsent={() => handleWithdrawAiConsent(provider.provider, provider.display_name)}
                    />
                  ))}
                </div>
              )}

              {/* Which connected calendar the plan goes on (carnet#1393) */}
              <PreferredCalendarSettings connected={connectedProviders} />

              {/* Privacy note */}
              <p className="mt-4 text-xs text-outline">{t('providers.privacyNote')}</p>

              {/* Import your own data (Apple Health has no card): below the providers, never one of them */}
              <div className="mt-4">
                <ImportOwnDataLink hairline={false} />
              </div>
            </Section>

            {/* OAuth App Credentials (Advanced) */}
            <Section
              title={t('credentials.title')}
              description={t('credentials.useOwnHint')}
              actions={
                availableProviders.length > 0 ? (
                  <Button variant="tertiary" size="sm" onClick={() => setShowAddCredentials(true)}>
                    {t('providers.add')}
                  </Button>
                ) : null
              }
            >

            {credentialMessage && (
              <Alert tone={credentialMessage.type} className="mb-4 border">
                {credentialMessage.text}
              </Alert>
            )}

            {isLoadingApps ? (
              <div className="flex justify-center py-6">
                <div className="pierre-spinner w-6 h-6"></div>
              </div>
            ) : oauthApps.length === 0 ? (
              <EmptyState>
                <span>{t('credentials.empty')}</span> <span>{t('credentials.addHint')}</span>
              </EmptyState>
            ) : (
              <div>
                {oauthApps.map((app) => {
                  const provider = getProviderInfo(app.provider);
                  const glyphInk = providerGlyphInk(app.provider, scheme);
                  return (
                    <div key={app.provider} className="flex items-center justify-between border-t ghost-border-faint py-3 first:border-t-0">
                      <div className="flex items-center gap-3">
                        <span
                          aria-hidden="true"
                          className="flex h-6 w-6 items-center justify-center font-display text-sm font-bold text-on-surface"
                          style={glyphInk ? { color: glyphInk } : undefined}
                        >
                          {provider.name.charAt(0)}
                        </span>
                        <div>
                          <p className="font-medium text-on-surface">{provider.name}</p>
                          <p className="text-xs text-outline">{t('frag.clientIdLabel')} {app.client_id.substring(0, 8)}...</p>
                        </div>
                      </div>
                      <div className="flex items-center gap-2">
                        <Badge variant="success">{t('settingsUi.configured')}</Badge>
                        <Button variant="danger" size="sm" onClick={() => setProviderToDelete(app.provider)}>
                          {t('settingsUi.remove')}
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {/* Add Credentials Modal */}
            <Modal
              isOpen={showAddCredentials}
              onClose={() => {
                setShowAddCredentials(false);
                setSelectedProvider('');
                setClientId('');
                setClientSecret('');
                setCredentialMessage(null);
              }}
              title={t('credentials.add')}
              size="md"
              footer={
                <div className="flex gap-2 justify-end">
                  <Button
                    variant="secondary"
                    onClick={() => {
                      setShowAddCredentials(false);
                      setSelectedProvider('');
                      setClientId('');
                      setClientSecret('');
                      setCredentialMessage(null);
                    }}
                  >
                    {t('settingsUi.cancel')}
                  </Button>
                  <Button
                    variant="gradient"
                    onClick={handleAddCredentials}
                    loading={registerMutation.isPending}
                    disabled={!selectedProvider || !clientId || !clientSecret}
                  >
                    {t('credentials.save')}
                  </Button>
                </div>
              }
            >
              <p className="text-sm text-on-surface-variant mb-5">{t('credentials.useOwnAppHint')}</p>

              {credentialMessage && (
                <Alert tone={credentialMessage.type} className="mb-4 border">
                  {credentialMessage.text}
                </Alert>
              )}

              <div className="space-y-4">
                <div>
                  <Select
                    label={t('providers.provider')}
                    value={selectedProvider}
                    onChange={(e) => setSelectedProvider(e.target.value)}
                    placeholder={t('providers.select')}
                    options={availableProviders.map((provider) => ({
                      value: provider.id,
                      label: provider.name,
                    }))}
                  />
                </div>

                <Input
                  variant="dark"
                  label={t('credentials.clientId')}
                  value={clientId}
                  onChange={(e) => setClientId(e.target.value)}
                  placeholder={t('credentials.clientIdPlaceholder')}
                />

                <Input
                  variant="dark"
                  label={t('credentials.clientSecret')}
                  type="password"
                  value={clientSecret}
                  onChange={(e) => setClientSecret(e.target.value)}
                  placeholder={t('credentials.clientSecretPlaceholder')}
                />

                {selectedProvider && (
                  <div className="text-xs text-outline space-y-1">
                    <p>{t('settingsUi.providerAppSettingsSet', { provider: getProviderInfo(selectedProvider).name })}</p>
                    <p>
                      {t('app.redirectUriHint')}{' '}
                      <code className="text-on-surface-variant break-all">
                        {fitnessProviders.find((p) => p.provider === selectedProvider)?.oauth_callback_url ??
                          `${window.location.origin}/api/oauth/callback/${selectedProvider}`}
                      </code>
                    </p>
                  </div>
                )}
              </div>
            </Modal>
          </Section>
          </>
        )}

        {activeTab === 'physiology' && <PhysiologySettings />}

        {activeTab === 'gear' && <GearSettings />}

        {activeTab === 'api-keys' && <ApiKeysSettings />}

        {/* Tokens Tab */}
        {activeTab === 'tokens' && (
          <>
            {/* Created Token Display */}
            {createdToken && (
              <div className={`${ALERT_TONE.success.tone} border rounded-lg p-6`}>
                <div className="flex items-start gap-3">
                  <svg className="w-6 h-6 mt-0.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      strokeWidth={2}
                      d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"
                    />
                  </svg>
                  <div className="flex-1">
                    <h3 className="text-lg font-medium">{t('frag.tokenCreatedLabel')} {createdToken.name}</h3>
                    <p className="mt-1 mb-3">{t('settingsUi.copyTokenNow')}</p>
                    <div className="flex items-center gap-2">
                      <code className="flex-1 px-3 py-2 bg-surface-container-low border border-success/30 rounded font-mono text-sm break-all text-on-surface">
                        {createdToken.token_value}
                      </code>
                      <Button onClick={() => copyToClipboard(createdToken.token_value)} variant="secondary" size="sm">
                        {copied ? t('settingsUi.copied') : t('settingsUi.copy')}
                      </Button>
                    </div>
                    <Button onClick={() => setCreatedToken(null)} variant="secondary" size="sm" className="mt-3">
                      {t('settingsUi.dismiss')}
                    </Button>
                  </div>
                </div>
              </div>
            )}

            <Section title={t('tokens.title')} description={t(countKey(activeTokens.length, language, ACTIVE_TOKEN_COUNT_KEYS), { count: activeTokens.length })}>

              {/* Create Token Section */}
              <div className="mb-6">
                {!showCreateForm ? (
                  <Button onClick={() => setShowCreateForm(true)} variant="primary">
                    {t('tokens.createNew')}
                  </Button>
                ) : (
                  <div className="bg-surface-container-low border ghost-border rounded-lg p-4 space-y-4">
                    <h4 className="font-medium text-on-surface">{t('tokens.create')}</h4>
                    <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                      <Input
                        variant="dark"
                        label={t('tokens.name')}
                        value={newTokenName}
                        onChange={(e) => setNewTokenName(e.target.value)}
                        placeholder="e.g., Claude Desktop, Cursor IDE"
                      />
                      <Select
                        label={t('tokens.expiresInDays')}
                        value={expiresInDays || ''}
                        onChange={(e) => setExpiresInDays(e.target.value ? Number(e.target.value) : undefined)}
                        options={[
                          { value: '', label: t('settingsUi.neverExpires') },
                          { value: '30', label: '30 days' },
                          { value: '90', label: '90 days' },
                          { value: '180', label: '180 days' },
                          { value: '365', label: '1 year' },
                        ]}
                      />
                    </div>
                    {/* Always in view beside the action: creating the token after it is the express consent. */}
                    <p className="text-xs text-on-surface-variant" data-testid="mcp-token-consent">
                      {t(CREDENTIAL_CONSENT_KEYS.mcpToken)}
                    </p>
                    <div className="flex gap-2">
                      <Button
                        onClick={handleCreateToken}
                        disabled={!newTokenName.trim() || createTokenMutation.isPending}
                        variant="primary"
                      >
                        {createTokenMutation.isPending ? t('tokens.creating') : t('tokens.createAction')}
                      </Button>
                      <Button onClick={() => setShowCreateForm(false)} variant="secondary">
                        {t('settingsUi.cancel')}
                      </Button>
                    </div>
                  </div>
                )}
              </div>

              {/* Token List */}
              {tokensLoading ? (
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner w-8 h-8"></div>
                </div>
              ) : tokens.length === 0 ? (
                <EmptyState>
                  <span>{t('tokens.empty')}</span> <span>{t('tokens.createHint')}</span>
                </EmptyState>
              ) : (
                <div>
                  {tokens.map((token) => (
                    <div key={token.id} className="border-t ghost-border-faint py-4 first:border-t-0">
                      <div className="flex items-start justify-between">
                        <div className="flex-1">
                          <div className="flex items-center gap-2">
                            <h3 className="font-sans text-sm font-semibold tracking-normal text-on-surface">{token.name}</h3>
                            <Badge variant={token.is_revoked ? 'info' : 'success'}>
                              {token.is_revoked ? t('settingsUi.revoked') : t('tokens.statusActive')}
                            </Badge>
                          </div>
                          <code className="inline-flex items-center gap-1 mt-1 px-2 py-0.5 bg-surface-container-high text-on-surface text-xs font-mono rounded border ghost-border">
                            {token.token_prefix}...
                          </code>
                          <div className="mt-4 grid grid-cols-2 md:grid-cols-4 gap-4 text-sm">
                            <div>
                              <span className="text-outline">{t('settingsUi.createdLabel')}</span>
                              <p className="font-medium text-on-surface">{formatDate(token.created_at, language)}</p>
                            </div>
                            <div>
                              <span className="text-outline">{t('settingsUi.expiresLabel')}</span>
                              <p className="font-medium text-on-surface">
                                {token.expires_at ? formatDate(token.expires_at, language) : t('settingsUi.neverValue')}
                              </p>
                            </div>
                            <div>
                              <span className="text-outline">{t('settingsUi.usageLabel')}</span>
                              <p className="font-medium text-on-surface">{token.usage_count} requests</p>
                            </div>
                            <div>
                              <span className="text-outline">{t('settingsUi.lastUsedLabel')}</span>
                              <p className="font-medium text-on-surface">
                                {token.last_used_at ? formatDate(token.last_used_at, language) : t('settingsUi.neverValue')}
                              </p>
                            </div>
                          </div>
                        </div>
                        {!token.is_revoked && (
                          <Button
                            onClick={() => setTokenToRevoke(token)}
                            disabled={revokeTokenMutation.isPending}
                            variant="danger-outline"
                            size="sm"
                          >
                            {t('settingsUi.revoke')}
                          </Button>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}

              {/* Setup Instructions - Collapsible */}
              <div className="border-t ghost-border mt-6 pt-4">
                <button
                  onClick={() => setShowSetupInstructions(!showSetupInstructions)}
                  className="flex items-center justify-between w-full text-left"
                >
                  <div className="flex items-center gap-2">
                    <svg className="w-5 h-5 text-on-surface-variant" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        strokeWidth={2}
                        d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
                      />
                    </svg>
                    <span className="font-medium text-on-surface">{t('tokens.setupInstructions')}</span>
                    <span className="text-sm text-on-surface-variant">{t('tokens.setupInstructionsFor')}</span>
                  </div>
                  <svg
                    className={`w-5 h-5 text-outline transition-transform ${showSetupInstructions ? 'rotate-180' : ''}`}
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M19 9l-7 7-7-7" />
                  </svg>
                </button>

                {showSetupInstructions && (
                  <div className="mt-4 space-y-4">
                    <div className="bg-surface-container-low border ghost-border rounded-lg p-4">
                      <h4 className="font-medium text-on-surface mb-2">{t('settings.claudeDesktop')}</h4>
                      <p className="text-sm text-on-surface-variant mb-3">
                        {t('settingsUi.claudeConfigHint')}
                      </p>
                      <pre className="text-xs bg-surface-container-low text-on-surface p-3 rounded overflow-x-auto border ghost-border">
                        {`{
  "mcpServers": {
    "pierre": {
      "command": "npx",
      "args": ["-y", "@anthropic/mcp-client"],
      "env": {
        "MCP_SERVER_URL": "${window.location.origin}/mcp",
        "MCP_TOKEN": "<your-token-here>"
      }
    }
  }
}`}
                      </pre>
                    </div>

                    <div className="bg-surface-container-low border ghost-border rounded-lg p-4">
                      <h4 className="font-medium text-on-surface mb-2">ChatGPT</h4>
                      <p className="text-sm text-on-surface-variant mb-3">{t('settingsUi.chatgptConfigHint')}</p>
                      <pre className="text-xs bg-surface-container-low text-on-surface p-3 rounded overflow-x-auto border ghost-border">
                        {`Server URL: ${window.location.origin}/mcp
Authorization: Bearer <your-token-here>`}
                      </pre>
                    </div>
                  </div>
                )}
              </div>
            </Section>

            {/* Connected Apps Section */}
            <Section title={t('tokens.connectedApps')} description={t('providers.thirdPartyHint')}>
              {showCreateA2AClient ? (
                <CreateA2AClient
                  onSuccess={() => setShowCreateA2AClient(false)}
                  onCancel={() => setShowCreateA2AClient(false)}
                />
              ) : (
                <A2AClientList onCreateClient={() => setShowCreateA2AClient(true)} />
              )}
            </Section>
          </>
        )}

        {activeTab === 'coaching' && (
          <>
            <CoachingPersonaTab />
            <CoachAccessSettings />
          </>
        )}

        {activeTab === 'messaging' && <MessagingSettingsTab />}

        {/* Routines first: what Dravr sends on its own, then the quiet hours
            and limits every notification — a routine's post included — keeps. */}
        {activeTab === 'notifications' && (
          <>
            <RoutinesSettings />
            <NotificationSettingsTab />
          </>
        )}

        {activeTab === 'memory' && <MemoryPanel />}

        {activeTab === 'privacy' && (
          <PrivacySettingsTab
            dataAccessRequest={dataAccessRequest}
            onDataAccessRequestOpened={onDataAccessRequestOpened}
          />
        )}

        {/* About Tab — rows in the order the shared pane declaration holds
            them, so the phone's About screen lists the same four things. */}
        {activeTab === 'about' && (
          <Section title={t('about.title')}>
            <div>
              {settingsPaneSections('about').map((section) => {
                switch (section) {
                  case 'version':
                    return (
                      <div
                        key={section}
                        data-testid="about-section-version"
                        className="flex items-center gap-3 border-t ghost-border-faint py-3 first:border-t-0"
                      >
                        <div className="flex-1">
                          <p className="text-xs text-on-surface-variant">{t('settingsUi.version')}</p>
                          <p className="text-sm text-on-surface font-medium">{APP_VERSION}</p>
                        </div>
                      </div>
                    );
                  case 'help':
                    return (
                      <a
                        key={section}
                        data-testid="about-section-help"
                        href={HELP_URL}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="group flex items-center gap-3 border-t ghost-border-faint py-3 first:border-t-0 transition-colors hover:text-primary"
                      >
                        <div className="flex-1">
                          <p className="text-on-surface font-medium">{t('about.helpCenter')}</p>
                          <p className="text-xs text-on-surface-variant">{t('about.helpHint')}</p>
                        </div>
                        <svg className="w-5 h-5 text-outline group-hover:text-on-surface transition-colors" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 5l7 7-7 7" />
                        </svg>
                      </a>
                    );
                  case 'legal':
                    return (
                      <a
                        key={section}
                        data-testid="about-section-legal"
                        href={LEGAL_URL}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="group flex items-center gap-3 border-t ghost-border-faint py-3 first:border-t-0 transition-colors hover:text-primary"
                      >
                        <div className="flex-1">
                          <p className="text-on-surface font-medium">{t('about.legalDocuments')}</p>
                          <p className="text-xs text-on-surface-variant">{t('about.legalHint')}</p>
                        </div>
                        <svg className="w-5 h-5 text-outline group-hover:text-on-surface transition-colors" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 5l7 7-7 7" />
                        </svg>
                      </a>
                    );
                  default:
                    return null;
                }
              })}
            </div>
          </Section>
        )}

        {/* Account Tab — the cards in the order the shared pane declaration
            holds them, so the phone groups the same five things under Account
            rather than scattering usage and connected apps across a scroll. */}
        {activeTab === 'account' && (
          <>
            {settingsPaneSections('account').map((section) => {
              switch (section) {
                case 'account-status':
                  return (
                      <div key={section} data-testid="account-section-account-status">
                        <Section title={t('profile.accountStatus')}>
                        <div className="space-y-3">
                          <div className="flex justify-between items-center py-2 border-b ghost-border">
                            <span className="text-on-surface-variant">{t('settingsUi.status')}</span>
                            {user?.user_status === 'active' && (
                              <span className="inline-flex items-center gap-1.5 text-sm text-on-surface">
                                <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-success" />
                                {t('common.active')}
                              </span>
                            )}
                          </div>
                          <div className="flex justify-between items-center py-2 border-b ghost-border">
                            <span className="text-on-surface-variant">{t('settingsUi.role')}</span>
                            <span className="text-on-surface" data-testid="account-role">
                              {user && t(ACCOUNT_ROLE_LABEL_KEY[user.role])}
                            </span>
                          </div>
                          <div className="flex justify-between items-center py-2">
                            <span className="text-on-surface-variant">{t('profile.memberSince')}</span>
                            <span className="text-on-surface" data-testid="account-member-since">
                              {user?.created_at
                                ? formatDate(user.created_at, language)
                                : t('settingsUi.unknownDate')}
                            </span>
                          </div>
                        </div>
                        </Section>
                      </div>
                  );
                case 'usage':
                  // Usage quotas are user-facing; an admin has none of their own.
                  return isAdminUser ? null : (
                      <div key={section} data-testid="account-section-usage">
                        <Section title={t('settingsUi.usage')} description={t('account.quotaHint')}>

                        {usageLoading ? (
                          <div className="flex justify-center py-6">
                            <div className="pierre-spinner w-6 h-6"></div>
                          </div>
                        ) : !usageData ? (
                          <p className="text-sm text-outline text-center py-4">{t('account.usageUnavailable')}</p>
                        ) : (
                          <div className="space-y-5">
                            {/* Progress bars */}
                            <div className="space-y-4">
                              {([
                                { label: t('settingsUi.dailyMessages'), counter: usageData.daily.messages },
                                { label: t('settingsUi.dailyTokens'), counter: usageData.daily.tokens, compact: true },
                                { label: t('settingsUi.weeklyMessages'), counter: usageData.weekly.messages },
                              ] as { label: string; counter: LimitCheckResult; compact?: boolean }[]).map(({ label, counter, compact }) => {
                                const pct = counter.limit > 0 ? Math.min((counter.current / counter.limit) * 100, 100) : 0;
                                return (
                                  <div key={label}>
                                    <div className="flex justify-between items-center mb-1.5">
                                      <span className="text-sm font-medium text-on-surface">{label}</span>
                                      <span className="text-sm text-on-surface-variant">
                                        {compact
                                          ? formatCompactNumber(counter.current, t, language)
                                          : formatCount(counter.current, language)}
                                        {' / '}
                                        {compact
                                          ? formatCompactNumber(counter.limit, t, language)
                                          : formatCount(counter.limit, language)}
                                      </span>
                                    </div>
                                    <div className="h-2 bg-surface-container-high rounded-full overflow-hidden">
                                      <div
                                        className={clsx(
                                          'h-full rounded-full transition-all duration-300',
                                          getUsageBarColor(counter.current, counter.limit),
                                        )}
                                        style={{ width: `${pct}%` }}
                                      />
                                    </div>
                                  </div>
                                );
                              })}
                            </div>

                            {/* Reset time */}
                            <p className="text-xs text-outline">
                              {t('frag.dailyLimitsResetAt')}{' '}
                              {formatResetTime(usageData.daily.messages.resets_at, t('settingsUi.midnightUtc'), language)}
                            </p>

                            {/* Resource counts (user-facing only, not shown for admin) */}
                            {!isAdminUser && (
                            <div className="border-t ghost-border pt-4">
                              <div className="grid grid-cols-2 gap-4">
                                <div>
                                  <p className="text-xs text-outline mb-1">{t('settingsUi.agents')}</p>
                                  <p className="text-sm font-medium text-on-surface">
                                    {formatCount(usageData.resources.agents, language)} /{' '}
                                    {formatCount(usageData.resources.max_agents, language)}
                                  </p>
                                </div>
                                <div>
                                  <p className="text-xs text-outline mb-1">{t('settingsUi.conversations')}</p>
                                  <p className="text-sm font-medium text-on-surface">
                                    {formatCount(usageData.resources.conversations, language)} /{' '}
                                    {usageData.resources.max_conversations === 0
                                      ? t('app.unlimited')
                                      : formatCount(usageData.resources.max_conversations, language)}
                                  </p>
                                </div>
                              </div>
                            </div>
                            )}
                          </div>
                        )}
                        </Section>
                      </div>
                  );
                case 'security':
                  return (
                      <div key={section} data-testid="account-section-security">
                        <Section title={t('settingsUi.security')}>
                        <div className="space-y-4">
                          <div>
                            <h3 className="font-medium text-on-surface mb-2">{t('settingsUi.password')}</h3>
                            <p className="text-sm text-on-surface-variant mb-3">{t('password.changeHint')}</p>
                            <Button variant="outline" size="sm" onClick={() => setShowChangePassword(true)}>
                              {t('password.change')}
                            </Button>
                          </div>
                        </div>
                        </Section>
                      </div>
                  );
                case 'connected-mcp-apps':
                  // External OAuth clients (e.g. Claude Desktop) the user approved on
                  // the consent screen. Distinct from the A2A "Connected Apps" card in
                  // the API Tokens pane, which lists self-registered agent clients.
                  return (
                      <div key={section} data-testid="account-section-connected-mcp-apps" className="space-y-10">
                        <Section title={t('tokens.connectedMcpApps')} description={t('tokens.connectedAppsHint')}>

                        {isLoadingConnectedApps ? (
                          <div className="flex justify-center py-8">
                            <div className="pierre-spinner w-6 h-6"></div>
                          </div>
                        ) : connectedAppsError ? (
                          <Alert tone="error" className="border">
                            {describeApiError(connectedAppsError, {
                              t,
                              fallbackKey: 'settingsErr.loadAppsFailed',
                            })}
                          </Alert>
                        ) : connectedApps && connectedApps.length > 0 ? (
                          <div>
                            {connectedApps.map((app) => (
                              <div
                                key={app.id}
                                className="flex items-start justify-between gap-3 border-t ghost-border-faint py-3 first:border-t-0"
                              >
                                <div className="min-w-0">
                                  <p
                                    id={`connected-app-name-${app.id}`}
                                    className={`font-medium break-all ${
                                      app.expires_at && grantHasExpired(app.expires_at)
                                        ? 'text-on-surface-variant'
                                        : 'text-on-surface'
                                    }`}
                                  >
                                    {app.client_name || app.client_id}
                                  </p>
                                  {app.client_host && (
                                    <p className="text-sm text-on-surface-variant break-all">{app.client_host}</p>
                                  )}
                                  <p className="text-sm text-on-surface-variant break-words">
                                    {connectedAppPresetLabel(app.preset, t) ?? app.scope}
                                  </p>
                                  {alwaysAllowed.has(app.client_id) && (
                                    <Badge variant="primary" className="mt-1" data-testid={`connected-app-always-allowed-${app.id}`}>
                                      {t('tokens.connectedAppsAlwaysAllowed')}
                                    </Badge>
                                  )}
                                  <p className="text-xs text-outline mt-1">
                                    {t('app.connectedOn', { date: formatDate(app.granted_at, language) })}
                                  </p>
                                  {app.expires_at && (
                                    grantHasExpired(app.expires_at) ? (
                                      <p
                                        className="text-xs font-medium text-outline"
                                        data-testid={`connected-app-expiry-${app.id}`}
                                        data-expired="true"
                                      >
                                        {t('providers.expired')}
                                      </p>
                                    ) : (
                                      <p className="text-xs text-outline" data-testid={`connected-app-expiry-${app.id}`}>
                                        {t('apiKeys.expiresOn', { date: formatDate(app.expires_at, language) })}
                                      </p>
                                    )
                                  )}
                                  {app.agent_write && (
                                    <p
                                      className="mt-1 text-xs text-on-surface-variant break-words"
                                      data-testid={`connected-app-agent-write-${app.id}`}
                                    >
                                      {t('tokens.connectedAppsAgentWrite')}
                                      {' · '}
                                      {/* A button, not a #anchor link: the app routes on the hash, so
                                          an anchor would leave Settings for Home. */}
                                      <button
                                        type="button"
                                        className="text-primary underline"
                                        onClick={() =>
                                          document
                                            .getElementById(AGENT_PROPOSALS_ANCHOR)
                                            ?.scrollIntoView({ behavior: 'smooth', block: 'start' })
                                        }
                                      >
                                        {t('agentProposals.title')}
                                      </button>
                                    </p>
                                  )}
                                  {app.step_up && (
                                    <div
                                      className="mt-2 flex flex-wrap items-center gap-2"
                                      data-testid={`connected-app-step-up-${app.id}`}
                                    >
                                      <p
                                        id={`connected-app-step-up-text-${app.id}`}
                                        className="text-xs text-on-surface-variant break-words"
                                      >
                                        {t('tokens.connectedAppsStepUpChild', {
                                          time: app.step_up.expires_at
                                            ? formatDateTime(app.step_up.expires_at, language)
                                            : '',
                                        })}
                                      </p>
                                      {stepUpLines(app.step_up, t).map((line) => (
                                        <p
                                          key={line}
                                          className="w-full text-xs text-on-surface-variant break-words"
                                          data-testid={`connected-app-step-up-detail-${app.id}`}
                                        >
                                          {line}
                                        </p>
                                      ))}
                                      <Button
                                        variant="danger-outline"
                                        size="sm"
                                        onClick={() => app.step_up && revokeConnectedAppMutation.mutate([app.step_up.id])}
                                        disabled={revokeConnectedAppMutation.isPending}
                                        data-testid={`connected-app-step-up-revoke-${app.id}`}
                                        aria-describedby={[`connected-app-name-${app.id}`, `connected-app-step-up-text-${app.id}`].join(' ')}
                                      >
                                        {t('settingsUi.revoke')}
                                      </Button>
                                    </div>
                                  )}
                                </div>
                                <Button
                                  variant="danger-outline"
                                  size="sm"
                                  onClick={() => setAppToRevoke(app)}
                                  disabled={revokeConnectedAppMutation.isPending}
                                  className="flex-shrink-0"
                                  aria-describedby={`connected-app-name-${app.id}`}
                                  data-testid={`connected-app-revoke-${app.id}`}
                                >
                                  {t('settingsUi.revoke')}
                                </Button>
                              </div>
                            ))}
                          </div>
                        ) : (
                          <EmptyState>{t('tokens.connectedAppsEmpty')}</EmptyState>
                        )}
                        </Section>
                        <AgentProposalsSection />
                        <StandingPoliciesSection />
                        <GrantHistorySection grants={connectedApps ?? []} policies={standingPolicies ?? []} />
                      </div>
                  );
                case 'sign-out':
                  return (
                      <div key={section} data-testid="account-section-sign-out">
                        <Section title={t('account.dangerZone')}>
                        <div className="space-y-4">
                          <div>
                            <h3 className="font-medium text-on-surface mb-2">{t('account.signOut')}</h3>
                            <p className="text-sm text-on-surface-variant mb-3">{t('account.signOutHint')}</p>
                            <Button variant="secondary" size="sm" onClick={logout}>
                              {t('account.signOut')}
                            </Button>
                          </div>
                        </div>
                        </Section>
                      </div>
                  );
                default:
                  return null;
              }
            })}
          </>
        )}
      </div>

      {/* Change Password Modal */}
      <Modal
        isOpen={showChangePassword}
        onClose={() => {
          setShowChangePassword(false);
          setCurrentPassword('');
          setNewPassword('');
          setConfirmPassword('');
          setPasswordMessage(null);
        }}
        title={t('password.change')}
        size="sm"
        footer={
          <ModalActions>
            <Button
              variant="secondary"
              onClick={() => {
                setShowChangePassword(false);
                setCurrentPassword('');
                setNewPassword('');
                setConfirmPassword('');
                setPasswordMessage(null);
              }}
            >
              {t('settingsUi.cancel')}
            </Button>
            <Button
              variant="gradient"
              onClick={handleChangePassword}
              loading={changePasswordMutation.isPending}
              disabled={!currentPassword || !newPassword || !confirmPassword}
            >
              {t('password.update')}
            </Button>
          </ModalActions>
        }
      >
        <div className="space-y-4">
          {passwordMessage && (
            <Alert tone={passwordMessage.type} className="border">
              {passwordMessage.text}
            </Alert>
          )}
          <Input
            variant="dark"
            label={t('password.current')}
            type="password"
            value={currentPassword}
            onChange={(e) => setCurrentPassword(e.target.value)}
            placeholder={t('password.currentPlaceholder')}
          />
          <Input
            variant="dark"
            label={t('password.new')}
            type="password"
            value={newPassword}
            onChange={(e) => setNewPassword(e.target.value)}
            placeholder={t('password.newPlaceholder')}
            helpText={t('frag.passwordMinHint', { n: MIN_PASSWORD_LENGTH })}
          />
          <Input
            variant="dark"
            label={t('password.confirm')}
            type="password"
            value={confirmPassword}
            onChange={(e) => setConfirmPassword(e.target.value)}
            placeholder={t('password.confirmPlaceholder')}
            error={confirmPassword && newPassword !== confirmPassword ? t('settingsErr.passwordMismatch') : undefined}
          />
        </div>
      </Modal>

      {/* Delete Provider Confirmation Dialog */}
      <ConfirmDialog
        isOpen={!!providerToDelete}
        onClose={() => setProviderToDelete(null)}
        onConfirm={() => providerToDelete && deleteMutation.mutate(providerToDelete)}
        title={t('credentials.remove')}
        message={t('app.confirmRemoveProviderCredsWeb', { provider: getProviderInfo(providerToDelete || '').name })}
        confirmLabel={t('app.remove')}
        variant="danger"
        isLoading={deleteMutation.isPending}
      />

      {/* Revoke Token Confirmation */}
      <ConfirmDialog
        isOpen={tokenToRevoke !== null}
        onClose={() => setTokenToRevoke(null)}
        onConfirm={() => tokenToRevoke && revokeTokenMutation.mutate(tokenToRevoke.id)}
        title={t('tokens.revoke')}
        message={t('app.confirmRevokeTokenWeb', { token: tokenToRevoke?.name ?? '' })}
        confirmLabel={t('app.revokeTokenTitle')}
        cancelLabel={t('common.cancel')}
        variant="danger"
        isLoading={revokeTokenMutation.isPending}
      />

      {/* Revoke Connected App Confirmation */}
      <ConfirmDialog
        isOpen={appToRevoke !== null}
        onClose={() => setAppToRevoke(null)}
        onConfirm={() =>
          appToRevoke &&
          revokeConnectedAppMutation.mutate([appToRevoke.id], { onSuccess: () => setAppToRevoke(null) })
        }
        title={t('tokens.revokeAccess')}
        message={t('app.confirmRevokeAppAccess', { app: appToRevoke?.client_name || appToRevoke?.client_id || '' })}
        confirmLabel={t('app.revoke')}
        variant="danger"
        isLoading={revokeConnectedAppMutation.isPending}
      />

      {/* Disconnect Fitness Provider Confirmation */}
      <ConfirmDialog
        isOpen={providerToDisconnect !== null}
        onClose={() => setProviderToDisconnect(null)}
        onConfirm={() => providerToDisconnect && handleDisconnectProvider(providerToDisconnect.id, providerToDisconnect.name)}
        title={t('providers.disconnectProvider')}
        message={t('app.confirmDisconnect', { provider: providerToDisconnect?.name ?? '' })}
        confirmLabel={t('app.disconnect')}
        variant="danger"
        isLoading={isDisconnecting}
      />

      <ProviderNoticeDialog
        provider={noticeProvider}
        onCancel={() => setNoticeProvider(null)}
        onAccept={() => {
          const accepted = noticeProvider;
          setNoticeProvider(null);
          if (accepted) handleConnectProvider(accepted, true);
        }}
      />

      {ownAppSetup && (
        <OAuthAppSetupModal
          isOpen
          onClose={() => setOwnAppSetup(null)}
          onSaved={() => {
            setOwnAppSetup(null);
            startOAuthConnect({ ...ownAppSetup.provider, own_app_required: false }, ownAppSetup.consents);
          }}
          provider={ownAppSetup.provider.provider}
          displayName={ownAppSetup.provider.display_name}
          devPortalUrl={ownAppSetup.devPortalUrl}
          callbackUrl={ownAppSetup.provider.oauth_callback_url}
        />
      )}

      {/* The provider's own account sign-in */}
      <SciotteLoginModal
        isOpen={signIn !== null}
        onClose={() => setSignIn(null)}
        onConnected={() => {
          refetchProviders();
          setSignIn(null);
        }}
        target={signIn?.target ?? 'strava'}
        consentRequired={signIn?.consentRequired ?? false}
        historyMode={signIn?.historyMode ?? false}
        onFallBackToOAuth={signIn?.fallback ? fallBackToOAuth(signIn.fallback, signIn.consents) : undefined}
        consents={signIn?.consents}
        extensionFirst={signIn ? signInStartsWithExtension(cardForSlug(signIn.target, fitnessProviders)) : true}
      />

      {consentCard && (
        <Suspense fallback={null}>
          <ConnectConsentDialog
            open
            consents={connectConsentsFor(consentCard.provider)}
            onCancel={() => setConsentCard(null)}
            onContinue={(keys) => {
              setConsentCard(null);
              startCardConnect(consentCard, keys);
            }}
          />
        </Suspense>
      )}

      {/* Intervals.icu: the authorization when offered, and the API-key form */}
      <IntervalsIcuLinkModal
        isOpen={intervalsModal !== null}
        onClose={() => setIntervalsModal(null)}
        onAuthorize={
          intervalsModal?.offersAuthorize
            ? () => {
                setIntervalsModal(null);
                handleConnectProvider('intervals_icu');
              }
            : undefined
        }
        replacesAuthorization={intervalsModal?.replacesAuthorization ?? false}
        onConnected={() => {
          refetchProviders();
          setIntervalsModal(null);
        }}
      />
    </div>
  );
}
