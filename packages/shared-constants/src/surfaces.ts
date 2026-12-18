// ABOUTME: The destinations the Dravr web app offers: top-level surfaces and the settings panes
// ABOUTME: The web tests assert the app implements both lists — the registry is the source, not a mirror

import { SURFACE_CAPABILITIES, type ReplyBlockKind } from './surface-capabilities.generated';

/**
 * The top-level surfaces of the web app, and the route each is served at.
 *
 * This is the single declaration of intent: the web tests
 * (`SurfaceParity.test.tsx`) assert the app delivers what is declared here,
 * mounting the real Dashboard at each route. Adding a surface means editing
 * this file first; those tests then say whether the app has caught up. A
 * route declared nowhere else cannot be linked from a notification and then
 * simply not exist.
 *
 * Settings destinations are not rows here: each one is a pane in
 * {@link SETTINGS_PANES}. The two lists share one id space —
 * {@link destinationRoute} resolves an id in either — so no id appears in both.
 */
export interface UserSurface {
  /** Stable id for the surface, independent of its route. */
  id: string;
  /** What the athlete calls it. */
  label: string;
  /** The Dashboard hash the surface is served at. */
  web: string;
  /**
   * Sidebar label a regular user clicks to reach this surface, or null when
   * it is not a rail destination — reached through the settings
   * gear, through the header bell, or admin-only.
   *
   * Not decoration: the design sweep walks exactly these, and it used to walk a
   * third hand-written list of its own that nothing kept in step with either
   * this registry or the sidebar.
   */
  webNav: string | null;
  /**
   * Reply-block kinds this surface renders, from the generated server
   * catalogue.
   *
   * Empty for every surface that carries no agent reply — a settings screen
   * renders no turn envelope. Only the surfaces that hold a conversation —
   * Home, Plan and Groups — have a non-empty column, and it is read out of
   * the catalogue rather than typed here, so a surface cannot claim an
   * affordance the server never sends it.
   */
  blocks: readonly ReplyBlockKind[];
}

/**
 * What the in-app chat renders, straight from the generated catalogue: the
 * server's `web_chat` row, the AI consent switch (`ai_consent`, carnet#1968)
 * included. The web chat renders that row, and `SurfaceParity.test.tsx` mounts
 * the real renderer on every kind in it.
 */
const CHAT_BLOCKS: readonly ReplyBlockKind[] = SURFACE_CAPABILITIES.web_chat.blocks;

/** A surface that carries no agent reply renders no reply blocks. */
const NO_BLOCKS: readonly ReplyBlockKind[] = [];

export const USER_SURFACES: readonly UserSurface[] = [
  // ---- primary destinations ----
  {
    // Where an athlete lands after sign-in, and where the Dravr logo leads:
    // today's session from the plan, the week around it, and the latest
    // activities with their routes. It is also the athlete's own conversation
    // with Dravr, Today beside it (Phil, 2026-10-05), so it renders every
    // reply block the chat does.
    id: 'home',
    label: 'Home',
    web: 'home',
    webNav: 'Home',
    blocks: CHAT_BLOCKS,
  },
  {
    // The athlete's own plan: the fortnight on a calendar, ideas to fill it,
    // the send to their calendar, and the plan conversation with Dravr beside
    // it (carnet#1843). A coach who does not train, and an admin in the admin
    // console, have no own plan and see no « Plan ».
    id: 'plan',
    label: 'Plan',
    web: 'plan',
    webNav: 'Plan',
    blocks: CHAT_BLOCKS,
  },
  {
    // The rooms the athlete shares with other people. It is called Groups but
    // keeps the `chat` id and route, so every `#chat/<id>` link still lands.
    id: 'chat',
    label: 'Groups',
    web: 'chat',
    webNav: 'Groups',
    blocks: CHAT_BLOCKS,
  },
  {
    id: 'discover',
    label: 'Discover',
    web: 'discover',
    webNav: 'Discover',
    blocks: NO_BLOCKS,
  },
  {
    // The notification feed. Its id is not `notifications`: that id is the
    // settings pane for notification preferences, and the two lists share
    // one id space.
    id: 'notification-center',
    label: 'Notifications',
    web: 'notifications',
    // Not a rail destination: the bell at the top right of Home,
    // Groups and Discover opens it as a sheet (carnet#820).
    webNav: null,
    blocks: NO_BLOCKS,
  },
  {
    // What changed in Dravr, week by week (carnet#2016). Not a rail
    // destination: a published post's notice opens it, and so do Home's
    // question and the About pane. It ships dark behind the `whats_new`
    // flag, so the page itself answers for an account without it.
    id: 'whats-new',
    label: "What's new",
    web: 'whats-new',
    webNav: null,
    blocks: NO_BLOCKS,
  },
  {
    // Plan and usage, gated at runtime (useBillingSurface on web): offered
    // once the server's billing_launch.open switch is on, or to an account
    // that holds a subscription. Closed, neither the rail button nor the deep
    // link serves it.
    id: 'usage',
    label: 'Usage',
    web: 'usage',
    webNav: 'Usage',
    blocks: NO_BLOCKS,
  },
  {
    // The admin's surface. No rail label: the design sweep walks it with the
    // other admin surfaces, not the athlete ones.
    id: 'admin-console',
    label: 'Admin console',
    web: 'users',
    webNav: null,
    blocks: NO_BLOCKS,
  },
] as const;

