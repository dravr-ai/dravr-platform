// ABOUTME: Unit tests for the UserSettings component
// ABOUTME: Tests tab navigation, profile display, change password modal, and about tab
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render, screen, act, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import UserSettings from '../UserSettings';
import { ThemeProvider } from '../../hooks/useTheme';
import { ToastProvider } from '../ui';
import { userApi } from '../../services/api';
import { i18n } from '@pierre/i18n';
import { OAUTH_RESULT_FRESH_MS, OAUTH_RESULT_KEY } from '../../utils/oauthReturn';
import type { HistoryState } from '@pierre/shared-types';

// Mock lazy-loaded components
vi.mock('../A2AClientList', () => ({
  default: () => <div data-testid="a2a-client-list">A2A Clients</div>,
}));

vi.mock('../CreateA2AClient', () => ({
  default: () => (
    <div data-testid="create-a2a-client">Create A2A Client</div>
  ),
}));

vi.mock('../MessagingSettingsTab', () => ({
  default: () => <div data-testid="messaging-settings">Messaging Settings</div>,
}));

vi.mock('../../hooks/useUsageStatus', () => ({
  useUsageStatus: () => ({
    data: {
      daily: {
        messages: { allowed: true, current: 42, limit: 100, warning: false, burst_zone: false, resets_at: '2026-02-19T05:00:00Z' },
        tokens: { allowed: true, current: 145000, limit: 500000, warning: false, burst_zone: false, resets_at: '2026-02-19T05:00:00Z' },
        tool_calls: { allowed: true, current: 10, limit: 50, warning: false, burst_zone: false, resets_at: '2026-02-19T05:00:00Z' },
      },
      weekly: {
        messages: { allowed: true, current: 200, limit: 500, warning: false, burst_zone: false, resets_at: '2026-02-24T05:00:00Z' },
        tokens: { allowed: true, current: 900000, limit: 2000000, warning: false, burst_zone: false, resets_at: '2026-02-24T05:00:00Z' },
        tool_calls: { allowed: true, current: 40, limit: 200, warning: false, burst_zone: false, resets_at: '2026-02-24T05:00:00Z' },
      },
      resources: {
        conversations: 5,
        max_conversations: 10,
        agents: 2,
        max_agents: 3,
      },
    },
    isLoading: false,
    error: null,
    level: 'none',
    sendDisabled: false,
    message: '',
    resetsAt: '',
    triggerCounter: null,
    invalidate: vi.fn(),
  }),
}));

// Default: API Tokens flag enabled so existing assertions still find the tab.
// Specific tests can re-mock with `vi.doMock` if they want the flag off.
vi.mock('../../hooks/useFeatureFlags', () => ({
  useFeatureFlags: () => ({
    flags: { api_tokens: true, billing_header: false },
    known: [],
    isLoading: false,
    isError: false,
  }),
  FEATURE_KEYS: { apiTokens: 'api_tokens', billingHeader: 'billing_header' },
}));

// Mock auth context
vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({
    user: {
      id: 'user-1',
      email: 'test@pierre.dev',
      display_name: 'Test User',
      is_admin: false,
      role: 'user',
      tier: 'free',
      user_status: 'active',
      created_at: '2024-06-15T10:00:00Z',
    },
    logout: vi.fn(),
    isAuthenticated: true,
    isLoading: false,
  }),
}));

// OAuth spies shared with the Data Providers tests below.
const authorizeUrl = vi.fn((provider: string) => `/api/oauth/authorize/${provider}`);
const getProvidersStatus = vi.fn().mockResolvedValue({ providers: [] });
const disconnectProvider = vi.fn().mockResolvedValue(undefined);
const withdrawAiConsent = vi.fn().mockResolvedValue(undefined);
const listConnectedApps = vi.fn().mockResolvedValue([]);
const getImports = vi.fn().mockResolvedValue({ imports: [] });
const revokeConnectedApp = vi.fn().mockResolvedValue(undefined);
const listStandingPolicies = vi.fn().mockResolvedValue([]);
const removeStandingPolicy = vi.fn().mockResolvedValue(undefined);
const listGrantReceipts = vi.fn().mockResolvedValue([]);

// Mock API service - factory must be self-contained (vi.mock is hoisted)
// The proposals section in Connected apps reads its own lazy module.
vi.mock('../../services/api/agentProposals', () => ({
  agentProposalsApi: {
    list: vi.fn().mockResolvedValue([]),
    review: vi.fn().mockResolvedValue({ decided: [], reviewState: 'confirmed' }),
  },
}));

vi.mock('../../services/api', () => ({
  userApi: {
    updateTheme: vi.fn().mockResolvedValue(undefined),
    getStats: vi.fn().mockResolvedValue({ connected_providers: 2, days_active: 45 }),
    getOAuthApps: vi.fn().mockResolvedValue({ apps: [] }),
    getMcpTokens: vi.fn().mockResolvedValue({ tokens: [] }),
    changePassword: vi.fn().mockResolvedValue({ message: 'Password changed successfully' }),
    getLlmSettings: vi.fn().mockResolvedValue({
      providers: [],
      user_credentials: [],
      system_provider: {
        name: 'copilot_headless',
        display_name: 'Copilot Headless',
        model: 'claude-sonnet-5',
      },
    }),
    updateProfile: vi.fn().mockResolvedValue({
      message: 'Profile updated',
      user: { id: 'user-1', email: 'test@pierre.dev', display_name: 'Test User' },
    }),
  },
  oauthApi: {
    getProvidersStatus: (...args: unknown[]) => getProvidersStatus(...args),
    authorizeUrl: (...args: unknown[]) => authorizeUrl(...args),
    disconnectProvider: (...args: unknown[]) => disconnectProvider(...args),
    withdrawAiConsent: (...args: unknown[]) => withdrawAiConsent(...args),
    disconnectIntervalsIcu: vi.fn().mockResolvedValue(undefined),
    listConnectedApps: (...args: unknown[]) => listConnectedApps(...args),
    revokeConnectedApp: (...args: unknown[]) => revokeConnectedApp(...args),
    listStandingPolicies: (...args: unknown[]) => listStandingPolicies(...args),
    removeStandingPolicy: (...args: unknown[]) => removeStandingPolicy(...args),
    listGrantReceipts: (...args: unknown[]) => listGrantReceipts(...args),
  },
  pierreApi: {
    adapter: {
      authStorage: {
        setUser: vi.fn().mockResolvedValue(undefined),
        getUser: vi.fn().mockResolvedValue(null),
        clear: vi.fn().mockResolvedValue(undefined),
      },
    },
    user: {
      getOAuthApps: vi.fn().mockResolvedValue({ apps: [] }),
      registerOAuthApp: vi.fn(),
      deleteOAuthApp: vi.fn(),
      createMcpToken: vi.fn(),
      revokeMcpToken: vi.fn(),
    },
  },
  importsApi: {
    getImports: (...args: unknown[]) => getImports(...args),
  },
  // Read by the shared hook bindings at import; this spec asserts nothing they fetch.
  notificationsApi: {},
}));

// Render the sign-in modal as a testid carrying its target so a fallback that
// opens it (target="strava") is observable.
vi.mock('../SciotteLoginModal', () => ({
  default: ({
    isOpen,
    target,
    consentRequired,
    historyMode,
    onFallBackToOAuth,
    consents,
  }: {
    isOpen: boolean;
    target: string;
    consentRequired?: boolean;
    historyMode?: boolean;
    onFallBackToOAuth?: () => void;
    consents?: readonly string[];
  }) =>
    isOpen ? (
      <div
        data-testid="sciotte-modal"
        data-consent={String(Boolean(consentRequired))}
        data-consents={(consents ?? []).join(',')}
        data-history-mode={String(Boolean(historyMode))}
      >
        {target}
        {/* What a sign-in that could not complete does, when the card offers it. */}
        {onFallBackToOAuth && (
          <button type="button" data-testid="sign-in-unavailable" onClick={onFallBackToOAuth}>
            unavailable
          </button>
        )}
      </div>
    ) : null,
}));

// The own-app setup, reduced to the callback it shows and the Save that
// resumes the connect; its own form is OAuthAppSetupModal.test.tsx's.
vi.mock('../OAuthAppSetupModal', () => ({
  default: ({ callbackUrl, onSaved }: { callbackUrl?: string; onSaved: () => void }) => (
    <div data-testid="own-app-setup">
      {callbackUrl}
      <button type="button" onClick={onSaved}>
        own-app-save
      </button>
    </div>
  ),
}));

function renderUserSettings(props: Parameters<typeof UserSettings>[0] = {}) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });

  return render(
    <QueryClientProvider client={queryClient}>
      <ThemeProvider>
        <ToastProvider>
          <UserSettings {...props} />
        </ToastProvider>
      </ThemeProvider>
    </QueryClientProvider>
  );
}

// A connect leaves for the provider in this tab, so `location.assign` is the
// navigation to assert; `window.open` is stubbed only to prove no new tab opens.
function stubConnectNavigation() {
  const assign = vi.fn();
  vi.stubGlobal('location', { ...window.location, assign });
  vi.stubGlobal('open', vi.fn());
  return assign;
}

// A Garmin connect asks its offered consents first (ConnectConsentDialog);
// Continue goes on with none ticked, as the athlete may.
async function continueConsents(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByTestId('connect-consent-continue'));
}