/** The registry row for a surface id, or null when the registry has no such row. */
export function surfaceById(id: string): UserSurface | null {
  return USER_SURFACES.find((surface) => surface.id === id) ?? null;
}

/**
 * The web sidebar labels a regular user can click, in registry order.
 *
 * The design sweep walks these. It used to carry its own copy of the list —
 * a third surface declaration beside this registry and the sidebar itself —
 * which is how it kept screenshotting eight surfaces while the product had
 * grown past them.
 */
export function webNavLabels(): string[] {
  return USER_SURFACES.map((s) => s.webNav).filter((label): label is string => label !== null);
}

/**
 * A section inside a settings pane.
 *
 * Only panes that group several things name their sections; a pane that is a
 * single destination has none. The ids are what the web app tags each rendered
 * block with, so the grouping is checkable rather than described.
 */
export type SettingsSectionId =
  | 'account-status'
  | 'usage'
  | 'security'
  | 'connected-mcp-apps'
  | 'health-records'
  | 'sign-out'
  | 'whats-new'
  | 'version'
  | 'help'
  | 'legal';

/** The settings panes, by id. */
export type SettingsPaneId =
  | 'profile'
  | 'physiology'
  | 'connections'
  | 'agendas'
  | 'gear'
  | 'tokens'
  | 'api-keys'
  | 'coaching'
  | 'messaging'
  | 'notifications'
  | 'memory'
  | 'privacy'
  | 'about'
  | 'account';

/** One named settings destination, and what it holds. */
export interface SettingsPane {
  /** The pane id, which is also the Dashboard `activeTab` it is served at. */
  id: SettingsPaneId;
  /** Corpus key of the pane's name. */
  nameKey: string;
  /** Corpus key of the one-line hint under the name. */
  hintKey: string;
  /**
   * The sections the pane groups, in render order. Absent when the pane is a
   * single destination with nothing to order.
   */
  holds?: readonly SettingsSectionId[];
  /** The gate the pane rides on: the `api_tokens` server feature flag, or nothing. */
  flag: 'api_tokens' | null;
}

/**
 * Every settings pane, in menu order — the one declaration of the settings
 * destinations: how they are grouped, under which name, holding what, and the
 * route each is served at. The settings tab rail reads it, and so does every
 * link into settings — the connect-a-provider banners, a provider-reauth
 * notification.
 *
 * {@link USER_SURFACES} used to repeat the settings destinations under ids of
 * its own (`data-providers` for `connections`, `coaching-style` for
 * `coaching`, a bare `settings` route for most of the rest), and the app
 * navigated through both. A settings destination is declared here only.
 *
 * `holds` pins the grouping: which sections a pane renders, in which order,
 * so a section moved in the app without moving here fails rather than
 * drifting unnoticed.
 */
export const SETTINGS_PANES: readonly SettingsPane[] = [
  {
    id: 'profile',
    nameKey: 'settingsTabs.profile',
    hintKey: 'settingsTabs.profileHint',
    flag: null,
  },
  {
    // The anchors the athlete's workouts are set on, per sport family, each
    // with its range, source and date (carnet#1516). Read-only: the agent's
    // set_physiology is the one writer. Athlete-only, like the gear ledger.
    id: 'physiology',
    nameKey: 'settingsTabs.physiology',
    hintKey: 'settingsTabs.physiologyHint',
    flag: null,
  },
  {
    id: 'connections',
    nameKey: 'settingsTabs.connections',
    hintKey: 'settingsTabs.connectionsHint',
    flag: null,
  },
  {
    // The calendars Dravr reads when it plans (inside the pane, behind the
    // calendar_sources flag) and the plan calendar it writes to (carnet#2035,
    // carnet#1393). Listed for everyone: the plan-calendar choice is not flagged.
    id: 'agendas',
    nameKey: 'settingsTabs.agendas',
    hintKey: 'settingsTabs.agendasHint',
    flag: null,
  },
  {
    // The shoes the athlete declares and the distance each has (carnet#711).
    // Athlete-only: no coach or other member reads the ledger.
    id: 'gear',
    nameKey: 'settingsTabs.gear',
    hintKey: 'settingsTabs.gearHint',
    flag: null,
  },
  {
    id: 'tokens',
    nameKey: 'settingsTabs.tokens',
    hintKey: 'settingsTabs.tokensHint',
    flag: 'api_tokens',
  },
  {
    id: 'api-keys',
    nameKey: 'settingsTabs.apiKeys',
    hintKey: 'settingsTabs.apiKeysHint',
    flag: 'api_tokens',
  },
  {
    id: 'coaching',
    nameKey: 'settingsTabs.coaching',
    hintKey: 'settingsTabs.coachingHint',
    flag: null,
  },
  {
    id: 'messaging',
    nameKey: 'settingsTabs.messaging',
    hintKey: 'settingsTabs.messagingHint',
    flag: null,
  },
  {
    id: 'notifications',
    nameKey: 'settingsTabs.notifications',
    hintKey: 'settingsTabs.notificationsHint',
    flag: null,
  },
  {
    id: 'memory',
    nameKey: 'settingsTabs.memory',
    hintKey: 'shell.memoryTitle',
    flag: null,
  },
  {
    // The `privacy` pane holds analytics consent, self-serve account deletion
    // and the athlete's health records (owl phase 5), all rendered inline.
    // Privacy names no `holds`.
    id: 'privacy',
    nameKey: 'settingsTabs.privacy',
    hintKey: 'settingsTabs.privacyHint',
    flag: null,
  },
  {
    // What's new comes first, as the pane's hint reads (« Nouveautés, version,
    // conditions »); the web draws it only for an account with `whats_new`.
    id: 'about',
    nameKey: 'settingsTabs.about',
    hintKey: 'settingsTabs.aboutHint',
    holds: ['whats-new', 'version', 'help', 'legal'],
    flag: null,
  },
  {
    id: 'account',
    nameKey: 'settingsTabs.account',
    hintKey: 'settingsTabs.accountHint',
    holds: ['account-status', 'usage', 'security', 'connected-mcp-apps', 'sign-out'],
    flag: null,
  },
];

/**
 * Panes an admin does not get: provider connections, physiology, the gear
 * ledger, messaging, About, coaching style, notification preferences, memory
 * and privacy all describe an athlete's own account. Profile and Account stay:
 * Account holds security and sign-out. Gated on `role`, as the Dashboard gates.
 */
export const ADMIN_HIDDEN_PANES: ReadonlySet<SettingsPaneId> = new Set([
  'connections',
  'agendas',
  'physiology',
  'gear',
  'about',
  'messaging',
  'coaching',
  'notifications',
  'memory',
  'privacy',
]);

/** The pane with this id. */
export function settingsPane(id: SettingsPaneId): SettingsPane {
  const pane = SETTINGS_PANES.find((candidate) => candidate.id === id);
  if (!pane) {
    throw new Error(`No settings pane declared for id "${id}"`);
  }
  return pane;
}

/** A pane's Dashboard hash: the `settings/<pane>` route the Dashboard parses. */
function paneWebRoute(pane: SettingsPane): string {
  return `settings/${pane.id}`;
}

/** The web route that opens a settings pane: the `settings/<pane>` hash the Dashboard parses. */
export function settingsPaneWebRoute(id: SettingsPaneId): string {
  return paneWebRoute(settingsPane(id));
}

/**
 * The web route a destination id opens: a top-level surface from
 * {@link USER_SURFACES}, or a settings pane from {@link SETTINGS_PANES}.
 * Null when neither declares the id.
 *
 * The two lists share one id space — no id is declared in both — so an id
 * names exactly one row. That is what lets a server-side declaration, such as
 * the screen a notification opens, name a destination without knowing which
 * list holds it.
 */
export function destinationRoute(id: string): string | null {
  const surface = surfaceById(id);
  if (surface !== null) {
    return surface.web;
  }
  const pane = SETTINGS_PANES.find((candidate) => candidate.id === id);
  return pane === undefined ? null : paneWebRoute(pane);
}

/**
 * The sections a pane groups, in render order — empty for a pane that is a
 * single destination. The app renders from this, so a section moved there
 * without moving here shows up as a missing block rather than as a layout
 * nobody compared.
 */
export function settingsPaneSections(id: SettingsPaneId): readonly SettingsSectionId[] {
  return settingsPane(id).holds ?? [];
}

/**
 * Where the About pane's help and legal rows go.
 *
 * One address each. Help is the docs hub, where the athlete guides live and
 * whose members part opens to any active Dravr account; legal is the privacy
 * policy, which links the terms, so the one legal row reaches both documents.
 * A second copy of a destination is how the same dead link ships twice, so
 * every placement reads these.
 */
export const HELP_URL = 'https://dravr.ai/docs';
export const LEGAL_URL = 'https://dravr.ai/privacy';

/**
 * The privacy policy's section that describes usage analytics, linked beside
 * every place the app asks for that consent (carnet#1366): the policy has no
 * anchor of its own for the paragraph, so this is the section holding it.
 */
export const ANALYTICS_POLICY_URL = `${LEGAL_URL}#what-we-do-with-it`;

/**
 * The privacy policy's section on What's new by email (carnet#2015), linked
 * under the Settings choice. The site serves the French policy at `/fr/privacy`
 * with the same anchor ids, so a French reader lands on their own text.
 */
export function productUpdatesPolicyUrl(language: string | undefined): string {
  const french = (language ?? '').toLowerCase().startsWith('fr');
  return `${french ? `${SITE_URL}/fr/privacy` : LEGAL_URL}#product-updates`;
}

/**
 * The marketing site the brand lockups and the sign-in page's website link
 * open. Same reasoning as the two above: one address, read by every placement.
 */
export const SITE_URL = 'https://dravr.ai';

/** The release the About pane reports. */
export const APP_VERSION = '1.0.0';