describe('UserSettings Component', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    // clearAllMocks keeps implementations: a test that set its own list hands
    // the next one the empty default back.
    listConnectedApps.mockResolvedValue([]);
    listStandingPolicies.mockResolvedValue([]);
    listGrantReceipts.mockResolvedValue([]);
  });

  // A connect's result outlives the test that left it (a grant is left in
  // place for the open thread), and so do the navigation stubs.
  afterEach(() => {
    localStorage.removeItem(OAUTH_RESULT_KEY);
    sessionStorage.clear();
    vi.unstubAllGlobals();
  });

  // These assert translated copy rather than English chrome, which is the
  // point of them: they are the one unit-level proof that a component renders
  // through the corpus at all. The suite as a whole pins English, so this
  // block states the locale it means to exercise instead of inheriting it.
  describe('Appearance', () => {
    beforeEach(async () => {
      await i18n.changeLanguage('fr');
    });

    afterEach(async () => {
      await i18n.changeLanguage('en');
    });

    // The badge printed the wire value, "Active", in every language.
    it('names the account status in the athlete\'s language', async () => {
      await act(async () => {
        renderUserSettings();
      });
      expect(screen.getByText('Actif')).toBeInTheDocument();
      expect(screen.queryByText('Active')).toBeNull();
    });

    it('renders the theme toggle on the Profile tab and flips the scheme', async () => {
      const user = userEvent.setup();
      localStorage.removeItem('dravr.theme');

      await act(async () => {
        renderUserSettings();
      });

      // The provider defaults new visitors to dark, so the control offers light.
      // Chrome renders in French because this block selects `fr` above.
      expect(screen.getByText('Apparence')).toBeInTheDocument();
      expect(screen.getByText('Tu utilises le mode sombre.')).toBeInTheDocument();
      expect(document.documentElement.classList.contains('dark')).toBe(true);

      const toggle = screen.getByRole('button', { name: 'Passer au mode clair' });
      await user.click(toggle);

      await waitFor(() => {
        expect(screen.getByText('Tu utilises le mode clair.')).toBeInTheDocument();
      });
      expect(document.documentElement.classList.contains('dark')).toBe(false);
      expect(localStorage.getItem('dravr.theme')).toBe('light');
      expect(
        screen.getByRole('button', { name: 'Passer au mode sombre' }),
      ).toBeInTheDocument();

      // The flip is also pushed to the account so other devices follow.
      expect(userApi.updateTheme).toHaveBeenCalledTimes(1);
      expect(userApi.updateTheme).toHaveBeenCalledWith('light');
    });

    it('keeps the local flip and shows a toast when the server write fails', async () => {
      const user = userEvent.setup();
      localStorage.removeItem('dravr.theme');
      vi.mocked(userApi.updateTheme).mockRejectedValueOnce(new Error('offline'));

      await act(async () => {
        renderUserSettings();
      });

      const toggle = screen.getByRole('button', { name: 'Passer au mode clair' });
      await user.click(toggle);

      // The theme still flipped locally — the write is fire-and-forget.
      await waitFor(() => {
        expect(screen.getByText('Tu utilises le mode clair.')).toBeInTheDocument();
      });
      expect(localStorage.getItem('dravr.theme')).toBe('light');
      expect(userApi.updateTheme).toHaveBeenCalledWith('light');

      // And the failure surfaced as an error toast.
      await waitFor(() => {
        expect(
          screen.getByText(
            'Le thème a changé ici, mais la préférence n’a pas pu être enregistrée sur ton compte. Réessaie.',
          ),
        ).toBeInTheDocument();
      });
    });

    it('mounts the language switcher next to the theme control', async () => {
      await act(async () => {
        renderUserSettings();
      });

      // The switcher shipped on both clients and was reachable from neither.
      // This asserts it has a home: remove the mount and the language a user
      // reads the app in — and the language their agent answers in — becomes
      // unchangeable again.
      const select = screen.getByLabelText('Choisir la langue');
      expect(select).toBeInTheDocument();
      expect(select).toHaveValue('fr');
      expect(
        screen.getByText("L’interface et les réponses de ton agent suivent toutes deux ce réglage."),
      ).toBeInTheDocument();
      expect(screen.getByRole('option', { name: '🇩🇪 Deutsch' })).toBeInTheDocument();
      expect(screen.getByRole('option', { name: '🇵🇹 Português' })).toBeInTheDocument();
    });
  });

  describe('Tab Navigation', () => {
    it('should render settings tab bar with all tabs', async () => {
      await act(async () => {
        renderUserSettings();
      });

      expect(screen.getByText('Profile')).toBeInTheDocument();
      // Data Providers moved out of Settings into a top-level sidebar tab.
      expect(screen.queryByText('Data Providers')).not.toBeInTheDocument();
      expect(screen.getByText('MCP tokens')).toBeInTheDocument();
      // The per-athlete AI-provider pane is gone: nobody brings their own key,
      // and the pane stored one while changing nothing about the coaching.
      expect(screen.queryByText('AI Settings')).not.toBeInTheDocument();
      expect(screen.getByText('Messaging')).toBeInTheDocument();
      expect(screen.getByText('About')).toBeInTheDocument();
      expect(screen.getByText('Account')).toBeInTheDocument();
    });

    it('should start on Profile tab by default', async () => {
      await act(async () => {
        renderUserSettings();
      });

      // Profile tab should show user display name and email
      expect(screen.getByText('Test User')).toBeInTheDocument();
      expect(screen.getAllByText('test@pierre.dev').length).toBeGreaterThan(0);
    });

    it('should switch to About tab when clicked', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('About'));

      await waitFor(() => {
        expect(screen.getByText('Version')).toBeInTheDocument();
        expect(screen.getByText('1.0.0')).toBeInTheDocument();
      });
    });

    it('should switch to Account tab when clicked', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Danger Zone')).toBeInTheDocument();
      });
    });
  });

  describe('Profile Tab', () => {
    it('should display the initials avatar on the tint, with no gradient ring', async () => {
      await act(async () => {
        renderUserSettings();
      });

      // Boreal v2.1: a 40px initials avatar on primary-container; the v2
      // gradient ring is gone with the rest of the hero-gradient decoration.
      const avatar = document.querySelector('.rounded-full.bg-primary-container');
      expect(avatar).toBeInTheDocument();
      expect(document.querySelector('.bg-gradient-to-br')).not.toBeInTheDocument();
    });

    it('should display user stats', async () => {
      await act(async () => {
        renderUserSettings();
      });

      await waitFor(() => {
        expect(screen.getByText('Connected Providers')).toBeInTheDocument();
        expect(screen.getByText('Days Active')).toBeInTheDocument();
      });
    });

    it('should show display name input', async () => {
      await act(async () => {
        renderUserSettings();
      });

      const displayNameInput = screen.getByLabelText('Display Name');
      expect(displayNameInput).toBeInTheDocument();
      expect(displayNameInput).toHaveValue('Test User');
    });
  });

  describe('About Tab', () => {
    it('should show version, the model answering, help and legal links', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('About'));

      await waitFor(() => {
        expect(screen.getByText('Version')).toBeInTheDocument();
        expect(screen.getByText('1.0.0')).toBeInTheDocument();
        expect(screen.getByText('Help Center')).toBeInTheDocument();
        // "Terms & Privacy" sat one row from the "Privacy & Data" pane and
        // went somewhere else entirely. The document says it is a document.
        expect(screen.getByText('Legal documents')).toBeInTheDocument();
        expect(screen.queryByText('Terms & Privacy')).not.toBeInTheDocument();
      });
    });

    it('names no model in About: which one answers is an admin reading (carnet#1147)', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('About'));

      await waitFor(() => {
        expect(screen.getByText('Version')).toBeInTheDocument();
      });
      expect(screen.queryByTestId('about-section-coach-model')).not.toBeInTheDocument();
      expect(screen.queryByText(/claude-sonnet-5/)).not.toBeInTheDocument();
      expect(screen.queryByLabelText('API Key')).not.toBeInTheDocument();
    });

    it('sends help and legal to a page that answers', async () => {
      // Help is the docs hub; legal is the privacy policy, which links the
      // terms, so one row reaches both documents.
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('About'));

      await waitFor(() => {
        expect(screen.getByTestId('about-section-help')).toHaveAttribute(
          'href',
          'https://dravr.ai/docs',
        );
      });
      expect(screen.getByTestId('about-section-legal')).toHaveAttribute(
        'href',
        'https://dravr.ai/privacy',
      );
    });
  });

  describe('Account Tab', () => {
    // A test that pins the clock for a grant's expiry hands it back.
    afterEach(() => {
      vi.mocked(Date.now).mockRestore?.();
    });

    // The Account pane's Connected apps and the privacy pane's access feed
    // share one key and one revoke (carnet#1543): revoking here rereads the
    // list through that key, so the app leaves.
    it('revokes a connected app through the shared revoke, and the reread list drops it', async () => {
      const user = userEvent.setup();
      const claude = {
        id: 'g1',
        client_id: 'client-claude',
        client_name: 'Claude',
        client_host: 'claude.ai',
        scope: 'fitness:read',
        granted_at: '2026-11-01T10:00:00Z',
        preset: null,
        max_tier: null,
        expires_at: null,
      };
      listConnectedApps.mockResolvedValueOnce([claude]).mockResolvedValue([]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const section = await screen.findByTestId('account-section-connected-mcp-apps');
      await waitFor(() => expect(within(section).getByText('Claude')).toBeInTheDocument());
      await user.click(within(section).getByRole('button', { name: 'Revoke' }));
      await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Revoke' }));

      await waitFor(() => expect(revokeConnectedApp).toHaveBeenCalledWith('g1'));
      await waitFor(() => expect(within(section).queryByText('Claude')).not.toBeInTheDocument());
      expect(listConnectedApps).toHaveBeenCalledTimes(2);
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });

    // carnet#1544: the apps the athlete always allows, each with Stop, and a
    // mark on their Connected-apps rows.
    it('lists the always-allowed apps, marks their rows, and stops a policy', async () => {
      const user = userEvent.setup();
      const grant = {
        id: 'g1',
        client_id: 'client-coach',
        client_name: 'Coach app',
        client_host: 'coach.example',
        scope: 'fitness:read',
        granted_at: '2026-11-01T10:00:00Z',
        preset: 'training_coach',
        max_tier: 'T1',
        expires_at: null,
      };
      const policy = {
        id: 'p1',
        client_id: 'client-coach',
        client_name: 'Coach app',
        client_host: 'coach.example',
        preset: 'training_coach',
        created_at: '2026-11-02T10:00:00Z',
      };
      listConnectedApps.mockResolvedValue([grant]);
      listStandingPolicies.mockResolvedValueOnce([policy]).mockResolvedValue([]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const policies = await screen.findByTestId('standing-policies');
      const row = await within(policies).findByTestId('standing-policy-p1');
      expect(row).toHaveTextContent('Coach app');
      expect(row).toHaveTextContent(i18n.t('tokens.connectedAppsPresetTrainingCoach'));
      expect(row).toHaveTextContent(i18n.t('tokens.standingPolicySince', { date: 'Nov 2, 2026' }));
      expect(await screen.findByTestId('connected-app-always-allowed-g1')).toHaveTextContent(
        i18n.t('tokens.connectedAppsAlwaysAllowed'),
      );

      await user.click(
        within(policies).getByRole('button', { name: i18n.t('tokens.standingPolicyStopLabel', { app: 'Coach app' }) }),
      );
      const confirm = screen.getByRole('dialog');
      expect(confirm).toHaveTextContent(i18n.t('tokens.standingPolicyStopConfirm', { app: 'Coach app' }));
      await user.click(within(confirm).getByRole('button', { name: i18n.t('tokens.standingPolicyStop') }));

      await waitFor(() => expect(removeStandingPolicy).toHaveBeenCalledWith('p1'));
      expect(await within(policies).findByText(i18n.t('tokens.standingPoliciesEmpty'))).toBeInTheDocument();
      expect(screen.queryByTestId('connected-app-always-allowed-g1')).not.toBeInTheDocument();
      expect(revokeConnectedApp).not.toHaveBeenCalled();
    });

    // A revoke also ends the app's standing policies on the server, so the
    // shared revoke rereads them: the app leaves "Always allowed" and its mark goes.
    it('revokes an always-allowed app with the plain confirmation, and its policy leaves the list', async () => {
      const user = userEvent.setup();
      const grant = {
        id: 'g1',
        client_id: 'client-coach',
        client_name: 'Coach app',
        client_host: 'coach.example',
        scope: 'fitness:read',
        granted_at: '2026-11-01T10:00:00Z',
        preset: 'training_coach',
        max_tier: 'T1',
        expires_at: null,
      };
      const policy = {
        id: 'p1',
        client_id: 'client-coach',
        client_name: 'Coach app',
        client_host: 'coach.example',
        preset: 'training_coach',
        created_at: '2026-11-02T10:00:00Z',
      };
      listConnectedApps.mockResolvedValue([grant]);
      listStandingPolicies.mockResolvedValue([policy]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const policies = await screen.findByTestId('standing-policies');
      await within(policies).findByTestId('standing-policy-p1');
      const section = screen.getByTestId('account-section-connected-mcp-apps');
      await user.click(within(section).getByRole('button', { name: i18n.t('settingsUi.revoke') }));
      const dialog = screen.getByRole('dialog');
      expect(dialog).toHaveTextContent(i18n.t('app.confirmRevokeAppAccess', { app: 'Coach app' }));

      // The server ended the grant and the policy with it.
      listConnectedApps.mockResolvedValue([]);
      listStandingPolicies.mockResolvedValue([]);
      await user.click(within(dialog).getByRole('button', { name: i18n.t('app.revoke') }));

      await waitFor(() => expect(revokeConnectedApp).toHaveBeenCalledWith('g1'));
      expect(await within(policies).findByText(i18n.t('tokens.standingPoliciesEmpty'))).toBeInTheDocument();
      expect(screen.queryByTestId('connected-app-always-allowed-g1')).not.toBeInTheDocument();
      expect(removeStandingPolicy).not.toHaveBeenCalled();
    });

    it('lists the consent history by app and outcome, a deleted app by its id, and pages older receipts', async () => {
      const user = userEvent.setup();
      const receipt = (id: string, event: string, actor: string, clientId: string, approval = {}) => ({
        id,
        client_grant_id: `grant-${id}`,
        event,
        actor,
        at: '2026-11-20T10:00:00Z',
        payload: { grant: { client_id: clientId }, approval: { actor, ...approval } },
        payload_sha256: 'ab',
        jws: null,
        logged_at: null,
      });
      listConnectedApps.mockResolvedValue([
        {
          id: 'g1',
          client_id: 'client-coach',
          client_name: 'Coach app',
          client_host: null,
          scope: 'fitness:read',
          granted_at: '2026-11-01T10:00:00Z',
          preset: null,
          max_tier: null,
          expires_at: null,
        },
      ]);
      const firstPage = [
        receipt('r1', 'issue', 'auto', 'client-coach', { standing_policy_ref: { id: 'p1' } }),
        receipt('r2', 'revoke', 'client', 'client-gone'),
        ...Array.from({ length: 48 }, (_, n) => receipt(`f${n}`, 'issue', 'user', 'client-coach')),
      ];
      listGrantReceipts.mockImplementation(async (page?: { offset?: number }) =>
        (page?.offset ?? 0) === 0 ? firstPage : [receipt('r99', 'expire', 'auto', 'client-coach')],
      );

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const history = await screen.findByTestId('grant-history');
      const renewed = await within(history).findByTestId('grant-receipt-r1');
      expect(renewed).toHaveTextContent('Coach app');
      expect(renewed).toHaveTextContent(i18n.t('tokens.grantEventRenewed'));
      const ended = within(history).getByTestId('grant-receipt-r2');
      expect(ended).toHaveTextContent('client-gone');
      expect(ended).toHaveTextContent(i18n.t('tokens.grantEventEndedByApp'));
      expect(listGrantReceipts).toHaveBeenCalledWith({ limit: 50, offset: 0 });

      await user.click(within(history).getByTestId('grant-history-older'));
      expect(await within(history).findByTestId('grant-receipt-r99')).toHaveTextContent(
        i18n.t('tokens.grantEventExpired'),
      );
      expect(listGrantReceipts).toHaveBeenCalledWith({ limit: 50, offset: 50 });
      // The older page is not full, so nothing older is offered.
      expect(within(history).queryByTestId('grant-history-older')).not.toBeInTheDocument();
    });

    it('should display member since date', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        // The created_at is 2024-06-15 which formats to "Jun 15, 2024"
        expect(screen.getByText('Jun 15, 2024')).toBeInTheDocument();
      });
    });

    // carnet#683: the role printed the wire value capitalised ("User") and the
    // date went through a fixed English pattern, so French chrome read English.
    it('writes the role, the member-since date and the usage counts in French', async () => {
      await i18n.changeLanguage('fr');
      try {
        await act(async () => {
          renderUserSettings({ initialTab: 'account' });
        });

        await waitFor(() => {
          expect(screen.getByTestId('account-role')).toHaveTextContent('Utilisateur');
        });
        expect(screen.getByTestId('account-member-since')).toHaveTextContent('15 juin 2024');
        expect(screen.queryByText('Jun 15, 2024')).not.toBeInTheDocument();
        expect(screen.getByText(/145,0\s?k/)).toBeInTheDocument();
      } finally {
        await i18n.changeLanguage('en');
      }
    });

    it("says when a connected app's grant expires, and nothing of expiry for one that never does", async () => {
      // Before the grant's end, so it reads as live.
      vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-08-15T00:00:00Z'));
      const grant = {
        id: 'grant-1',
        client_id: 'mcp_client_0123456789abcdef',
        client_name: 'Sleep coach app',
        client_host: 'coach.example',
        scope: 'fitness:read',
        granted_at: '2026-08-01T10:00:00Z',
        preset: 'sleep_coach',
        max_tier: 'T1',
        expires_at: '2026-09-01T10:00:00Z',
      };
      listConnectedApps.mockResolvedValueOnce([
        grant,
        { ...grant, id: 'grant-2', client_name: 'Plain app', preset: null, max_tier: null, expires_at: null },
      ]);
      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      expect(await screen.findByTestId('connected-app-expiry-grant-1')).toHaveTextContent(
        i18n.t('apiKeys.expiresOn', { date: 'Sep 1, 2026' }),
      );
      expect(screen.getByText('Plain app')).toBeInTheDocument();
      expect(screen.queryByTestId('connected-app-expiry-grant-2')).not.toBeInTheDocument();
      // A preset grant is named by its preset, a plain one by its scope.
      const sleep = i18n.t('tokens.connectedAppsPresetSleepCoach');
      expect(sleep).not.toEqual('tokens.connectedAppsPresetSleepCoach');
      expect(screen.getByText(sleep)).toBeInTheDocument();
      expect(screen.getByText('fitness:read')).toBeInTheDocument();
    });

    // A one-off T2 question (a step-up child) is listed under its app and
    // revoked alone, by its own id; the app stands (carnet#1544 slice 4b).
    it('lists a one-off question under its app and revokes it alone', async () => {
      const user = userEvent.setup();
      const app = {
        id: 'parent-1',
        client_id: 'client-claude',
        client_name: 'Claude',
        client_host: 'claude.ai',
        scope: 'fitness:read',
        granted_at: '2026-11-01T10:00:00Z',
        preset: 'training_coach',
        max_tier: 'T1',
        expires_at: null,
        step_up: { id: 'child-1', expires_at: '2026-11-25T11:00:00Z' },
      };
      listConnectedApps.mockResolvedValueOnce([app]).mockResolvedValue([{ ...app, step_up: null }]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const line = await screen.findByTestId('connected-app-step-up-parent-1');
      const worded = i18n.t('tokens.connectedAppsStepUpChild', { time: 'TIME' });
      expect(worded).not.toEqual('tokens.connectedAppsStepUpChild');
      expect(line).toHaveTextContent(worded.split('TIME')[0].trim());
      // Two Revoke buttons share a row: each says which it ends to a screen reader.
      const childRevoke = screen.getByTestId('connected-app-step-up-revoke-parent-1');
      expect(childRevoke).toHaveAccessibleDescription(expect.stringContaining('Claude'));
      expect(childRevoke).toHaveAccessibleDescription(expect.stringContaining(worded.split('TIME')[0].trim()));
      expect(screen.getByTestId('connected-app-revoke-parent-1')).toHaveAccessibleDescription('Claude');
      await user.click(childRevoke);

      await waitFor(() => expect(revokeConnectedApp).toHaveBeenCalledWith('child-1'));
      expect(revokeConnectedApp).not.toHaveBeenCalledWith('parent-1');
      await waitFor(() =>
        expect(screen.queryByTestId('connected-app-step-up-parent-1')).not.toBeInTheDocument(),
      );
      expect(screen.getByText('Claude')).toBeInTheDocument();
    });

    // An app that may propose records says so on its line and links to the
    // proposals it sent (carnet#1544 slice 4c).
    it('says an app may propose records and links to its proposals', async () => {
      listConnectedApps.mockResolvedValue([
        {
          id: 'writer-1',
          client_id: 'client-writer',
          client_name: 'Recovery app',
          client_host: 'recovery.example',
          scope: 'pdpp:agent_write',
          granted_at: '2026-11-01T10:00:00Z',
          preset: null,
          max_tier: 'T1',
          expires_at: null,
          step_up: null,
          agent_write: true,
        },
        {
          id: 'reader-1',
          client_id: 'client-reader',
          client_name: 'Reader',
          client_host: 'reader.example',
          scope: 'fitness:read',
          granted_at: '2026-11-01T10:00:00Z',
          preset: null,
          max_tier: null,
          expires_at: null,
          step_up: null,
          agent_write: false,
        },
      ]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const line = await screen.findByTestId('connected-app-agent-write-writer-1');
      expect(line).toHaveTextContent(i18n.t('tokens.connectedAppsAgentWrite'));
      // The app routes on the hash: the jump to the list scrolls, never sets #agent-proposals.
      const jump = within(line).getByRole('button', { name: i18n.t('agentProposals.title') });
      const scrolled = vi.fn();
      const scrollIntoView = Element.prototype.scrollIntoView;
      Element.prototype.scrollIntoView = scrolled;
      const hash = window.location.hash;
      try {
        await userEvent.click(jump);
      } finally {
        Element.prototype.scrollIntoView = scrollIntoView;
      }
      expect(scrolled).toHaveBeenCalledTimes(1);
      expect(window.location.hash).toBe(hash);
      expect(screen.queryByTestId('connected-app-agent-write-reader-1')).not.toBeInTheDocument();
    });

    it('says what a one-off question reads and on what the app\'s word stands', async () => {
      listConnectedApps.mockResolvedValue([
        {
          id: 'parent-2',
          client_id: 'client-dcr',
          client_name: 'Desk host',
          client_host: 'desk.example',
          scope: 'fitness:read',
          granted_at: '2026-11-01T10:00:00Z',
          preset: 'training_coach',
          max_tier: 'T1',
          expires_at: null,
          step_up: {
            id: 'child-2',
            expires_at: '2026-11-25T11:00:00Z',
            streams: ['labs.summary'],
            host_profile_basis: 'declared_request',
          },
        },
      ]);

      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const details = await screen.findAllByTestId('connected-app-step-up-detail-parent-2');
      expect(details).toHaveLength(2);
      // i18n.t hands a missing key back as itself, which would match the raw key on screen.
      expect(i18n.t('tokens.connectedAppsStepUpStreams', { streams: 'x' })).not.toContain('tokens.');
      expect(i18n.t('tokens.connectedAppsStepUpDeclaredRequest')).not.toEqual('tokens.connectedAppsStepUpDeclaredRequest');
      expect(details[0]).toHaveTextContent(
        i18n.t('tokens.connectedAppsStepUpStreams', { streams: i18n.t('oauth.stepUp.stream.labs') }),
      );
      expect(details[1]).toHaveTextContent(i18n.t('tokens.connectedAppsStepUpDeclaredRequest'));
    });

    it("shows a grant whose end has passed as expired, muted, with Revoke kept", async () => {
      vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-11-22T00:00:00Z'));
      listConnectedApps.mockResolvedValueOnce([
        {
          id: 'grant-old',
          client_id: 'mcp_client_0123456789abcdef',
          client_name: 'Sleep coach app',
          client_host: 'coach.example',
          scope: 'fitness:read',
          granted_at: '2026-08-01T10:00:00Z',
          preset: 'sleep_coach',
          max_tier: 'T1',
          expires_at: '2026-09-01T10:00:00Z',
        },
      ]);
      await act(async () => {
        renderUserSettings({ initialTab: 'account' });
      });

      const expiry = await screen.findByTestId('connected-app-expiry-grant-old');
      const expired = i18n.t('providers.expired');
      expect(expired).not.toEqual('providers.expired');
      expect(expiry).toHaveTextContent(expired);
      expect(expiry).toHaveAttribute('data-expired', 'true');
      expect(expiry).toHaveClass('text-outline');
      expect(expiry).not.toHaveTextContent(i18n.t('apiKeys.expiresOn', { date: 'Sep 1, 2026' }));
      expect(screen.getByText('Sleep coach app')).toHaveClass('text-on-surface-variant');
      const section = screen.getByTestId('account-section-connected-mcp-apps');
      expect(within(section).getByRole('button', { name: i18n.t('settingsUi.revoke') })).toBeInTheDocument();
    });

    it('should show change password button', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Change Password')).toBeInTheDocument();
      });
    });

    it('should open change password modal', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Change Password')).toBeInTheDocument();
      });

      // Click the Change Password button
      const changePasswordButtons = screen.getAllByText('Change Password');
      // The button in Account tab (not the modal title)
      await user.click(changePasswordButtons[0]);

      await waitFor(() => {
        // Modal should appear with password fields
        expect(screen.getByLabelText('Current Password')).toBeInTheDocument();
        expect(screen.getByLabelText('New Password')).toBeInTheDocument();
        expect(screen.getByLabelText('Confirm New Password')).toBeInTheDocument();
      });
    });

    it('should validate passwords match in change password modal', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Change Password')).toBeInTheDocument();
      });

      // Open modal
      await user.click(screen.getByRole('button', { name: 'Change Password' }));

      await waitFor(() => {
        expect(screen.getByLabelText('Current Password')).toBeInTheDocument();
      });

      // Fill in mismatched passwords
      await user.type(screen.getByLabelText('Current Password'), 'password123');
      await user.type(screen.getByLabelText('New Password'), 'NewPass456');
      await user.type(screen.getByLabelText('Confirm New Password'), 'DifferentPass789');

      // The inline error should appear on the confirm field (no submit needed)
      await waitFor(() => {
        expect(screen.getByText(/passwords do not match/i)).toBeInTheDocument();
      });
    });

    it('should render usage card with quota meter labels', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Usage')).toBeInTheDocument();
        expect(screen.getByText('Daily Messages')).toBeInTheDocument();
        expect(screen.getByText('Daily Tokens')).toBeInTheDocument();
        expect(screen.getByText('Weekly Messages')).toBeInTheDocument();
      });
    });

    it('should display token counts in compact format', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        // 145000 -> "145.0K" and 500000 -> "500.0K"
        expect(screen.getByText('145.0K / 500.0K')).toBeInTheDocument();
      });
    });

    it('should display resource counts for agents and conversations', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByText('Agents')).toBeInTheDocument();
        expect(screen.getByText('2 / 3')).toBeInTheDocument();
        expect(screen.getByText('Conversations')).toBeInTheDocument();
        expect(screen.getByText('5 / 10')).toBeInTheDocument();
      });
    });

    it('should show sign out button in danger zone', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('Account'));

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Sign Out' })).toBeInTheDocument();
      });
    });
  });

  describe('Data Providers (standalone top-level view)', () => {
    it('renders the providers panel via initialTab=connections + hideTabNav', async () => {
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await waitFor(() => {
        // Should show fitness providers and custom API credentials sections
        expect(screen.getByText('Fitness Providers')).toBeInTheDocument();
        expect(screen.getByText('Custom API Credentials')).toBeInTheDocument();
      });
    });
  });

  describe('Data Providers — the capability line', () => {
    // The line under each card's blurb used to print the wire scopes verbatim
    // ("activities, sleep, recovery, health") beneath fully French chrome:
    // data rendered directly, which no string gate can see. It reads as words
    // now, and a slug the catalogue has no word for still prints as itself.
    const whoopCard = (capabilities: string[]) => ({
      provider: 'whoop',
      display_name: 'WHOOP',
      description: 'Données de récupération, de charge et de sommeil',
      requires_oauth: true,
      connected: false,
      needs_reauth: false,
      capabilities,
      recommended_backend: null,
      seats_left: null,
    });

    afterEach(async () => {
      await i18n.changeLanguage('en');
    });

    it('reads as French words for a French athlete', async () => {
      await i18n.changeLanguage('fr');
      getProvidersStatus.mockResolvedValue({
        providers: [whoopCard(['activities', 'sleep', 'recovery', 'health'])],
      });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(
        await screen.findByText('activités, sommeil, récupération, santé'),
      ).toBeInTheDocument();
      expect(
        screen.queryByText('activities, sleep, recovery, health'),
      ).not.toBeInTheDocument();
    });

    it('reads as English words for an English athlete', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [whoopCard(['activities', 'sleep', 'recovery', 'health'])],
      });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(
        await screen.findByText('activities, sleep, recovery, health'),
      ).toBeInTheDocument();
    });

    it('shows the description the server serves under the name', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(['sleep'])] });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(
        await screen.findByText('Données de récupération, de charge et de sommeil'),
      ).toBeInTheDocument();
    });

    it('prints an unmapped slug as itself rather than as a missing key', async () => {
      await i18n.changeLanguage('fr');
      getProvidersStatus.mockResolvedValue({
        providers: [whoopCard(['sleep', 'zzz-unknown'])],
      });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByText('sommeil, zzz-unknown')).toBeInTheDocument();
    });
  });

  describe('Data Providers — a connected WHOOP that owes its owner authorization', () => {
    const whoopCard = (consent_required: boolean) => ({
      provider: 'whoop',
      display_name: 'WHOOP',
      requires_oauth: true,
      connected: true,
      needs_reauth: false,
      capabilities: ['sleep', 'recovery'],
      consent_required,
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
    });

    it('asks for the authorization instead of reading Connected, and reconnects with it', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(true)] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-authorization-owed-whoop')).toHaveTextContent(
        'Authorize WHOOP to keep syncing',
      );
      expect(screen.queryByTestId('provider-disconnect-whoop')).not.toBeInTheDocument();

      await user.click(screen.getByTestId('provider-connect-whoop'));
      const dialog = await screen.findByRole('dialog');
      expect(within(dialog).getByRole('note')).toHaveTextContent('Before you connect WHOOP');
      expect(assign).not.toHaveBeenCalled();

      await user.click(within(dialog).getByRole('checkbox'));
      await user.click(within(dialog).getByRole('button', { name: 'Continue' }));

      expect(authorizeUrl).toHaveBeenCalledWith('whoop', { tosConsent: true });
      expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
      expect(window.open).not.toHaveBeenCalled();
    });

    it('reads Connected with a Disconnect once the authorization is given', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(false)] });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-disconnect-whoop')).toBeInTheDocument();
      expect(screen.queryByTestId('provider-authorization-owed-whoop')).not.toBeInTheDocument();
    });

    it('withdraws the consent to AI use in one tap and keeps the connection', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [{ ...whoopCard(false), ai_consent: true }] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-ai-consent-withdraw-whoop'));
      expect(withdrawAiConsent).toHaveBeenCalledWith('whoop');
      expect(disconnectProvider).not.toHaveBeenCalled();
      expect(await screen.findByText('AI use withdrawn. Your agent no longer reads WHOOP data.')).toBeInTheDocument();
    });

    it('offers no withdrawal for a provider that asks no AI consent', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(false)] });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });
      expect(await screen.findByTestId('provider-disconnect-whoop')).toBeInTheDocument();
      expect(screen.queryByTestId('provider-ai-consent-withdraw-whoop')).not.toBeInTheDocument();
    });
  });

  describe('Data Providers — a WHOOP no app of the server can authorize', () => {
    const whoopCard = (own_app_required: boolean) => ({
      provider: 'whoop',
      display_name: 'WHOOP',
      requires_oauth: true,
      connected: false,
      needs_reauth: false,
      capabilities: ['sleep', 'recovery'],
      consent_required: true,
      own_app_required,
      oauth_callback_url: 'https://app.dravr.ai/api/oauth/callback/whoop',
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
    });

    it('asks for the athlete\'s own app first, then the owner authorization, then starts the flow', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(true)] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-connect-whoop'));
      expect(await screen.findByTestId('own-app-setup')).toHaveTextContent(
        'https://app.dravr.ai/api/oauth/callback/whoop',
      );
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
      expect(assign).not.toHaveBeenCalled();

      await user.click(screen.getByText('own-app-save'));
      const dialog = await screen.findByRole('dialog');
      expect(within(dialog).getByRole('note')).toHaveTextContent('Before you connect WHOOP');
      await user.click(within(dialog).getByRole('checkbox'));
      await user.click(within(dialog).getByRole('button', { name: 'Continue' }));

      expect(authorizeUrl).toHaveBeenCalledWith('whoop', { tosConsent: true });
      expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
      expect(window.open).not.toHaveBeenCalled();
    });

    it('goes to the owner authorization with no setup while an app of the server can authorize it', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [whoopCard(false)] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-connect-whoop'));
      expect(await screen.findByRole('dialog')).toBeInTheDocument();
      expect(screen.queryByTestId('own-app-setup')).not.toBeInTheDocument();
    });
  });

  describe('Data Providers — Intervals.icu, by authorization or by key', () => {
    const intervalsCard = (overrides: Record<string, unknown> = {}) => ({
      provider: 'intervals_icu',
      display_name: 'Intervals.icu',
      requires_oauth: true,
      connected: false,
      needs_reauth: false,
      capabilities: ['activities', 'health'],
      consent_required: false,
      own_app_required: false,
      oauth_callback_url: 'https://app.dravr.ai/api/oauth/callback/intervals_icu',
      ...overrides,
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
    });

    async function openConnect() {
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });
      await user.click(await screen.findByTestId('provider-connect-intervals_icu'));
      return user;
    }

    it('offers the authorization first for a new link, and starts it from the dialog', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [intervalsCard()] });
      const user = await openConnect();

      expect(await screen.findByTestId('intervals-authorize-choice')).toBeInTheDocument();
      expect(assign).not.toHaveBeenCalled();

      await user.click(screen.getByTestId('intervals-authorize'));

      expect(authorizeUrl).toHaveBeenCalledWith('intervals_icu', { tosConsent: false });
      expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/intervals_icu');
      expect(window.open).not.toHaveBeenCalled();
    });

    it('reconnects a key-linked card through the key form, never the authorization', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [intervalsCard({ connected: true, needs_reauth: true, connection_type: 'manual' })],
      });
      await openConnect();

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.queryByTestId('intervals-authorize-choice')).not.toBeInTheDocument();
      expect(assign).not.toHaveBeenCalled();
    });

    it('reconnects an authorized card straight through the authorization', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [intervalsCard({ connected: true, needs_reauth: true, connection_type: 'oauth' })],
      });
      await openConnect();

      expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/intervals_icu');
      expect(window.open).not.toHaveBeenCalled();
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });

    it('opens the key form alone, never an own-app setup, while no client resolves', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [intervalsCard({ own_app_required: true })] });
      await openConnect();

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.queryByTestId('own-app-setup')).not.toBeInTheDocument();
      expect(screen.queryByTestId('intervals-authorize')).not.toBeInTheDocument();
    });

    // carnet#1828: a key linked over an authorization replaces it, and the
    // server revokes the grant at Intervals.icu, so the key form says so
    // first, and says it only then.
    const REPLACES =
      'Linking a key replaces the authorization you gave Dravr on Intervals.icu, and Dravr revokes it.';

    it('says the key replaces the authorization when the key form opens from an authorized card', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [intervalsCard({ connected: true, connection_type: 'oauth' })],
      });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-link-key-intervals_icu'));

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.getByRole('note')).toHaveTextContent(REPLACES);
    });

    it('says it when an authorized card with no client reconnects through the key form', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          intervalsCard({ connected: true, needs_reauth: true, connection_type: 'oauth', own_app_required: true }),
        ],
      });
      await openConnect();

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.getByText(REPLACES)).toBeInTheDocument();
    });

    it('says nothing of an authorization on a key-linked reconnect', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [intervalsCard({ connected: true, needs_reauth: true, connection_type: 'manual' })],
      });
      await openConnect();

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.queryByTestId('intervals-key-replaces-authorization')).not.toBeInTheDocument();
    });

    it('says nothing of an authorization on a new link, through the choice to its key form', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [intervalsCard()] });
      const user = await openConnect();

      await user.click(await screen.findByTestId('intervals-use-api-key'));

      expect(await screen.findByLabelText('Athlete ID')).toBeInTheDocument();
      expect(screen.queryByTestId('intervals-key-replaces-authorization')).not.toBeInTheDocument();
    });
  });

  describe('Data Providers — Strava OAuth-first with sign-in fallback', () => {
    const stravaCard = (recommended_backend: 'oauth' | 'mirror') => ({
      provider: 'sciotte',
      display_name: 'Strava',
      requires_oauth: false,
      connected: false,
      needs_reauth: false,
      capabilities: ['activities'],
      recommended_backend,
      seats_left: recommended_backend === 'oauth' ? 3 : 0,
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
    });

    it('launches Strava OAuth (not the sign-in modal) while seats remain', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard('oauth')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const connect = await screen.findByRole('button', { name: 'Connect' });
      await user.click(connect);

      // Asserting the URL this tab goes to, and that no other tab opens: the
      // connect returns to the page it started from, never a second dashboard.
      await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava'));
      expect(window.open).not.toHaveBeenCalled();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });

    it('opens the sign-in modal directly once the pool is exhausted', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard('mirror')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const connect = await screen.findByRole('button', { name: 'Connect' });
      await user.click(connect);

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(assign).not.toHaveBeenCalled();
      expect(window.open).not.toHaveBeenCalled();
    });

    const garminCard = (recommended_backend: 'oauth' | 'mirror', needs_reauth = false) => ({
      provider: 'sciotte_garmin',
      display_name: 'Garmin',
      requires_oauth: false,
      connected: needs_reauth,
      needs_reauth,
      capabilities: ['activities'],
      recommended_backend,
      seats_left: recommended_backend === 'oauth' ? 999 : 0,
    });

    it('launches Garmin OAuth (not the credential login) while Garmin seats remain', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [garminCard('oauth')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Connect' }));
      await continueConsents(user);

      await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
      expect(window.open).not.toHaveBeenCalled();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });

    it('reconnects a usr/pwd-only Garmin athlete whose session died through its sign-in, though seats remain', async () => {
      // No grant: the dead session serves the card itself (`connected_backend`).
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...garminCard('oauth', true), connected_backend: 'sciotte_garmin' }],
      });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Reconnect' }));
      await continueConsents(user);

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
      expect(assign).not.toHaveBeenCalled();
      expect(window.open).not.toHaveBeenCalled();
    });

    it('asks the Garmin consents first, and the authorization carries the boxes ticked (carnet#1157, carnet#1390)', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [garminCard('oauth')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Connect' }));
      expect(assign).not.toHaveBeenCalled();
      const ai = await screen.findByTestId('connect-consent-garmin');
      const transfer = screen.getByTestId('connect-consent-garmin_workout_transfer');
      expect(ai).not.toBeChecked();
      expect(transfer).not.toBeChecked();
      await user.click(transfer);
      await continueConsents(user);

      await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
      expect(authorizeUrl).toHaveBeenCalledWith('garmin', {
        tosConsent: false,
        consents: ['garmin_workout_transfer'],
      });
    });

    it('hands the Garmin consents ticked to its credential login', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [garminCard('mirror')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Connect' }));
      await user.click(await screen.findByTestId('connect-consent-garmin'));
      await user.click(screen.getByTestId('connect-consent-garmin_workout_transfer'));
      await continueConsents(user);

      expect(await screen.findByTestId('sciotte-modal')).toHaveAttribute(
        'data-consents',
        'garmin,garmin_workout_transfer',
      );
      expect(assign).not.toHaveBeenCalled();
    });

    it('opens the Garmin credential login once the Garmin pool is exhausted', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [garminCard('mirror')] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Connect' }));
      await continueConsents(user);

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
      expect(assign).not.toHaveBeenCalled();
      expect(window.open).not.toHaveBeenCalled();
    });

    it('renders a connected-but-dead session as "Reconnect needed", not "Connected"', async () => {
      // A connected provider whose signed-in session died (needs_reauth) must show
      // the warning badge + a "Reconnect" affordance instead of a healthy pill.
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...stravaCard('mirror'), connected: true, needs_reauth: true }],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByText('Reconnect needed')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Reconnect' })).toBeInTheDocument();
      // The healthy "Connected" badge must NOT be shown for a dead session.
      expect(screen.queryByText('Connected')).not.toBeInTheDocument();
    });
  });

  describe('Data Providers — the result a connect came back with', () => {
    // The connect ran in this tab, so Settings learns how it went when it
    // mounts again: from the result `settleOAuthReturn` left in localStorage.
    const card = (provider: string, display_name: string) => ({
      provider,
      display_name,
      requires_oauth: true,
      connected: false,
      needs_reauth: false,
      capabilities: ['activities'],
      consent_required: false,
    });
    const garminHistory = (state: HistoryState) => ({ state, sign_in_target: 'sciotte_garmin', archive_source: null });
    const leaveResult = (provider: string, overrides: Record<string, unknown> = {}) =>
      localStorage.setItem(
        OAUTH_RESULT_KEY,
        JSON.stringify({
          type: 'oauth_completed',
          provider,
          success: false,
          hasError: true,
          tombstoned: false,
          timestamp: Date.now(),
          ...overrides,
        }),
      );

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
      getProvidersStatus.mockResolvedValue({
        providers: [card('sciotte_garmin', 'Garmin'), card('whoop', 'WHOOP')],
      });
    });

    async function openProviders() {
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });
      expect(await screen.findByText('WHOOP')).toBeInTheDocument();
    }

    it('says a refused Garmin grant failed while a seat is free, opening no sign-in, and reads it once', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...card('sciotte_garmin', 'Garmin'), recommended_backend: 'oauth' }, card('whoop', 'WHOOP')],
      });
      leaveResult('garmin');
      await openProviders();

      expect(await screen.findByText('Failed to connect Garmin')).toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
      expect(assign).not.toHaveBeenCalled();
    });

    it('falls back to the Garmin sign-in for a Garmin grant refused because the seats ran out', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...card('sciotte_garmin', 'Garmin'), recommended_backend: 'mirror' }, card('whoop', 'WHOOP')],
      });
      leaveResult('garmin', { reason: 'no_seat' });
      await openProviders();

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
      expect(screen.queryByText('Failed to connect Garmin')).not.toBeInTheDocument();
      expect(assign).not.toHaveBeenCalled();
    });

    it('says a Garmin grant refused for any other reason failed, even once the seats are out', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...card('sciotte_garmin', 'Garmin'), recommended_backend: 'mirror' }, card('whoop', 'WHOOP')],
      });
      leaveResult('garmin');
      await openProviders();

      expect(await screen.findByText('Failed to connect Garmin')).toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });

    it('lists the import link under the providers, opening the source list (Apple Health has no card)', async () => {
      const open = vi.fn().mockReturnValue({ closed: false });
      vi.stubGlobal('open', open);
      await openProviders();

      const link = await screen.findByTestId('import-own-data-link');
      expect(link).toHaveTextContent(i18n.t('providers.import.link'));
      expect(
        screen.getByText('WHOOP').compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING,
        'the import link comes after the provider rows',
      ).toBeTruthy();
      await userEvent.setup().click(link);
      expect(open).toHaveBeenCalledWith('/import', '_blank');
      expect(assign).not.toHaveBeenCalled();
    });

    it('opens the Strava OAuth in a new tab when a sign-in-first Strava card\'s sign-in cannot complete (carnet#1477, carnet#1667)', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte', 'Strava'), requires_oauth: false, recommended_backend: 'mirror', seats_left: 3 },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();
      const user = userEvent.setup();

      await user.click(screen.getByTestId('provider-connect-sciotte'));
      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(assign).not.toHaveBeenCalled();
      await user.click(screen.getByTestId('sign-in-unavailable'));

      // A new tab, so Settings stays; the start says the sign-in was blocked,
      // so the server never turns it back into that sign-in.
      expect(authorizeUrl).toHaveBeenCalledWith('strava', { signInBlocked: true });
      expect(window.open).toHaveBeenCalledWith('/api/oauth/authorize/strava', '_blank');
      expect(assign).not.toHaveBeenCalled();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });

    it('offers the Garmin OAuth when the reconnect sign-in of a dead Garmin card cannot complete (carnet#1667)', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            requires_oauth: false,
            connected: true,
            connected_backend: 'sciotte_garmin',
            needs_reauth: true,
            recommended_backend: 'mirror',
            seats_left: 900,
          },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();
      const user = userEvent.setup();

      await user.click(screen.getByTestId('provider-connect-sciotte_garmin'));
      await continueConsents(user);
      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
      await user.click(screen.getByTestId('sign-in-unavailable'));

      expect(authorizeUrl).toHaveBeenCalledWith('garmin', { signInBlocked: true });
      expect(window.open).toHaveBeenCalledWith('/api/oauth/authorize/garmin', '_blank');
      expect(assign).not.toHaveBeenCalled();
    });

    it('offers no OAuth fallback from a Strava sign-in with the pool full', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte', 'Strava'), requires_oauth: false, recommended_backend: 'mirror', seats_left: 0 },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();

      await userEvent.setup().click(screen.getByTestId('provider-connect-sciotte'));

      expect(await screen.findByTestId('sciotte-modal')).toBeInTheDocument();
      expect(screen.queryByTestId('sign-in-unavailable')).not.toBeInTheDocument();
    });

    it('offers each card\'s export link where the server names a source, and opens that import', async () => {
      const open = vi.fn().mockReturnValue({ closed: false });
      vi.stubGlobal('open', open);
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte_garmin', 'Garmin'), history: { state: 'not_applicable', sign_in_target: null, archive_source: 'garmin_archive' } },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();

      await userEvent.setup().click(await screen.findByTestId('provider-export-sciotte_garmin'));
      expect(open).toHaveBeenCalledWith('/import#garmin', '_blank');
      expect(screen.queryByTestId('provider-export-whoop')).not.toBeInTheDocument();
    });

    it('opens the Strava credential login for a refused Strava grant', async () => {
      leaveResult('strava');
      await openProviders();

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    });

    it('names the provider a refused grant of any other provider failed for', async () => {
      leaveResult('whoop');
      await openProviders();

      expect(await screen.findByText('Failed to connect WHOOP')).toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    });

    it('announces a grant by the card\'s name, once', async () => {
      leaveResult('whoop', { success: true, hasError: false });
      await openProviders();

      expect(await screen.findByText('WHOOP connected successfully!')).toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      // Settings remounts on every section change: a grant left in place was
      // announced again on each one for five minutes.
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    });

    it('announces a grant another tab leaves while Settings is open, read from the reloaded cards (carnet#1667)', async () => {
      await openProviders();
      expect(getProvidersStatus).toHaveBeenCalledTimes(1);
      // The fallback's authorization ran in a new tab, whose return wrote the
      // result: this tab hears it through the storage event.
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte_garmin', 'Garmin'), connected: true, connected_backend: 'garmin' },
          card('whoop', 'WHOOP'),
        ],
      });
      leaveResult('garmin', { success: true, hasError: false });
      act(() => {
        window.dispatchEvent(
          new StorageEvent('storage', { key: OAUTH_RESULT_KEY, newValue: localStorage.getItem(OAUTH_RESULT_KEY) }),
        );
      });

      expect(await screen.findByText('Garmin connected successfully!')).toBeInTheDocument();
      expect(getProvidersStatus).toHaveBeenCalledTimes(2);
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    });

    it('names a Garmin grant by the card it serves, never by the bare backend id', async () => {
      // The raw `garmin` row is withheld: the grant lights the
      // `sciotte_garmin` card, which names it through `connected_backend`.
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte_garmin', 'Garmin'), connected: true, connected_backend: 'garmin' },
          card('whoop', 'WHOOP'),
        ],
      });
      leaveResult('garmin', { success: true, hasError: false });
      await openProviders();

      expect(await screen.findByText('Garmin connected successfully!')).toBeInTheDocument();
      expect(screen.queryByText('garmin connected successfully!')).not.toBeInTheDocument();
    });

    it('opens the Garmin sign-in in history mode on a Garmin grant whose history is still needed (carnet#1472)', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            connected: true,
            connected_backend: 'garmin',
            history: garminHistory('needed'),
          },
          card('whoop', 'WHOOP'),
        ],
      });
      leaveResult('garmin', { success: true, hasError: false });
      await openProviders();

      expect(await screen.findByText('Garmin connected successfully!')).toBeInTheDocument();
      const modal = await screen.findByTestId('sciotte-modal');
      expect(modal).toHaveTextContent('garmin');
      expect(modal).toHaveAttribute('data-history-mode', 'true');
      expect(assign).not.toHaveBeenCalled();
    });

    it('offers no "Add history" and opens no sign-in when the server names no sign-in for the card', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            connected: true,
            connected_backend: 'garmin',
            history: { state: 'needed', sign_in_target: null, archive_source: 'fit_zip_archive' },
          },
          card('whoop', 'WHOOP'),
        ],
      });
      leaveResult('garmin', { success: true, hasError: false });
      await openProviders();

      expect(await screen.findByText('Garmin connected successfully!')).toBeInTheDocument();
      expect(screen.queryByTestId('provider-history-add-sciotte_garmin')).not.toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });

    it('leaves a Garmin grant whose history is in alone', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            connected: true,
            connected_backend: 'garmin',
            history: garminHistory('imported'),
          },
          card('whoop', 'WHOOP'),
        ],
      });
      leaveResult('garmin', { success: true, hasError: false });
      await openProviders();

      expect(await screen.findByText('Garmin connected successfully!')).toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(screen.queryByTestId('provider-history-add-sciotte_garmin')).not.toBeInTheDocument();
    });

    it('offers "Add history" on a Garmin grant whose history is needed, its tap opening the login in history mode', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            connected: true,
            connected_backend: 'garmin',
            history: garminHistory('needed'),
          },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();

      const importHistory = await screen.findByTestId('provider-history-add-sciotte_garmin');
      expect(importHistory).toHaveTextContent(i18n.t('providers.history.add'));
      // The spoken name is the visible label; the line naming the provider describes it.
      expect(importHistory).toHaveAccessibleName(i18n.t('providers.history.add'));
      expect(importHistory).toHaveAccessibleDescription(
        expect.stringContaining(i18n.t('providers.history.needed', { provider: 'Garmin' })),
      );
      const user = userEvent.setup();
      await user.click(importHistory);

      const modal = await screen.findByTestId('sciotte-modal');
      expect(modal).toHaveTextContent('garmin');
      expect(modal).toHaveAttribute('data-history-mode', 'true');
      expect(assign).not.toHaveBeenCalled();
    });

    describe('the Garmin card says where its history stands (carnet#1386)', () => {
      const garminWith = (state: HistoryState) => ({
        ...card('sciotte_garmin', 'Garmin'),
        connected: true,
        connected_backend: 'garmin',
        history: garminHistory(state),
      });
      const line = (state: Exclude<HistoryState, 'not_applicable'>) =>
        i18n.t(`providers.history.${state}`, { provider: 'Garmin' });

      it('confirms the history is in, and asks for nothing', async () => {
        getProvidersStatus.mockResolvedValue({ providers: [garminWith('imported'), card('whoop', 'WHOOP')] });
        await openProviders();

        expect(await screen.findByTestId('provider-history-sciotte_garmin')).toHaveTextContent(line('imported'));
        expect(screen.queryByTestId('provider-history-add-sciotte_garmin')).not.toBeInTheDocument();
      });

      it('says the history is missing on the card, its action titled with what the sign-in does', async () => {
        getProvidersStatus.mockResolvedValue({ providers: [garminWith('needed'), card('whoop', 'WHOOP')] });
        await openProviders();

        const history = await screen.findByTestId('provider-history-sciotte_garmin');
        expect(history).toHaveTextContent(line('needed'));
        const explainer = i18n.t('providers.history.explainer', { provider: 'Garmin' });
        expect(history).not.toHaveTextContent(explainer);
        expect(screen.getByTestId('provider-history-add-sciotte_garmin')).toHaveAttribute('title', explainer);
      });

      it('adds nothing to a card whose history is not applicable, or that carries none', async () => {
        getProvidersStatus.mockResolvedValue({
          providers: [garminWith('not_applicable'), { ...card('whoop', 'WHOOP'), connected: true }],
        });
        await openProviders();

        expect(await screen.findAllByText('Connected')).toHaveLength(2);
        expect(screen.queryByTestId('provider-history-sciotte_garmin')).not.toBeInTheDocument();
        expect(screen.queryByTestId('provider-history-whoop')).not.toBeInTheDocument();
        expect(screen.queryByTestId('provider-history-add-sciotte_garmin')).not.toBeInTheDocument();
      });
    });

    it('asks for a reconnect through the Garmin sign-in once the Garmin grant itself is flagged (carnet#1494)', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin'),
            connected: true,
            connected_backend: 'garmin',
            recommended_backend: 'oauth',
            needs_reauth: true,
          },
          card('whoop', 'WHOOP'),
        ],
      });
      await openProviders();

      expect(await screen.findByTestId('provider-reconnect-needed-sciotte_garmin')).toHaveTextContent(
        'Reconnect needed',
      );
      const user = userEvent.setup();
      await user.click(screen.getByRole('button', { name: 'Reconnect' }));
      await continueConsents(user);

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
      expect(assign).not.toHaveBeenCalled();
    });

    it('names a refused grant whose backend no card serves by its capitalised id', async () => {
      leaveResult('wahoo');
      await openProviders();

      expect(await screen.findByText('Failed to connect Wahoo')).toBeInTheDocument();
    });

    it('ignores a result older than a connect the athlete just made', async () => {
      leaveResult('garmin', { timestamp: Date.now() - OAUTH_RESULT_FRESH_MS - 60_000 });
      await openProviders();

      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(screen.queryByText(/connected successfully|Failed to connect/)).not.toBeInTheDocument();
    });

    it('offers no other way in for a tombstoned refusal, which the callback page resolved', async () => {
      leaveResult('garmin', { tombstoned: true });
      await openProviders();

      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(screen.queryByText(/connected successfully|Failed to connect/)).not.toBeInTheDocument();
      expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    });
  });

  describe('Data Providers — TrainingPeaks through a coach', () => {
    const trainingPeaksCard = (overrides: Record<string, unknown>) => ({
      provider: 'sciotte_trainingpeaks',
      display_name: 'TrainingPeaks',
      requires_oauth: false,
      connected: false,
      needs_reauth: false,
      capabilities: ['activities'],
      consent_required: false,
      ...overrides,
    });
    const delegation = (status: 'proposed' | 'confirmed', coach_needs_reauth = false) => ({
      connection_id: 'dc-1',
      group_id: 'group-1',
      group_name: 'Marathon Squad',
      coach_display_name: 'Casey Coach',
      status,
      coach_needs_reauth,
      read_refused: null,
    });

    it('names the coach a delegated connection reads through, and unlinks rather than disconnects', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [trainingPeaksCard({ connected: true, delegation: delegation('confirmed') })],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-delegated-sciotte_trainingpeaks')).toHaveTextContent(
        'Connected through Casey Coach',
      );
      expect(screen.getByTestId('provider-disconnect-sciotte_trainingpeaks')).toHaveTextContent('Unlink');
    });

    it('says when the coach must reconnect, not the athlete', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [trainingPeaksCard({ connected: true, delegation: delegation('confirmed', true) })],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-delegated-sciotte_trainingpeaks')).toHaveTextContent(
        'Casey Coach needs to reconnect TrainingPeaks; your workouts are paused until then.',
      );
      expect(screen.queryByText('Reconnect needed')).not.toBeInTheDocument();
    });

    it('says why a link whose athlete is not the user by email reads nothing', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          trainingPeaksCard({
            connected: true,
            delegation: { ...delegation('confirmed'), read_refused: 'athlete_email_missing' },
          }),
        ],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const card = await screen.findByTestId('provider-delegated-sciotte_trainingpeaks');
      expect(card).toHaveTextContent(
        'TrainingPeaks shares no email for this athlete, so Dravr cannot match them to a member.',
      );
      expect(card).not.toHaveTextContent('Connected through Casey Coach');
    });

    it('points a pending link at the group it waits in', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [trainingPeaksCard({ delegation: delegation('proposed') })],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-pending-link-sciotte_trainingpeaks')).toHaveTextContent(
        'Casey Coach asked to link your workouts — review it in Marathon Squad',
      );
    });

    it('badges a coach account and says where its athletes are linked', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [trainingPeaksCard({ connected: true, account_role: 'coach' })],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByTestId('provider-coach-account-sciotte_trainingpeaks')).toHaveTextContent(
        'Coach account',
      );
      expect(
        screen.getByText(
          'TrainingPeaks keeps no calendar for a coach account. Link your athletes from a group you coach.',
        ),
      ).toBeInTheDocument();
    });
  });

  describe('Data Providers — the letter glyph follows the scheme', () => {
    const row = (provider: string, display_name: string) => ({
      provider,
      display_name,
      requires_oauth: false,
      connected: false,
      needs_reauth: false,
      capabilities: ['activities'],
      consent_required: false,
    });

    beforeEach(() => {
      getProvidersStatus.mockResolvedValue({
        providers: [row('sciotte_trainingpeaks', 'TrainingPeaks'), row('whoop', 'WHOOP'), row('synthetic', 'Synthetic')],
      });
    });

    afterEach(() => {
      localStorage.removeItem('dravr.theme');
      document.documentElement.classList.remove('dark');
    });

    it('draws TrainingPeaks in its blue and WHOOP in body ink on the light canvas', async () => {
      localStorage.setItem('dravr.theme', 'light');
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const trainingPeaks = await screen.findByTestId('provider-glyph-sciotte_trainingpeaks');
      expect(trainingPeaks).toHaveTextContent('T');
      expect(trainingPeaks).toHaveStyle({ color: 'rgb(0, 86, 149)' });

      const whoop = screen.getByTestId('provider-glyph-whoop');
      expect(whoop).toHaveClass('text-on-surface');
      expect(whoop.style.color).toBe('');
    });

    it('draws TrainingPeaks in body ink and WHOOP in its green on the dark canvas', async () => {
      localStorage.setItem('dravr.theme', 'dark');
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const trainingPeaks = await screen.findByTestId('provider-glyph-sciotte_trainingpeaks');
      expect(trainingPeaks).toHaveClass('text-on-surface');
      expect(trainingPeaks.style.color).toBe('');

      expect(screen.getByTestId('provider-glyph-whoop')).toHaveStyle({ color: 'rgb(0, 212, 106)' });
    });

    it('draws a provider with no brand colour in body ink', async () => {
      localStorage.setItem('dravr.theme', 'light');
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      const synthetic = await screen.findByTestId('provider-glyph-synthetic');
      expect(synthetic).toHaveClass('text-on-surface');
      expect(synthetic.style.color).toBe('');
    });
  });

  describe('Data Providers — TrainingPeaks', () => {
    const trainingPeaksCard = (connected: boolean) => ({
      provider: 'sciotte_trainingpeaks',
      display_name: 'TrainingPeaks',
      requires_oauth: false,
      connected,
      needs_reauth: false,
      capabilities: ['activities'],
      consent_required: !connected,
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      assign = stubConnectNavigation();
    });

    it('opens the TrainingPeaks login with its notice, never an OAuth window', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [trainingPeaksCard(false)] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByText('TrainingPeaks')).toBeInTheDocument();
      expect(screen.queryByText('Manual')).not.toBeInTheDocument();
      await user.click(screen.getByRole('button', { name: 'Connect' }));

      const modal = await screen.findByTestId('sciotte-modal');
      expect(modal).toHaveTextContent('trainingpeaks');
      expect(modal).toHaveAttribute('data-consent', 'true');
      expect(assign).not.toHaveBeenCalled();
      expect(window.open).not.toHaveBeenCalled();
    });

    it('disconnects the TrainingPeaks mirror that holds the session', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [trainingPeaksCard(true)] });
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Disconnect' }));
      const dialog = await screen.findByRole('dialog');
      await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }));

      await waitFor(() => expect(disconnectProvider).toHaveBeenCalledWith('sciotte_trainingpeaks'));
    });
  });

  describe('Data Providers — Strava connected through the native OAuth row', () => {
    // The live GET /api/providers payload for a user whose Strava grant is the
    // native OAuth one: the server withholds the raw `strava` row, lights the
    // one Strava card (`sciotte`) and names the backend behind it.
    const stravaCard = (overrides: Record<string, unknown> = {}) => ({
      provider: 'sciotte',
      display_name: 'Strava',
      requires_oauth: false,
      connected: true,
      connected_backend: 'strava',
      needs_reauth: false,
      capabilities: ['activities'],
      recommended_backend: 'oauth' as const,
      seats_left: 7,
      consent_required: false,
      ...overrides,
    });

    let assign: ReturnType<typeof vi.fn>;
    beforeEach(() => {
      localStorage.clear();
      assign = stubConnectNavigation();
    });

    it('renders the single Strava card as Connected with a Disconnect control', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard()] });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByText('Connected')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Disconnect' })).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Connect' })).not.toBeInTheDocument();
      expect(screen.getAllByText('Strava')).toHaveLength(1);
    });

    it('disconnects the card it shows, which the server clears as a pair', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard()] });
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Disconnect' }));

      const dialog = await screen.findByRole('dialog');
      await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }));

      // `OAuthService::disconnect_provider` clears both backends of the card
      // (`backend_pair_for`), so the card id reaches the native grant too.
      await waitFor(() => expect(disconnectProvider).toHaveBeenCalledWith('sciotte'));
    });

    it('shows the card needs_reauth instead of a healthy pill', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard({ needs_reauth: true })] });

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      expect(await screen.findByText('Reconnect needed')).toBeInTheDocument();
      expect(screen.queryByText('Connected')).not.toBeInTheDocument();
    });

    it('reconnects a session-served Strava card through its sign-in, never switching it to OAuth', async () => {
      // The mirror (`sciotte`) holds a dead connection while shared OAuth seats
      // remain: a reconnect goes back the way the card is connected
      // (`connectPlan`), so it opens the sign-in and no switch is asked.
      getProvidersStatus.mockResolvedValue({
        providers: [stravaCard({ connected_backend: 'sciotte', needs_reauth: true })],
      });
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Reconnect' }));

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
      expect(assign).not.toHaveBeenCalled();
      expect(disconnectProvider).not.toHaveBeenCalled();
    });

    it('reconnects a dead grant through the Strava sign-in without a switch prompt (carnet#1494)', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [stravaCard({ connected_backend: 'strava', needs_reauth: true })],
      });
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Reconnect' }));

      expect(screen.queryByText('Switch Provider')).not.toBeInTheDocument();
      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(assign).not.toHaveBeenCalled();
      expect(window.open).not.toHaveBeenCalled();
    });

    it('reconnects a dead grant through the Strava sign-in with the seats gone too, disconnecting nothing', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [stravaCard({ needs_reauth: true, recommended_backend: 'mirror', seats_left: 0 })],
      });
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByRole('button', { name: 'Reconnect' }));

      expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
      expect(assign).not.toHaveBeenCalled();
      expect(disconnectProvider).not.toHaveBeenCalled();
    });
  });

  describe('Data Providers — disconnect messages name the provider, not its id', () => {
    it('names Garmin, never sciotte_garmin, in the confirm and the success banner', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            provider: 'sciotte_garmin',
            display_name: 'Garmin',
            requires_oauth: false,
            connected: true,
            needs_reauth: false,
            capabilities: ['activities'],
            consent_required: false,
          },
        ],
      });
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-disconnect-sciotte_garmin'));

      const dialog = await screen.findByRole('dialog');
      expect(within(dialog).getByText(i18n.t('app.confirmDisconnect', { provider: 'Garmin' }))).toBeInTheDocument();
      expect(dialog.textContent).not.toMatch(/sciotte/i);

      await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }));

      await waitFor(() => expect(disconnectProvider).toHaveBeenCalledWith('sciotte_garmin'));
      expect(await screen.findByText(i18n.t('app.providerDisconnected', { provider: 'Garmin' }))).toBeInTheDocument();
      expect(screen.queryByText(/sciotte_garmin/)).not.toBeInTheDocument();
    });
  });

  describe('Data Providers — one disconnect at a time', () => {
    // carnet#1837: a 26 s DELETE left Confirm clickable and one athlete's taps
    // sent 23 disconnects in 26 s.
    it('sends one disconnect however many times Confirm is clicked while it runs', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            provider: 'sciotte_garmin',
            display_name: 'Garmin',
            requires_oauth: false,
            connected: true,
            needs_reauth: false,
            capabilities: ['activities'],
            consent_required: false,
          },
        ],
      });
      let finish: () => void = () => {};
      disconnectProvider.mockImplementationOnce(
        () => new Promise<void>((resolve) => { finish = resolve; }),
      );
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });

      await user.click(await screen.findByTestId('provider-disconnect-sciotte_garmin'));
      const dialog = await screen.findByRole('dialog');
      const confirm = within(dialog).getByRole('button', { name: 'Disconnect' });
      for (let i = 0; i < 5; i += 1) {
        await user.click(confirm);
      }

      expect(disconnectProvider).toHaveBeenCalledTimes(1);
      expect(confirm).toBeDisabled();
      expect(within(dialog).getByRole('button', { name: 'Cancel' })).toBeDisabled();

      await act(async () => {
        finish();
      });
      await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
      expect(disconnectProvider).toHaveBeenCalledTimes(1);
    });
  });

  describe('API Tokens Tab', () => {
    it('should switch to tokens tab', async () => {
      const user = userEvent.setup();

      await act(async () => {
        renderUserSettings();
      });

      await user.click(screen.getByText('MCP tokens'));

      await waitFor(() => {
        // Should show the tokens content with create button
        expect(screen.getByText('Create New Token')).toBeInTheDocument();
      });
    });

    // EFVP decision 9.1b: creating a token after this text is the express consent.
    it('shows the express consent beside the create action, without a further tap', async () => {
      const user = userEvent.setup();
      await act(async () => {
        renderUserSettings({ initialTab: 'tokens', hideTabNav: true });
      });

      await user.click(await screen.findByText('Create New Token'));

      const consent = await screen.findByTestId('mcp-token-consent');
      expect(consent).toBeVisible();
      expect(consent).toHaveTextContent(i18n.t('app.mcpTokenConsent'));
      // The consent sits in the form, in view of the button that acts on it.
      const form = consent.parentElement as HTMLElement;
      expect(within(form).getByRole('button', { name: i18n.t('tokens.createAction') })).toBeInTheDocument();
    });
  });

  // carnet#1212: both counts had one plural form, « 1 active tokens » and
  // « Imported history: 1 activities »; countKey now picks the singular.
  describe('single counts', () => {
    it('counts one active token in the singular', async () => {
      vi.mocked(userApi.getMcpTokens).mockResolvedValueOnce({
        tokens: [
          {
            id: 'tok-1',
            name: 'Claude Desktop',
            token_prefix: 'pmcp_abc',
            expires_at: null,
            last_used_at: null,
            usage_count: 0,
            is_revoked: false,
            created_at: '2026-10-01T00:00:00Z',
          },
        ],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'tokens', hideTabNav: true });
      });
      expect(await screen.findByText('1 active token for AI client connections')).toBeInTheDocument();
    });

    it('counts one imported activity on the Strava card in the singular', async () => {
      getProvidersStatus.mockResolvedValueOnce({
        providers: [
          {
            provider: 'sciotte',
            display_name: 'Strava',
            requires_oauth: false,
            connected: true,
            needs_reauth: false,
            capabilities: ['activities'],
            history: { state: 'not_applicable', sign_in_target: null, archive_source: 'strava_archive' },
          },
        ],
      });
      getImports.mockResolvedValueOnce({
        imports: [
          {
            id: 'job-1',
            source: 'strava_archive',
            status: 'completed',
            total_rows: 1,
            processed_rows: 1,
            imported: 1,
            skipped: 0,
            failed: 0,
            error_code: null,
            earliest_start: '2026-03-01T08:00:00Z',
            latest_start: '2026-03-01T08:00:00Z',
            created_at: '2026-10-27T08:00:00Z',
            updated_at: '2026-10-27T09:00:00Z',
            finished_at: '2026-10-27T09:00:00Z',
            expires_at: null,
            history_held: true,
          },
        ],
      });
      await act(async () => {
        renderUserSettings({ initialTab: 'connections', hideTabNav: true });
      });
      expect(await screen.findByTestId('provider-imported-history-sciotte')).toHaveTextContent(
        'Imported history: 1 activity',
      );
    });
  });
});
