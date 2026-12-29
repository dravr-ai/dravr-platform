// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Main dashboard orchestrator with admin sidebar and user mode navigation
// ABOUTME: Admin lands on Users, an athlete on Home; delegates data fetching to focused panel components

import {
  useState,
  lazy,
  Suspense,
  useEffect,
  useMemo,
  useCallback,
  useRef,
} from "react";
import { useAuth } from "../hooks/useAuth";
import { useCoachAccessGrantRefresh } from "../hooks/coachAccessHooks";
import { useFeedbackUnread } from "../hooks/useFeedbackUnread";
import { useIsMobile, useIsTablet } from "../hooks/useBreakpoint";
import { useComposerFocused } from "../hooks/useComposerFocused";
import { useOnboardingStatus } from "../hooks/useOnboardingStatus";
import { useBillingSurface } from "../hooks/useBillingSurface";
import {
  useConversationScope,
  usePersonalConversation,
} from "../hooks/useConversationList";
import { clsx } from "clsx";
import {
  BottomTabBar,
  MobileDrawer,
  type MobileNavTab,
} from "./layout/MobileNav";
import {
  ACCOUNT_ROLE_LABEL_KEY,
  ADMIN_HIDDEN_PANES,
  PRODUCT_WORDMARK,
  SITE_URL,
  landsOnPendingCoachHome,
} from "@pierre/shared-constants";
import type { JoinedGroupRoom } from "../hooks/useHeldGroupInvite";
import type { PersonalToday } from "./home/personalToday";
import type { FirstStepRequest } from "./home/FirstStepSheet";
// Explicit /index path avoids macOS case-insensitive collision between
// Dashboard.tsx and dashboard/ directory in Vitest module resolution
import {
  usePendingUsersCount,
  useStoreStatsPendingCount,
  useUnreadConversationsCount,
} from "./dashboard/index";

/**
 * Every tab the render switch below draws, the only ids a route may select.
 *
 * Anything else, an id the product retired (`insights`, `my-coaches`, `groups`,
 * `guardian-config`, `agent-followups`, `agent-notes-audit`) or one that never
 * existed, would select a tab nothing draws: a blank main pane under a working
 * sidebar. A bookmark, a browser history entry or a persisted notification can
 * carry such a hash, and a hand can type one, so it resolves to the role's
 * default instead. Add a tab here when you add its arm to the switch.
 */
const DRAWN_TABS: ReadonlySet<string> = new Set([
  "connections",
  "analytics",
  "billing",
  "usage",
  "activity",
  "engagement",
  "users",
  "configuration",
  "user-tools",
  "platform-settings",
  "claim-verdicts",
  "harness-config",
  "memory-worker",
  "audit",
  ADMIN_FEEDBACK_TAB,
  "impersonation-log",
  "prompts",
  "agents",
  "agent-store",
  "home",
  "plan",
  "chat",
  "discover",
  "settings",
  FEEDBACK_TAB,
  "notifications",
  "coach-replies",
  "whats-new",
]);

/**
 * Old names of a tab that moved. Service Tokens and Admin Tokens were one list
 * on two screens (carnet#1444), so a bookmark of the second opens the first.
 * The Eval Harness tab was retired and its verdict calibration panel moved to
 * Claim Verdicts (carnet#1431), so a bookmark of it opens that screen. Myth
 * Busting and Agent Grades were rollups of the same verdict rows and were
 * retired (carnet#1468), so their bookmarks open Claim Verdicts too.
 */
const MOVED_TABS: ReadonlyMap<string, string> = new Map([
  ["admin-tokens", "connections"],
  ["eval-harness", "claim-verdicts"],
  ["myth-busting", "claim-verdicts"],
  ["agent-grading", "claim-verdicts"],
]);

/**
 * Whether `tab` is nothing the switch draws, outside the caller's role, or
 * gated off. `servesPlan` is whether the caller has an own plan: the « Plan »
 * tab is the athlete's, so a coach who does not train and the admin console
 * have none, and `#plan` takes them to their default. `usageClosed` is
 * whether the Usage gate has answered closed (`useBillingSurface`): a typed
 * or bookmarked `#usage` would otherwise select a tab nothing draws, a blank
 * pane under an empty page heading. While the gate still reads, `#usage` is
 * held rather than sent away on a guess.
 */
function isUnservedTab(
  tab: string,
  isAdminUser: boolean,
  servesPlan: boolean,
  usageClosed: boolean,
): boolean {
  return (
    !DRAWN_TABS.has(tab) ||
    (!isAdminUser && ADMIN_ONLY_TABS.has(tab)) ||
    (tab === "plan" && !servesPlan) ||
    (tab === "usage" && usageClosed)
  );
}

// Lazy load heavy components to reduce initial bundle size
const AnalyticsTab = lazy(() => import("./AnalyticsTab"));
const ActivityTab = lazy(() => import("./ActivityTab"));
const EngagementTab = lazy(() => import("./EngagementTab"));
const UnifiedConnections = lazy(() => import("./UnifiedConnections"));
const UserManagement = lazy(() => import("./UserManagement"));
const UserSettings = lazy(() => import("./UserSettings"));
const AdminSettings = lazy(() => import("./AdminSettings"));
const ChatTab = lazy(() => import("./ChatTab"));
const PersonalChat = lazy(() => import("./home/PersonalChat"));
const FeedbackThread = lazy(() => import("./feedback/FeedbackThread"));
// Home's Today, drawn beside the athlete's conversation: its sections for the
// panel, the drawer or the sheet, and the one line that stands for them above
// the thread on a narrow screen.
const HomeBriefing = lazy(() =>
  import("./home/Home").then((module) => ({ default: module.HomeBriefing })),
);
const TodayPeek = lazy(() =>
  import("./home/TodayPeek").then((module) => ({ default: module.TodayPeek })),
);
// Getting started's slim meter under the conversation's header, for a
// returning athlete (carnet#1528).
const GettingStartedMeter = lazy(() =>
  import("./home/GettingStarted").then((module) => ({
    default: module.GettingStartedMeter,
  })),
);
const PickTeamSheet = lazy(() =>
  import("./home/YourTeam").then((module) => ({
    default: module.PickTeamSheet,
  })),
);
const ChatAppSheet = lazy(() => import("./chatApp/ChatAppSheet"));
const FirstStepSheet = lazy(() => import("./home/FirstStepSheet"));
const ActivityView = lazy(() => import("./activity/ActivityView"));
const AdminConfiguration = lazy(() => import("./AdminConfiguration"));
const UserToolOverrides = lazy(() => import("./UserToolOverrides"));
const SystemCoachesTab = lazy(() => import("./SystemCoachesTab"));
const SystemPromptsTab = lazy(() => import("./SystemPromptsTab"));
const ClaimVerdictsTab = lazy(() => import("./ClaimVerdictsTab"));
// The theory text is ~38 KB; it loads with the first admin screen, not before first paint.
const ScreenTheoryPanel = lazy(() =>
  import("./admin/theory/ScreenTheoryPanel").then((module) => ({
    default: module.ScreenTheoryPanel,
  })),
);
const HarnessConfigTab = lazy(() => import("./HarnessConfigTab"));
const MemoryExtractionMonitorTab = lazy(
  () => import("./MemoryExtractionMonitorTab"),
);
const ImpersonationLogTab = lazy(() => import("./ImpersonationLogTab"));
const AuditTrail = lazy(() => import("./AuditTrail"));
const AdminFeedback = lazy(() => import("./AdminFeedback"));
const CoachStoreManagement = lazy(() => import("./CoachStoreManagement"));
const StoreScreen = lazy(() => import("./StoreScreen"));
const BillingTab = lazy(() => import("./BillingTab"));
const BillingPage = lazy(() => import("./BillingPage"));
const NotificationsPanel = lazy(
  () => import("./notifications/NotificationsPanel"),
);
// A coach's review of what Dravr sent their athletes (carnet#847).
const CoachReplies = lazy(() => import("./coach/CoachReplies"));
// What changed in Dravr, week by week (carnet#2016); behind the whats_new flag.
const WhatsNewPage = lazy(() => import("./whats-new/WhatsNewPage"));
// A coach's Home: À traiter, the team table and the season, behind the switch to their own training.
const CoachHome = lazy(() => import("./coach-home/CoachHome"));
// A coach's Home while their coach access is pending: « Préparer ton coaching » (carnet#1529).
const PendingCoachHome = lazy(() => import("./coach-home/PendingCoachHome"));
// The athlete's own plan, with its strings: French ships them in a chunk of
// their own, so the page renders only once they have landed (carnet#1843).
const PlanPage = lazy(() =>
  Promise.all([import("./plan/PlanPage"), loadLazyStrings("plan")]).then(
    ([page]) => page,
  ),
);
import { ADMIN_ONLY_TABS } from "../constants/adminTabs";
import { PAGE_GUTTER_CLASS, layoutForRoute } from "../constants/surfaceLayout";
import { groupBySection } from "../utils/sidebarSections";
import { loadLazyStrings } from "../i18n/lazyStrings";
import ErrorBoundary from "./ErrorBoundary";
import { useTranslation } from "@pierre/i18n";
import { track } from "../services/analytics";

// Tab definition type with optional badge for notification counts
interface TabDefinition {
  id: string;
  name: string;
  icon: React.ReactNode;
  badge?: number;
  section?: string;
}

import { DravrLogo } from "./DravrLogo";
import { ConnectProviderBanner } from "./ConnectProviderBanner";
import { IconRail, type ModeSwitch } from "./layout/IconRail";
import { ArrowLeftRight, MessageSquare } from "lucide-react";
import SettingsShell from "./settings/SettingsShell";
import { SETTINGS_TABS, type SettingsTab } from "./settings/settingsTabs";
import { parseSettingsSubview } from "./settings/settingsRoute";
import {
  clearSessionRoute,
  markCurrentSessionRoute,
  writeSessionRoute,
} from "../utils/sessionRoute";
import {
  activityViewRoute,
  parseActivitySubview,
  type ActivityRef,
} from "./activity/activityRoute";
import { homeConversationRoute, parseHomeConversation } from "./home/homeRoute";
import { CoachHomeSwitch } from "./coach-home/CoachHomeSwitch";
import { useCoachUnread } from "../hooks/useCoachUnread";
import {
  parseCoachHomeRoute,
  type CoachHomeRoute,
} from "./coach-home/coachHomeRoute";
import { parseChatSubview } from "./chat/chatRoute";
import {
  FEEDBACK_TAB,
  feedbackReplyRoute,
  parseFeedbackAbout,
} from "./feedback/feedbackRoute";
import {
  ADMIN_FEEDBACK_TAB,
  adminFeedbackRoute,
  parseAdminFeedback,
  type AdminFeedbackRef,
} from "./adminFeedbackRoute";
import { actsAsAdmin, hasAdminRole } from "@pierre/shared-types";
import type { FeedbackAbout } from "@pierre/shared-types";

/** A hash segment decoded, or `null` when it is empty or a malformed escape. */
function decodeSegment(segment: string): string | null {
  if (segment === "") return null;
  try {
    return decodeURIComponent(segment);
  } catch (error) {
    if (error instanceof URIError) return null;
    throw error;
  }
}

/** The settings section a `#settings/<section>` hash names, or `null` for none it knows. */
function parseSettingsTab(
  segment: string,
  isAdminUser: boolean,
): SettingsTab | null {
  const id = decodeSegment(segment);
  const entry = SETTINGS_TABS.find((candidate) => candidate.id === id);
  if (entry === undefined || (isAdminUser && ADMIN_HIDDEN_PANES.has(entry.id)))
    return null;
  return entry.id;
}

interface DashboardProps {
  /**
   * The group room a held invite's join just opened (carnet#1648): the Groups
   * tab shows it, on the athlete's conversation when the server filed one.
   */
  joinedRoom?: JoinedGroupRoom | null;
  /** Called once the room above is on screen. */
  onJoinedRoomOpened?: () => void;
}

export default function Dashboard({
  joinedRoom = null,
  onJoinedRoomOpened,
}: DashboardProps) {
  const { user, logout, viewMode, chooseViewMode } = useAuth();
  // A coach-access grant shows on the next navigation, without signing out
  // and in again (carnet#1521).
  useCoachAccessGrantRefresh();
  const { t } = useTranslation();
  // Default tab depends on the shell drawn: the admin console opens on 'users',
  // the athlete app on 'home' — today's plan and the latest activities, where
  // the logo also leads. An admin who chose the athlete mode gets the athlete
  // app (carnet#1631).
  const isAdminUser = actsAsAdmin(user, viewMode);
  // A coach (coach access granted) reviews the replies sent to their athletes.
  const managesRoster = user?.manages_roster === true;
  // A coach still waiting for coach access lands on a coach-shaped Home, never
  // the athlete's (carnet#1529); a grant patches the session and Home becomes
  // the coach Home. The onboarding status is the gate's own read — the gate
  // reads it before the dashboard mounts — so it is already cached here; a
  // read that failed shows the athlete's Home. A coach with access reads it
  // too, for whether they train.
  const onboardingStatus = useOnboardingStatus(!!user);
  const pendingCoach = landsOnPendingCoachHome({
    managesRoster,
    coachesOthers: onboardingStatus.data?.coaches_others === true,
  });
  const homeRoleKnown =
    managesRoster ||
    onboardingStatus.data !== undefined ||
    !onboardingStatus.isLoading;
  // Either coach's Home is coach-shaped and reads its view from `#home/…`.
  const coachShaped = managesRoster || pendingCoach;
  // The « Mes athlètes / Mon entraînement » switch: a coach — with access or
  // waiting for it — who trains too. One who does not train has no other
  // Home and meets no athlete nudge by any route; their own thread stays
  // reachable from the conversation list (carnet#1529). Until the answer
  // reads — still loading, or the server holds no answer (`trains: null`) —
  // a coach keeps the switch: no nudge is taken on a guess (carnet#2060).
  const coachSwitch = coachShaped && onboardingStatus.data?.trains !== false;
  // Athletes who wrote in their room since the coach read it, served by the
  // platform (carnet#1988): the switch badges « Mes athlètes » from Home's
  // own side too. Only a coach with access has rooms to count.
  const coachUnread = useCoachUnread(managesRoster && coachSwitch);
  // The « Plan » tab: the athlete's own plan (carnet#1843). Every athlete has
  // one, coached or not, and so does a coach who trains; a coach who does not
  // train has no training to plan, and the admin console is not the athlete
  // app. While a coach's status reads, the switch above holds, so the tab is
  // offered rather than taken away on a guess.
  const servesPlan = !isAdminUser && (!coachShaped || coachSwitch);
  // « Usage », the athlete's plan page: offered once paid plans open, or to
  // an account that already holds a subscription (carnet#1062). The admin
  // console has none.
  const billingSurface = useBillingSurface(!isAdminUser);
  const usageClosed = billingSurface.settled && !billingSurface.shown;
  // Initialize from URL hash so deep links (#users, #agents, …) survive
  // page reloads and bookmarks. Falls back to role default.
  // Route = `tab[/subview]` encoded in the URL hash (e.g. #groups/<id>,
  // #chat/<conversationId>) so sub-views are deep-linkable and the browser /
  // Android hardware Back button pops them.
  const initialRoute =
    typeof window !== "undefined" ? window.location.hash.replace(/^#/, "") : "";
  const initialSlash = initialRoute.indexOf("/");
  const initialSeg =
    initialSlash === -1 ? initialRoute : initialRoute.slice(0, initialSlash);
  const initialTabSeg = MOVED_TABS.get(initialSeg) ?? initialSeg;
  const initialSubSeg =
    initialSlash === -1 ? "" : initialRoute.slice(initialSlash + 1);
  // Guard the first paint as well as later hash edits. A hand-typed or
  // bookmarked `#users` arrives as a full page load, which never reaches
  // `applyRoute`, so gating only there would leave the very path a user takes
  // wide open.
  const initialFallback = isAdminUser ? "users" : "home";
  const initialTab = isUnservedTab(
    initialTabSeg,
    isAdminUser,
    servesPlan,
    usageClosed,
  )
    ? initialFallback
    : initialTabSeg || initialFallback;
  const [activeTab, setActiveTab] = useState<string>(initialTab);

  // Hash-route mirroring + back/forward handling live below, after the
  // sub-view state declarations (they reference selectedConversation and
  // editingCoachId, which are declared later in the component).
  // User's manual collapse preference (persisted). The EFFECTIVE collapse
  // (`sidebarCollapsed`, derived below) also forces the rail in the tablet band.
  const [userSidebarCollapsed, setUserSidebarCollapsed] = useState(() => {
    return localStorage.getItem("pierre.sidebar_collapsed") === "true";
  });
  // 768–1023 (small tablet / phone landscape) forces the 72px icon rail — the
  // full sidebar would eat the narrow viewport. Below 768 the mobile bottom-bar
  // shell hides the sidebar entirely; at ≥1024 the user's preference governs.
  // Because every width/render check below reads `sidebarCollapsed`, deriving it
  // here forces the rail across the whole sidebar (and auto-disables the resize
  // handle, which only renders when `!sidebarCollapsed`).
  const isTablet = useIsTablet();
  const sidebarCollapsed = userSidebarCollapsed || isTablet;
  // An admin's role is worth a line under the name; an athlete's is not —
  // "user" under one's own name reads as a label with nothing to say. The
  // label is the catalogue's, the one the Account pane prints; every locale
  // writes it the same, so the console stays English whatever the viewer's
  // locale (see `untranslatedScan.ts`).
  const adminRoleBadge = isAdminUser ? t(ACCOUNT_ROLE_LABEL_KEY.admin) : null;
  // An admin moves between the console and the athlete app from the account
  // menu, the phone drawer or the console sidebar (carnet#1631). The route is
  // cleared first: the shell App redraws for the new mode then opens on that
  // mode's default, and Back never returns to the other mode's tab.
  const modeSwitch: ModeSwitch | undefined = hasAdminRole(user)
    ? {
        label: isAdminUser ? t("shell.switchToAthlete") : t("shell.switchToAdmin"),
        onSelect: () => {
          clearSessionRoute();
          chooseViewMode(isAdminUser ? "athlete" : "admin");
        },
      }
    : undefined;
  // User-tunable sidebar width when expanded. The default 260px truncates
  // long chat-session titles and the user button's display name (web QA
  // 2026-05-09); a drag handle lets the user widen the panel to fit
  // their content. Bounds keep it useful — narrower than 220 starts
  // truncating again, wider than 480 swallows half the chat pane.
  const SIDEBAR_MIN_WIDTH = 220;
  const SIDEBAR_MAX_WIDTH = 480;
  // 232px, where the measured product sidebars sit (Linear 232, PostHog 250);
  // Boreal v2 shipped 260. A stored wider preference is honoured as is.
  const SIDEBAR_DEFAULT_WIDTH = 232;
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => {
    const stored = localStorage.getItem("pierre.sidebar_width");
    const parsed = stored ? Number.parseInt(stored, 10) : Number.NaN;
    if (
      Number.isFinite(parsed) &&
      parsed >= SIDEBAR_MIN_WIDTH &&
      parsed <= SIDEBAR_MAX_WIDTH
    ) {
      return parsed;
    }
    return SIDEBAR_DEFAULT_WIDTH;
  });
  const [isResizingSidebar, setIsResizingSidebar] = useState(false);
  const onSidebarResizeStart = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      if (sidebarCollapsed) return;
      event.preventDefault();
      setIsResizingSidebar(true);
      const startX = event.clientX;
      const startWidth = sidebarWidth;
      const handleMove = (moveEvent: PointerEvent) => {
        const delta = moveEvent.clientX - startX;
        const next = Math.min(
          SIDEBAR_MAX_WIDTH,
          Math.max(SIDEBAR_MIN_WIDTH, startWidth + delta),
        );
        setSidebarWidth(next);
      };
      const handleUp = () => {
        window.removeEventListener("pointermove", handleMove);
        window.removeEventListener("pointerup", handleUp);
        window.removeEventListener("pointercancel", handleUp);
        setIsResizingSidebar(false);
        // Persist the final width so the next session opens at the user's
        // chosen size; reading the React state here would close over the
        // stale value, so we read the latest via setState's functional form.
        setSidebarWidth((current) => {
          localStorage.setItem("pierre.sidebar_width", String(current));
          return current;
        });
      };
      window.addEventListener("pointermove", handleMove);
      window.addEventListener("pointerup", handleUp);
      window.addEventListener("pointercancel", handleUp);
    },
    [sidebarCollapsed, sidebarWidth],
  );
  const [showUserMenu, setShowUserMenu] = useState(false);

  // Use hooks from panel components for badge counts.
  // Gate behind admin role so regular users don't trigger 403s on /api/admin/*.
  const pendingUsersCount = usePendingUsersCount(isAdminUser);
  const storeStatsPendingCount = useStoreStatsPendingCount(isAdminUser);
  // The Dravr team's replies in the feedback thread the athlete has not opened.
  const feedbackUnread = useFeedbackUnread();
  // Unread rows, one badge per side of the app: Groups counts the rooms, Home
  // the athlete's own threads. An admin has neither tab, so the list is
  // never fetched for them.
  const unreadGroupsCount = useUnreadConversationsCount("groups", !isAdminUser);
  const unreadPersonalCount = useUnreadConversationsCount(
    "personal",
    !isAdminUser,
  );

  // The Groups tab's open room. The tab keeps its `chat` id, so `#chat/<id>`
  // links — notifications, bookmarks — still land.
  const initialChat =
    initialTabSeg === "chat" ? parseChatSubview(initialSubSeg) : null;
  const [selectedConversation, setSelectedConversation] = useState<
    string | null
  >(initialChat?.conversationId ?? null);
  // A `#chat/<id>` link names a thread without saying which side it lives on.
  // Once the list says, a personal one moves to Home. Only links do this: a
  // room being created in the Groups tab is plain until `/group create` binds
  // it, and must not be pulled away mid-command.
  const [linkedChatConversation, setLinkedChatConversation] = useState<
    string | null
  >(initialChat?.conversationId ?? null);
  // The room whose info a `#chat/<id>/info` link opens — a group link
  // proposal's notice, whose answer waits there. Opened once, then dropped:
  // the route itself keeps only the room, so Back never reopens the drawer.
  const [chatInfoRequest, setChatInfoRequest] = useState<string | null>(
    initialChat?.openInfo ? initialChat.conversationId : null,
  );

  // Home's open conversation, from `#home/chat/<id>`. `null` is the athlete's
  // latest own thread, which is where Home opens.
  const [homeConversation, setHomeConversation] = useState<string | null>(
    initialTabSeg === "home" ? parseHomeConversation(initialSubSeg) : null,
  );
  // The raw subview of `#home/…`, which a coach's Home reads its view from
  // (`team`, `season`, `me`, `athlete/<id>`); the personal Home's own
  // subviews (a conversation, an activity) are parsed above and never match.
  const [homeSub, setHomeSub] = useState<string>(
    initialTabSeg === "home" ? initialSubSeg : "",
  );
  // The athlete whose replies a `#coach-replies/<athleteId>` link opens on.
  const [coachRepliesAthlete, setCoachRepliesAthlete] = useState<string | null>(
    initialTabSeg === "coach-replies" ? decodeSegment(initialSubSeg) : null,
  );
  const personalThread = usePersonalConversation(!isAdminUser);
  const linkedScope = useConversationScope(
    linkedChatConversation,
    !isAdminUser,
  );
  useEffect(() => {
    if (linkedChatConversation === null || linkedScope === undefined) return;
    if (linkedScope === "personal") {
      setHomeConversation(linkedChatConversation);
      setSelectedConversation(null);
      setActiveTab("home");
    }
    // The athlete's own plan thread is the Plan tab's conversation with
    // Dravr, never a row of a list: a link to it opens the tab.
    if (linkedScope === "plan") {
      setSelectedConversation(null);
      setActiveTab(servesPlan ? "plan" : "home");
    }
    setLinkedChatConversation(null);
  }, [linkedChatConversation, linkedScope, servesPlan]);

  // The open settings section, from `#settings/<section>`; `null` is the
  // menu alone on a narrow screen and the first section on a wide one.
  const initialSettings =
    initialTabSeg === "settings" ? parseSettingsSubview(initialSubSeg) : null;
  const [settingsTab, setSettingsTab] = useState<SettingsTab | null>(
    initialSettings ? parseSettingsTab(initialSettings.pane, isAdminUser) : null,
  );
  // The data access request a reminder opens in the privacy pane, from
  // `#settings/privacy/data-access/<id>` (carnet#1659). It opens once: the
  // route keeps only the pane, so Back never reopens the request.
  const [dataAccessRequest, setDataAccessRequest] = useState<string | null>(
    settingsTab === "privacy"
      ? (initialSettings?.dataAccessRequest ?? null)
      : null,
  );

  // The agent reply the feedback thread is about, from
  // `#feedback/reply/<conversation>/<message>` — the link under a thumbs-down.
  const [feedbackAbout, setFeedbackAbout] = useState<FeedbackAbout | null>(
    initialTabSeg === FEEDBACK_TAB ? parseFeedbackAbout(initialSubSeg) : null,
  );
  // The feedback open on the admin's Feedback screen, from
  // `#user-feedback/<kind>/<id>`, which the Slack card's button links.
  const [adminFeedback, setAdminFeedback] = useState<AdminFeedbackRef | null>(
    initialTabSeg === ADMIN_FEEDBACK_TAB
      ? parseAdminFeedback(initialSubSeg)
      : null,
  );
  // The last route outside the feedback thread: the screen each feedback
  // message says it was sent from. Read when a message goes out, never while
  // rendering.
  const feedbackScreen = useRef(
    initialTabSeg === FEEDBACK_TAB ? "" : initialRoute,
  );

  // The activity whose own view is open over Home, from
  // `#home/activity/<provider>/<id>`. The thread about it is the view's own,
  // remembered per activity so a return visit reopens it.
  const [openActivity, setOpenActivity] = useState<ActivityRef | null>(
    initialTabSeg === "home" ? parseActivitySubview(initialSubSeg) : null,
  );

  // The agent whose Discover edit sheet is open, from `#discover/<agentId>`.
  const [editingCoachId, setEditingCoachId] = useState<string | null>(
    initialTabSeg === "discover" && initialSubSeg
      ? decodeURIComponent(initialSubSeg)
      : null,
  );

  // ── URL hash routing ──────────────────────────────────────────────────────
  // Compose the route from the active tab + its open sub-view, so deep links
  // and the Back button operate on sub-views, not just top-level tabs.
  const route = (() => {
    if (activeTab === "discover" && editingCoachId)
      return `discover/${encodeURIComponent(editingCoachId)}`;
    if (activeTab === "chat" && selectedConversation)
      return `chat/${encodeURIComponent(selectedConversation)}`;
    if (activeTab === "home" && openActivity)
      return activityViewRoute(openActivity.provider, openActivity.id);
    if (activeTab === "home" && homeConversation)
      return homeConversationRoute(homeConversation);
    if (activeTab === "coach-replies" && coachRepliesAthlete)
      return `coach-replies/${encodeURIComponent(coachRepliesAthlete)}`;
    // A subview is kept while the role is still being read, so `#home/me`
    // survives the first paint of a coach whose status has not answered.
    if (
      activeTab === "home" &&
      (coachShaped || !homeRoleKnown) &&
      homeSub !== "" &&
      parseCoachHomeRoute(homeSub) !== null
    ) {
      return `home/${homeSub}`;
    }
    if (activeTab === "settings" && settingsTab)
      return `settings/${settingsTab}`;
    if (activeTab === ADMIN_FEEDBACK_TAB && adminFeedback)
      return adminFeedbackRoute(adminFeedback);
    if (activeTab === FEEDBACK_TAB && feedbackAbout) {
      return feedbackReplyRoute(
        feedbackAbout.conversation_id,
        feedbackAbout.message_id,
      );
    }
    return activeTab;
  })();

  // Mirror route → location.hash. First sync REPLACES (no spurious back-entry
  // for the initial / bookmarked route); every later change PUSHES so the
  // browser back button and Android hardware Back walk back through visited
  // tabs AND sub-views instead of exiting the app. A back-driven hashchange
  // updates state, this effect re-runs, `current === route` skips the push —
  // no loop, no duplicate entry. The route doubles as the $pageview path.
  const hashSyncedOnce = useRef(false);
  useEffect(() => {
    if (typeof window === "undefined") return;
    const current = window.location.hash.replace(/^#/, "");
    // Every entry is marked as this session's route (see utils/sessionRoute):
    // a sign-out rewrites a marked route away, so the next sign-in lands on
    // the role default instead of reopening the page the session ended on.
    if (current !== route) {
      writeSessionRoute(route, hashSyncedOnce.current ? "push" : "replace");
    } else {
      markCurrentSessionRoute();
    }
    hashSyncedOnce.current = true;
    if (!route.startsWith(FEEDBACK_TAB)) feedbackScreen.current = route;
    track({ name: "$pageview", props: { path: `/${route}` } });
  }, [route]);

  // Parse a `tab[/subview]` route and restore both the active tab and its
  // sub-view. An emptied route resets to the role default rather than
  // stranding the previous view. Shared by the hashchange listener
  // (back/forward, external hash edits) and in-app navigators — e.g. the
  // notifications panel, which deep-links an agent "Reply" to
  // `chat/<conversationId>` so the reply opens that thread.
  const applyRoute = useCallback(
    (raw: string) => {
      const slash = raw.indexOf("/");
      const fallback = isAdminUser ? "users" : "home";
      const named = (slash === -1 ? raw : raw.slice(0, slash)) || fallback;
      const requested = MOVED_TABS.get(named) ?? named;
      // The sidebar only offers tabs for the caller's role, but the hash is
      // user-editable: typing `#users` as a regular user mounted the admin
      // UserManagement pane. The server refuses the data (every /api/admin call
      // 403s), so nothing leaked — but the pane still rendered its filter chrome
      // and then retried the 403 on a loop. Resolve an out-of-role tab back to
      // the role's own default instead of mounting a surface it cannot use.
      const tab = isUnservedTab(requested, isAdminUser, servesPlan, usageClosed)
        ? fallback
        : requested;
      // A rewritten hash typed while the fallback tab is already active changes
      // no state, so the route effect below never runs and the stale hash would
      // stay in the address bar. Replace it here — never push, so Back does not
      // walk into the retired route again.
      if (tab !== named && typeof window !== "undefined") {
        writeSessionRoute(tab, "replace");
      }
      // A resolved-away tab takes its sub-view with it. `#groups/<groupId>`
      // resolving to chat used to keep the segment and hand the group's id to
      // the chat pane as a conversation id — a thread that does not exist.
      const sub = tab !== requested || slash === -1 ? "" : raw.slice(slash + 1);
      setActiveTab(tab);
      setEditingCoachId(
        tab === "discover" && sub ? decodeURIComponent(sub) : null,
      );
      const chat = tab === "chat" ? parseChatSubview(sub) : null;
      const chatConversation = chat?.conversationId ?? null;
      setSelectedConversation(chatConversation);
      setLinkedChatConversation(chatConversation);
      setChatInfoRequest(chat?.openInfo ? chat.conversationId : null);
      setHomeConversation(tab === "home" ? parseHomeConversation(sub) : null);
      setHomeSub(tab === "home" ? sub : "");
      setCoachRepliesAthlete(
        tab === "coach-replies" ? decodeSegment(sub) : null,
      );
      const activity = tab === "home" ? parseActivitySubview(sub) : null;
      // A fresh object per route would reset the view's thread on every hash
      // event; the same activity keeps its state.
      setOpenActivity((open) =>
        activity !== null &&
        open !== null &&
        open.provider === activity.provider &&
        open.id === activity.id
          ? open
          : activity,
      );
      const settingsSub = tab === "settings" ? parseSettingsSubview(sub) : null;
      const pane = settingsSub
        ? parseSettingsTab(settingsSub.pane, isAdminUser)
        : null;
      // A refused section changes no state when the menu is already open, so this
      // hash needs the same replace as the rewritten tab above.
      if (
        tab === "settings" &&
        sub !== "" &&
        pane === null &&
        typeof window !== "undefined"
      ) {
        writeSessionRoute(tab, "replace");
      }
      setSettingsTab(pane);
      setDataAccessRequest(
        pane === "privacy" ? (settingsSub?.dataAccessRequest ?? null) : null,
      );
      setFeedbackAbout(tab === FEEDBACK_TAB ? parseFeedbackAbout(sub) : null);
      setAdminFeedback(
        tab === ADMIN_FEEDBACK_TAB ? parseAdminFeedback(sub) : null,
      );
    },
    [isAdminUser, servesPlan, usageClosed],
  );

  // React to back/forward and external hash edits.
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onHashChange = () =>
      applyRoute(window.location.hash.replace(/^#/, ""));
    window.addEventListener("hashchange", onHashChange);
    return () => window.removeEventListener("hashchange", onHashChange);
  }, [applyRoute]);

  // An account without What's new that reaches `#whats-new` — a bookmark, a
  // notice read on another device — is taken home in place of the entry, so
  // Back never walks into the page again. Only the page can tell: the flag is
  // read after the first paint.
  const leaveWhatsNew = useCallback(() => {
    if (typeof window !== "undefined") writeSessionRoute("home", "replace");
    applyRoute("home");
  }, [applyRoute]);

  // A held invite's join opens the room it joined, as a notification's link
  // to the thread would: the join notice waits there, unread. A room the
  // server could not file opens on the Groups list, where it is filed on
  // first open.
  useEffect(() => {
    if (joinedRoom === null) return;
    applyRoute(
      joinedRoom.conversationId === null
        ? "chat"
        : `chat/${encodeURIComponent(joinedRoom.conversationId)}`,
    );
    onJoinedRoomOpened?.();
  }, [joinedRoom, applyRoute, onJoinedRoomOpened]);

  // The role can change under a mounted dashboard: the account cached by this
  // browser renders first and the session's own replaces it, so an admin
  // demoted since the last visit starts as one and stops being one a moment
  // later. The first-load guard and `applyRoute` each ran once for the role
  // they saw; without this the admin pane stayed mounted for a plain user
  // until the next navigation. Re-resolving the current hash sends an
  // out-of-role tab to the role's default and replaces the entry, so Back
  // does not walk into it again. The render in between draws nothing (see
  // the guard before the shell's `return`).
  // The same holds for « Plan »: a pending coach reads as an athlete until
  // their status answers, and one who does not train has no plan to show.
  // And for « Usage »: a deep link held while the billing gate read goes to
  // the default once the gate answers closed.
  useEffect(() => {
    if (typeof window === "undefined") return;
    if (
      (!isAdminUser && ADMIN_ONLY_TABS.has(activeTab)) ||
      (activeTab === "plan" && !servesPlan) ||
      (activeTab === "usage" && usageClosed)
    ) {
      applyRoute(window.location.hash.replace(/^#/, ""));
    }
  }, [isAdminUser, servesPlan, usageClosed, activeTab, applyRoute]);

  // Close user menu when clicking outside
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (
        showUserMenu &&
        !(e.target as Element).closest(".user-menu-container")
      ) {
        setShowUserMenu(false);
      }
    };
    document.addEventListener("click", handleClickOutside);
    return () => document.removeEventListener("click", handleClickOutside);
  }, [showUserMenu]);

  // Tab definitions for admin users, grouped into sidebar sections
  const adminTabs: TabDefinition[] = useMemo(
    () => [
      {
        id: "users",
        name: "Users",
        section: "Platform",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z"
            />
          </svg>
        ),
        badge: pendingUsersCount > 0 ? pendingUsersCount : undefined,
      },
      // What athletes told the team: thumbs, reactions, written messages (carnet#2203).
      {
        id: ADMIN_FEEDBACK_TAB,
        name: "Feedback",
        section: "Platform",
        icon: <MessageSquare className="w-5 h-5" aria-hidden="true" />,
      },
      {
        id: "agents",
        name: "Agents",
        section: "Coaching",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M5.121 17.804A13.937 13.937 0 0112 16c2.5 0 4.847.655 6.879 1.804M15 10a3 3 0 11-6 0 3 3 0 016 0zm6 2a9 9 0 11-18 0 9 9 0 0118 0z"
            />
          </svg>
        ),
      },
      {
        id: "agent-store",
        name: "Agent Store",
        section: "Coaching",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M3 3h2l.4 2M7 13h10l4-8H5.4M7 13L5.4 5M7 13l-2.293 2.293c-.63.63-.184 1.707.707 1.707H17m0 0a2 2 0 100 4 2 2 0 000-4zm-8 2a2 2 0 11-4 0 2 2 0 014 0z"
            />
          </svg>
        ),
        badge: storeStatsPendingCount > 0 ? storeStatsPendingCount : undefined,
      },
      {
        id: "configuration",
        name: "Tool Management",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M12 6V4m0 2a2 2 0 100 4m0-4a2 2 0 110 4m-6 8a2 2 0 100-4m0 4a2 2 0 110-4m0 4v2m0-6V4m6 6v10m6-2a2 2 0 100-4m0 4a2 2 0 110-4m0 4v2m0-6V4"
            />
          </svg>
        ),
      },
      {
        id: "user-tools",
        name: "User Tools",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M16 7a4 4 0 11-8 0 4 4 0 018 0zM12 14a7 7 0 00-7 7h9m3-6l2 2 4-4"
            />
          </svg>
        ),
      },
      {
        id: "prompts",
        name: "Prompts",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
            />
          </svg>
        ),
      },
      {
        id: "platform-settings",
        name: "Platform Settings",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z"
            />
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M15 12a3 3 0 11-6 0 3 3 0 016 0z"
            />
          </svg>
        ),
      },
      {
        id: "claim-verdicts",
        name: "Claim Verdicts",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.031 9-11.622 0-1.042-.133-2.052-.382-3.016z"
            />
          </svg>
        ),
      },
      {
        id: "memory-worker",
        name: "Memory Worker",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M4 7v10a2 2 0 002 2h12a2 2 0 002-2V7M4 7a2 2 0 012-2h12a2 2 0 012 2M4 7l8 6 8-6"
            />
          </svg>
        ),
      },
      {
        id: "activity",
        name: "Activity",
        section: "Platform",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M13 10V3L4 14h7v7l9-11h-7z"
            />
          </svg>
        ),
      },
      {
        id: "engagement",
        name: "Engagement",
        section: "Platform",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z"
            />
          </svg>
        ),
      },
      // What admins did, from the console, pierre-cli and service tokens (carnet#1391).
      {
        id: "audit",
        name: "Audit",
        section: "Platform",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M9 5H7a2 2 0 00-2 2v12a2 2 0 002 2h10a2 2 0 002-2V7a2 2 0 00-2-2h-2M9 5a2 2 0 002 2h2a2 2 0 002-2M9 5a2 2 0 012-2h2a2 2 0 012 2m-3 7h3m-3 4h3m-6-4h.01M9 16h.01"
            />
          </svg>
        ),
      },
      {
        id: "connections",
        name: "API Tokens",
        section: "Developer",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
            />
          </svg>
        ),
      },
      {
        id: "analytics",
        name: "Analytics",
        section: "Developer",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
            />
          </svg>
        ),
      },
      // The LLM-usage export, for reconciling an invoice: no paid plan behind it.
      {
        id: "billing",
        name: "Billing",
        section: "Platform",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M3 10h18M7 15h2m-2 4h2m4-4h6m-6 4h6M5 5h14a2 2 0 012 2v12a2 2 0 01-2 2H5a2 2 0 01-2-2V7a2 2 0 012-2z"
            />
          </svg>
        ),
      },
      {
        id: "harness-config",
        name: "Harness Config",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M11 4a2 2 0 114 0v1a1 1 0 001 1h3a1 1 0 011 1v3a1 1 0 01-1 1h-1a2 2 0 100 4h1a1 1 0 011 1v3a1 1 0 01-1 1h-3a1 1 0 01-1-1v-1a2 2 0 10-4 0v1a1 1 0 01-1 1H7a1 1 0 01-1-1v-3a1 1 0 00-1-1H4a2 2 0 110-4h1a1 1 0 001-1V7a1 1 0 011-1h3a1 1 0 001-1V4z"
            />
          </svg>
        ),
      },
      {
        id: "impersonation-log",
        name: "Impersonation log",
        section: "Configuration",
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M5.121 17.804A13.937 13.937 0 0112 16c2.5 0 4.847.655 6.879 1.804M15 10a3 3 0 11-6 0 3 3 0 016 0zm6 2a9 9 0 11-18 0 9 9 0 0118 0z"
            />
          </svg>
        ),
      },
    ],
    [pendingUsersCount, storeStatsPendingCount],
  );

  // Regular user tabs — the destinations of the rail. Settings is reached
  // from the gear and the avatar, and a provider connection is configuration,
  // so it lives under Settings rather than beside Chat. Home comes first: it
  // is where sign-in lands.
  const regularTabs: TabDefinition[] = useMemo(
    () => [
      {
        id: "home",
        name: t("nav.home"),
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6"
            />
          </svg>
        ),
        badge: unreadPersonalCount > 0 ? unreadPersonalCount : undefined,
      },
      // Plan: the athlete's own plan, beside Home (carnet#1843). No badge:
      // one would put the plan's read in the entry bundle.
      ...(servesPlan
        ? [
            {
              id: "plan",
              name: t("nav.plan"),
              icon: (
                <svg
                  className="w-5 h-5"
                  aria-hidden="true"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M8 7V3m8 4V3m-9 8h10M5 21h14a2 2 0 002-2V7a2 2 0 00-2-2H5a2 2 0 00-2 2v12a2 2 0 002 2z"
                  />
                </svg>
              ),
            },
          ]
        : []),
      // Groups: the rooms the athlete shares with other people. The athlete's
      // own conversation with Dravr is Home's (Phil, 2026-10-05); the tab keeps
      // its `chat` id so every `#chat/…` link still resolves.
      {
        id: "chat",
        name: t("nav.groups"),
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z"
            />
          </svg>
        ),
        badge: unreadGroupsCount > 0 ? unreadGroupsCount : undefined,
      },
      // A coach steps in after the fact on what Dravr sent their athletes: the
      // replies, their verdicts, a flag and a correction (carnet#847).
      ...(managesRoster
        ? [
            {
              id: "coach-replies",
              name: t("coachReview.nav"),
              icon: (
                <svg
                  className="w-5 h-5"
                  aria-hidden="true"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M8 10h8M8 14h5m-9 6l2.5-2.5H18a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v14z"
                  />
                </svg>
              ),
            },
          ]
        : []),
      // The agent library is a pinned section of Discover, not a tab of its own.
      {
        id: "discover",
        name: t("nav.discover"),
        icon: (
          <svg
            className="w-5 h-5"
            aria-hidden="true"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2}
              d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
            />
          </svg>
        ),
      },
      // Notifications are not a destination of the rail: the bell at the top
      // right of Home, Groups and Discover carries the unread count and opens
      // them in a sheet (carnet#820). `#notifications` still renders the page.
      // Usage renders the billing surface, once billing opens (useBillingSurface).
      ...(billingSurface.shown
        ? [
            {
              id: "usage",
              name: t("nav.usage"),
              icon: (
                <svg
                  className="w-5 h-5"
                  aria-hidden="true"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M3 10h18M7 15h2m-2 4h2m4-4h6m-6 4h6M5 5h14a2 2 0 012 2v12a2 2 0 01-2 2H5a2 2 0 01-2-2V7a2 2 0 012-2z"
                  />
                </svg>
              ),
            },
          ]
        : []),
    ],
    [
      managesRoster,
      servesPlan,
      billingSurface.shown,
      unreadGroupsCount,
      unreadPersonalCount,
      t,
    ],
  );

  // For admin users, use sidebar tabs
  // Grouped so each section is one run: the rail draws a header per run.
  const tabs = useMemo(
    () => groupBySection(isAdminUser ? adminTabs : regularTabs),
    [isAdminUser, adminTabs, regularTabs],
  );
  // Whether this surface takes the shell's gutter or paints to the pane edges.
  const pageLayout = layoutForRoute(activeTab);

  // Mobile navigation state — bottom tab bar pins the high-traffic destinations
  // and the rest fall into the off-canvas drawer. Active <768px only.
  const isMobile = useIsMobile();
  const [drawerOpen, setDrawerOpen] = useState(false);
  // Home's Pick your team, over the page rather than inside Today's sheet.
  const [teamPickerOpen, setTeamPickerOpen] = useState(false);
  // Getting started's chat-app sheet, over the page the same way.
  const [chatAppOpen, setChatAppOpen] = useState(false);
  // A first step's sheet — the health check, the goal and the why, the
  // cadence — over the page the same way (carnet#1530).
  const [firstStep, setFirstStep] = useState<FirstStepRequest | null>(null);
  // While the athlete types, a phone's tab bar steps aside so the composer
  // sits on the keyboard (Phil, 2026-10-05).
  const composing = useComposerFocused();

  // Home's Today for the personal surface: the briefing's sections, which
  // draft into the open conversation, and the one line above it on a phone
  // or a tablet.
  const personalToday = useMemo<PersonalToday>(
    () => ({
      panel: (actions, compact) => (
        <Suspense
          fallback={
            <div className="flex justify-center py-8">
              <div className="pierre-spinner"></div>
            </div>
          }
        >
          <HomeBriefing
            onNavigate={applyRoute}
            actions={actions}
            // The picker opens over the page, not inside the Today sheet,
            // which steps aside first on a narrow screen.
            onPickTeam={() => {
              actions.dismiss();
              setTeamPickerOpen(true);
            }}
            onOpenChatApp={() => {
              actions.dismiss();
              setChatAppOpen(true);
            }}
            onOpenFirstStep={(request) => {
              actions.dismiss();
              setFirstStep(request);
            }}
            compact={compact}
          />
        </Suspense>
      ),
      peek: (onOpen, hidden) => (
        <Suspense fallback={null}>
          <TodayPeek onOpen={onOpen} hidden={hidden} />
        </Suspense>
      ),
      meter: (actions) => (
        <Suspense fallback={null}>
          <GettingStartedMeter
            onNavigate={applyRoute}
            actions={actions}
            onOpenChatApp={() => {
              actions.dismiss();
              setChatAppOpen(true);
            }}
            onOpenFirstStep={(request) => {
              actions.dismiss();
              setFirstStep(request);
            }}
          />
        </Suspense>
      ),
    }),
    [applyRoute],
  );

  // The coach's Home view `#home/…` names — null for an athlete, and for the
  // subviews of the personal Home (a conversation, an activity), which a
  // coach reaches under "Mon entraînement". A coach who does not train has no
  // "Mon entraînement": `#home/me` is their coach Home, or their pending Home.
  const coachHomeView: CoachHomeRoute | null =
    coachShaped && openActivity === null && homeConversation === null
      ? parseCoachHomeRoute(homeSub)
      : null;
  const showsCoachHome =
    coachHomeView !== null && (coachHomeView.view !== "me" || !coachSwitch);

  // A coach who does not train reaches their own thread from the
  // conversation list or a link: it opens without Today, which holds nothing
  // of theirs — no Getting started, no plan (carnet#1529).
  const personalHome = (
    <PersonalChat
      selectedConversation={homeConversation ?? personalThread.id}
      onSelectConversation={setHomeConversation}
      onNavigate={applyRoute}
      resolving={homeConversation === null && personalThread.isLoading}
      today={coachShaped && !coachSwitch ? undefined : personalToday}
    />
  );
  // For regular users, pin Home / Groups / Discover to the bottom bar and
  // route the rest through the drawer; each of the three carries the bell.
  // An athlete with a plan gets five slots: Accueil · Plan · Groupes ·
  // Découvrir · Menu (Phil, carnet#1843).
  // For admin users we use the first three tabs (Users / Agents / Agent Store) as the primary slots.
  const primaryTabIds = useMemo<string[]>(() => {
    if (isAdminUser) {
      return ["users", "agents", "agent-store"];
    }
    return servesPlan
      ? ["home", "plan", "chat", "discover"]
      : ["home", "chat", "discover"];
  }, [isAdminUser, servesPlan]);
  const primaryMobileTabs: MobileNavTab[] = useMemo(() => {
    return primaryTabIds
      .map((id) => tabs.find((t) => t.id === id))
      .filter((t): t is TabDefinition => Boolean(t))
      .map((t) => ({ id: t.id, name: t.name, icon: t.icon, badge: t.badge }));
  }, [primaryTabIds, tabs]);
  const secondaryMobileTabs: MobileNavTab[] = useMemo(() => {
    const primary = new Set(primaryTabIds);
    return tabs
      .filter((t) => !primary.has(t.id))
      .map((t) => ({ id: t.id, name: t.name, icon: t.icon, badge: t.badge }));
  }, [primaryTabIds, tabs]);
  const drawerHasBadge = useMemo(
    () =>
      feedbackUnread > 0 ||
      secondaryMobileTabs.some((t) => t.badge !== undefined && t.badge > 0),
    [feedbackUnread, secondaryMobileTabs],
  );

  // Close the drawer whenever the user picks a tab (selection handles it
  // itself, but also defend against external state changes like deep links).
  useEffect(() => {
    if (!isMobile) setDrawerOpen(false);
  }, [isMobile]);

  // The rail is what an athlete sees; the conversation list lives inside the
  // chat pane. An admin keeps the expanded sidebar — twenty destinations
  // do not fit a column of icons.
  const railWidth = 72;
  const asideWidth = isAdminUser
    ? sidebarCollapsed
      ? 72
      : sidebarWidth
    : railWidth;

  // The rail and the admin sidebar are fixed to the left edge from md up, so
  // the strips App mounts above the dashboard (offline, install, impersonation)
  // would run under them. The live width is published for those strips while
  // the dashboard is mounted, and withdrawn with it: sign-in and onboarding
  // have no rail, and their strips start at the edge.
  useEffect(() => {
    const root = document.documentElement;
    root.style.setProperty("--shell-aside-width", `${asideWidth}px`);
    return () => {
      root.style.removeProperty("--shell-aside-width");
    };
  }, [asideWidth]);

  // Desktop only: the sidebar itself is hidden below md. Expanded, the toggle
  // ends the lockup row, where a sidebar keeps it; collapsed, no row is wide
  // enough, so it joins the footer's column of icon buttons.
  const collapseToggle = (
    <button
      onClick={() => {
        const next = !userSidebarCollapsed;
        localStorage.setItem("pierre.sidebar_collapsed", String(next));
        setUserSidebarCollapsed(next);
      }}
      className="hidden lg:flex text-outline hover:text-primary transition-colors flex-shrink-0 touch-target items-center justify-center"
      title={sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar"}
      aria-label={sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar"}
    >
      <svg
        className={clsx(
          "w-4 h-4 text-on-surface-variant transition-transform duration-300",
          sidebarCollapsed && "rotate-180",
        )}
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          strokeLinecap="round"
          strokeLinejoin="round"
          strokeWidth={2}
          d="M15 19l-7-7 7-7"
        />
      </svg>
    </button>
  );

  // The effect above sends an account that lost the role away, but it runs
  // after the render that lost it. That render draws nothing: no admin pane
  // is ever on screen for a plain user, so none of them asks who is looking.
  if (!isAdminUser && ADMIN_ONLY_TABS.has(activeTab)) return null;

  return (
    <div className="min-h-dvh bg-surface flex">
      {!isAdminUser && (
        <IconRail
          tabs={tabs.map((tab) => ({
            id: tab.id,
            name: tab.name,
            icon: tab.icon,
            badge: tab.badge,
          }))}
          activeTab={activeTab}
          onSelect={(id) => {
            setActiveTab(id);
            if (id === "chat") setSelectedConversation(null);
          }}
          onOpenSettings={() => setActiveTab("settings")}
          onSendFeedback={() => applyRoute(FEEDBACK_TAB)}
          onSignOut={logout}
          onHome={() => applyRoute("home")}
          settingsActive={activeTab === "settings"}
          userInitial={
            (user?.display_name || user?.email)?.charAt(0).toUpperCase() ?? "?"
          }
          userLabel={user?.display_name || user?.email || ""}
          feedbackUnread={feedbackUnread}
          modeSwitch={modeSwitch}
        />
      )}
      {/* Vertical Sidebar - Dark.
          Width animates only when toggling collapse; while the user is
          actively dragging the resize handle we suspend the transition
          so the cursor tracks the edge in real time. */}
      {isAdminUser && (
        <aside
          className={clsx(
            "hidden md:flex fixed left-0 top-0 h-dvh bg-surface border-r ghost-border flex-col z-40 overflow-hidden",
            isResizingSidebar ? "" : "transition-all duration-300 ease-in-out",
          )}
          style={{ width: sidebarCollapsed ? 72 : sidebarWidth }}
        >
          {/* Logo Section */}
          <div
            className={clsx(
              "flex h-[52px] items-center border-b ghost-border transition-all duration-300",
              sidebarCollapsed
                ? "px-3 justify-center"
                : "pl-4 pr-2 gap-2.5 justify-between",
            )}
          >
            {/* The lockup opens the marketing site in a new tab so the admin
              keeps their place. Collapsed, the wordmark is gone, so the brand
              name becomes the link's label instead. */}
            <a
              href={SITE_URL}
              target="_blank"
              rel="noopener noreferrer"
              aria-label={sidebarCollapsed ? PRODUCT_WORDMARK : undefined}
              data-testid="sidebar-lockup-link"
              className="flex items-center gap-2.5 rounded-lg focus-ring"
            >
              <DravrLogo size={sidebarCollapsed ? 32 : 24} />
              {!sidebarCollapsed && (
                <span className="font-display text-base font-semibold tracking-brand text-primary">
                  {PRODUCT_WORDMARK}
                </span>
              )}
            </a>
            {!sidebarCollapsed && collapseToggle}
          </div>

          {/* Navigation Items. On the Chat tab the nav keeps its own height
            and the conversation pane below takes the rest of the column —
            the list is the sidebar's main content there, not a footnote
            under the tabs. */}
          <nav className="flex-1 overflow-x-hidden overflow-y-auto py-2">
            <ul className="space-y-px px-2.5">
              {tabs.map((tab, index) => {
                // Render section header when the section changes
                const prevTab = index > 0 ? tabs[index - 1] : null;
                const showSection =
                  isAdminUser &&
                  !sidebarCollapsed &&
                  tab.section &&
                  tab.section !== prevTab?.section;
                const showDivider =
                  isAdminUser &&
                  sidebarCollapsed &&
                  tab.section &&
                  tab.section !== prevTab?.section &&
                  index > 0;

                return (
                  <li key={tab.id}>
                    {showSection && (
                      <div
                        className={clsx(
                          "px-2.5 pt-4 pb-1 text-xs font-medium text-outline",
                          index === 0 && "!pt-2",
                        )}
                      >
                        {tab.section}
                      </div>
                    )}
                    {showDivider && (
                      <div className="my-2 border-t ghost-border" />
                    )}
                    <button
                      onClick={() => {
                        setActiveTab(tab.id);
                        // Reset conversation selection when clicking Chat tab to show agent selection
                        if (tab.id === "chat") {
                          setSelectedConversation(null);
                        }
                      }}
                      className={clsx(
                        "group relative flex h-8 w-full items-center gap-2.5 rounded-lg px-2.5 text-sm font-medium transition-all duration-200 touch-target [&_svg]:h-4 [&_svg]:w-4",
                        {
                          "bg-primary-container text-on-primary-container":
                            activeTab === tab.id,
                          "text-on-surface-variant hover:bg-surface-container-low hover:text-on-surface":
                            activeTab !== tab.id,
                        },
                        sidebarCollapsed && "justify-center",
                      )}
                      title={sidebarCollapsed ? tab.name : undefined}
                    >
                      <div className="relative flex-shrink-0">
                        {tab.icon}
                        {tab.badge && (
                          <span
                            data-testid="pending-users-badge"
                            className="absolute -top-1.5 -right-1.5 bg-primary text-on-primary text-xs rounded-full h-[18px] min-w-[18px] px-1 flex items-center justify-center font-semibold ring-2 ring-surface"
                          >
                            {tab.badge}
                          </span>
                        )}
                      </div>
                      {!sidebarCollapsed && <span>{tab.name}</span>}
                      {/* Tooltip for collapsed state */}
                      {sidebarCollapsed && (
                        <div className="absolute left-full ml-2 px-2 py-1 bg-surface-container-lowest border ghost-border shadow-floating text-on-surface text-xs rounded-lg opacity-0 group-hover:opacity-100 pointer-events-none whitespace-nowrap transition-opacity z-50">
                          {tab.name}
                        </div>
                      )}
                    </button>
                  </li>
                );
              })}
            </ul>
          </nav>

          {/* User Profile Section - Bottom of sidebar */}
          <div
            className={clsx(
              "border-t ghost-border",
              sidebarCollapsed ? "p-1.5" : "px-2 py-1.5",
            )}
          >
            <div
              className={clsx(
                "flex items-center",
                sidebarCollapsed ? "flex-col gap-1" : "gap-2",
              )}
            >
              {/* Clickable user area - navigates to user Settings */}
              <button
                onClick={() => setActiveTab("settings")}
                className={clsx(
                  "flex items-center gap-2 rounded-lg transition-all duration-200 hover:bg-surface-container-low",
                  sidebarCollapsed ? "p-1 flex-col" : "flex-1 min-w-0 p-1.5",
                )}
                title="Open Settings"
                // Expanded, the button is named by the user's name it shows, so a
                // voice user can say what they see (WCAG 2.5.3); "Open Settings"
                // stays its tooltip. Collapsed, only the avatar letter shows.
                aria-label={sidebarCollapsed ? "Open Settings" : undefined}
              >
                {/* User Avatar with online indicator */}
                <div className="relative flex-shrink-0" aria-hidden="true">
                  <div className="flex h-7 w-7 items-center justify-center rounded-full bg-primary-container">
                    <span className="text-xs font-semibold text-on-primary-container">
                      {(user?.display_name || user?.email)
                        ?.charAt(0)
                        .toUpperCase()}
                    </span>
                  </div>
                  {/* Online status dot */}
                  <div className="absolute -bottom-0.5 -right-0.5 w-2.5 h-2.5 bg-success rounded-full border-2 border-surface" />
                </div>

                {!sidebarCollapsed && (
                  <div className="flex-1 min-w-0 text-left">
                    <p className="text-xs font-medium text-on-surface truncate leading-tight">
                      {user?.display_name || user?.email}
                    </p>
                    {adminRoleBadge && (
                      <span className="text-xs text-on-surface-variant">
                        {adminRoleBadge}
                      </span>
                    )}
                  </div>
                )}
              </button>

              {sidebarCollapsed && collapseToggle}

              {/* Settings gear icon - visible shortcut to user settings */}
              <button
                onClick={() => setActiveTab("settings")}
                className={clsx(
                  "text-outline hover:text-primary transition-colors flex-shrink-0 flex items-center justify-center",
                  "touch-target",
                  activeTab === "settings" && "text-primary",
                )}
                title="Settings"
                aria-label="Settings"
              >
                <svg
                  className="w-4 h-4"
                  aria-hidden="true"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z"
                  />
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M15 12a3 3 0 11-6 0 3 3 0 016 0z"
                  />
                </svg>
              </button>

              {modeSwitch && (
                <button
                  type="button"
                  onClick={modeSwitch.onSelect}
                  className="text-outline hover:text-primary transition-colors flex-shrink-0 touch-target flex items-center justify-center"
                  title={modeSwitch.label}
                  aria-label={modeSwitch.label}
                  data-testid="switch-view-mode"
                >
                  <ArrowLeftRight className="w-4 h-4" aria-hidden="true" />
                </button>
              )}

              {/* Sign out button */}
              <button
                onClick={logout}
                className="text-outline hover:text-primary transition-colors flex-shrink-0 touch-target flex items-center justify-center"
                title="Sign out"
                aria-label="Sign out"
              >
                <svg
                  className="w-4 h-4"
                  aria-hidden="true"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M17 16l4-4m0 0l-4-4m4 4H7m6 4v1a3 3 0 01-3 3H6a3 3 0 01-3-3V7a3 3 0 013-3h4a3 3 0 013 3v1"
                  />
                </svg>
              </button>
            </div>
          </div>

          {/* Drag handle: a thin invisible strip on the right edge that
            users grab to resize the panel. Only active when expanded;
            the collapse toggle still owns the 72↔width transition. */}
          {!sidebarCollapsed && (
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize sidebar"
              onPointerDown={onSidebarResizeStart}
              className={clsx(
                "absolute top-0 right-0 h-full w-1.5 cursor-col-resize z-50 hover:bg-primary/40 transition-colors",
                isResizingSidebar && "bg-primary/60",
              )}
            />
          )}
        </aside>
      )}

      {/* Main Content Area — margin tracks the sidebar's live width on
          desktop; on mobile the sidebar is hidden so we collapse the gutter
          and let the bottom tab bar own the chrome. */}
      <main
        className={clsx(
          // `min-w-0` is load-bearing: without it, any descendant with an
          // intrinsic content width (long admin tables, wide settings
          // forms) lets <main> blow past the viewport on mobile.
          "flex-1 min-w-0 h-dvh flex flex-col",
          isResizingSidebar ? "" : "transition-all duration-300 ease-in-out",
        )}
        style={{ marginLeft: isMobile ? 0 : asideWidth }}
      >
        {/* Top Header Bar - only for admin tabs; user tabs have their own TabHeader */}
        {isAdminUser && (
          <header className="bg-surface border-b ghost-border sticky top-0 z-30 flex-shrink-0 pad-safe-top">
            <div className="flex h-[52px] items-center justify-between px-4 md:px-6">
              <div className="min-w-0">
                <h1 className="font-display text-xl font-semibold text-on-surface truncate">
                  {tabs.find((t) => t.id === activeTab)?.name ||
                    (activeTab === "settings"
                      ? t("shell.navSettings")
                      : activeTab === "notifications"
                        ? t("shell.navNotifications")
                        : "")}
                </h1>
              </div>
            </div>
          </header>
        )}

        {/* A connection that needs reconnecting syncs nothing, so it is named
            above every tab rather than inside one card the athlete may never
            open. It sits outside the scrolling content so it never scrolls
            away. At the top of <main> it takes the notch's safe-area inset;
            under an App-level strip it gives it up (`pad-safe-top`,
            index.css). The console is not where an admin trains: their own
            connections are the athlete app's concern, so the strip is
            mounted only there. */}
        {!isAdminUser && <ConnectProviderBanner kind="reconnect" onNavigate={applyRoute} />}

        {/* The notch's safe-area inset for the page itself. Every tab — Home,
            Chat, Discover, Notifications, Settings and each admin pane —
            renders inside the one content area below, each opening with a
            header of its own shape, so the inset is taken here, once, rather
            than by every header. It sits outside the scrolling content, so a
            page never scrolls up under the status bar's reserved band. When
            the admin header, the reconnect strip or an App-level strip is
            already above it, that strip is topmost and this band collapses
            to nothing (`pad-safe-top`, index.css); in a browser tab the inset
            is 0 and so is its height. */}
        <div
          aria-hidden="true"
          data-testid="shell-safe-top"
          className="pad-safe-top flex-shrink-0"
        />

        {/* Content Area. The gutter is a property of the surface, declared in
            constants/surfaceLayout.ts — never of the viewer's role. It used to
            read `isAdminUser && activeTab !== 'chat'`, which padded every page
            for an admin and left Settings and Data Providers flush
            against the viewport for every regular user.
            `data-page-shell` / `data-page-layout` are what the layout gate in
            e2e/design-sweep.visual.spec.ts measures against. */}
        <div
          data-page-shell=""
          data-page-layout={pageLayout}
          className={clsx(
            "flex-1 overflow-auto",
            pageLayout === "padded" && PAGE_GUTTER_CLASS,
          )}
          style={{
            // Reserve space for the mobile bottom tab bar (56px buttons plus
            // its 1px top border) and the iOS safe-area home indicator.
            // No-op on >=md where the bar is hidden.
            paddingBottom:
              isMobile && !composing
                ? "calc(57px + env(safe-area-inset-bottom, 0px))"
                : undefined,
          }}
        >
          {/* Content */}
          {/* Overview tab removed — admin lands directly on Users */}

          {/* Each admin screen opens with its theory: the question it answers,
            how its numbers are computed, since when, and its commits
            (carnet#1441). Admins only; a tab with no entry draws nothing.
            Settings is a bleed route, so its panel sits inside its gutter. */}
          {isAdminUser && activeTab !== "settings" && (
            <Suspense fallback={null}>
              <ScreenTheoryPanel key={activeTab} tab={activeTab} />
            </Suspense>
          )}

          {activeTab === "connections" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <UnifiedConnections />
            </Suspense>
          )}
          {activeTab === "analytics" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <AnalyticsTab />
            </Suspense>
          )}
          {activeTab === "billing" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <BillingTab />
            </Suspense>
          )}
          {activeTab === "usage" && !billingSurface.settled && (
            <div className="flex justify-center py-8">
              <div className="pierre-spinner"></div>
            </div>
          )}
          {activeTab === "usage" && billingSurface.shown && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <BillingPage />
            </Suspense>
          )}
          {activeTab === "activity" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <ActivityTab />
            </Suspense>
          )}
          {activeTab === "engagement" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <EngagementTab onNavigate={setActiveTab} />
            </Suspense>
          )}
          {activeTab === "users" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <UserManagement />
            </Suspense>
          )}
          {activeTab === "configuration" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <AdminConfiguration />
            </Suspense>
          )}
          {activeTab === "user-tools" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <UserToolOverrides />
            </Suspense>
          )}
          {activeTab === "platform-settings" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <AdminSettings />
            </Suspense>
          )}
          {activeTab === "claim-verdicts" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <ClaimVerdictsTab />
            </Suspense>
          )}
          {activeTab === "harness-config" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <HarnessConfigTab />
            </Suspense>
          )}
          {activeTab === "memory-worker" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <MemoryExtractionMonitorTab />
            </Suspense>
          )}
          {activeTab === ADMIN_FEEDBACK_TAB && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <AdminFeedback
                open={adminFeedback}
                onClose={() => setAdminFeedback(null)}
              />
            </Suspense>
          )}
          {activeTab === "audit" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <AuditTrail />
            </Suspense>
          )}
          {activeTab === "impersonation-log" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <ImpersonationLogTab />
            </Suspense>
          )}
          {activeTab === "prompts" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <SystemPromptsTab />
            </Suspense>
          )}
          {activeTab === "agents" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <SystemCoachesTab />
            </Suspense>
          )}
          {activeTab === "agent-store" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <CoachStoreManagement />
            </Suspense>
          )}
          {activeTab === "home" &&
            showsCoachHome &&
            coachHomeView !== null && (
              <Suspense
                fallback={
                  <div className="flex justify-center py-8">
                    <div className="pierre-spinner"></div>
                  </div>
                }
              >
                {managesRoster ? (
                  <CoachHome
                    // `#home/me` reaches here only for a coach with no
                    // "Mon entraînement": it is their À traiter.
                    route={
                      coachHomeView.view === "me"
                        ? { view: "queue", athleteId: null }
                        : coachHomeView
                    }
                    onNavigate={applyRoute}
                    trains={coachSwitch}
                  />
                ) : (
                  // Coach access is pending: « Préparer ton coaching »
                  // (carnet#1529). The grant refresh turns this into the
                  // coach Home above, with no reload.
                  <PendingCoachHome
                    onNavigate={applyRoute}
                    trains={coachSwitch}
                  />
                )}
              </Suspense>
            )}
          {activeTab === "home" && !showsCoachHome && (
              <Suspense
                fallback={
                  <div className="flex justify-center py-8">
                    <div className="pierre-spinner"></div>
                  </div>
                }
              >
                {openActivity ? (
                  <ActivityView
                    activity={openActivity}
                    onBack={() =>
                      applyRoute(coachSwitch ? "home/me" : "home")
                    }
                    onNavigate={applyRoute}
                  />
                ) : coachSwitch ? (
                  // A coach who also trains: the same Home an athlete has, under
                  // the switch that returns to their athletes (carnet#1253, D2)
                  // — with coach access, or still waiting for it (carnet#1529).
                  <div
                    className="flex h-full min-h-0 flex-col"
                    data-testid="coach-home-personal"
                  >
                    <div className="flex min-h-[52px] shrink-0 items-center border-b ghost-border px-4 py-2">
                      <CoachHomeSwitch
                        scope="me"
                        onChange={() => applyRoute("home")}
                        stretch={isMobile}
                        unread={coachUnread}
                      />
                    </div>
                    <div className="min-h-0 flex-1">{personalHome}</div>
                  </div>
                ) : (
                  personalHome
                )}
              </Suspense>
            )}
          {activeTab === "plan" && servesPlan && (
            // The page and its strings come as one chunk; what shows while it
            // loads or after it failed names only keys the entry carries.
            <ErrorBoundary
              showHomeButton={false}
              fallback={
                <p
                  className="px-4 py-6 text-sm text-on-surface"
                  data-testid="plan-page-failed"
                >
                  {t("shell.errorTitle")}{" "}
                  <button
                    type="button"
                    onClick={() => window.location.reload()}
                    className="rounded font-medium text-primary underline-offset-2 hover:underline focus-ring-visible touch-target"
                  >
                    {t("common.retry")}
                  </button>
                </p>
              }
            >
              <Suspense
                fallback={
                  <div
                    className="flex justify-center py-8"
                    role="status"
                    aria-label={t("common.loading")}
                  >
                    <div className="pierre-spinner"></div>
                  </div>
                }
              >
                <PlanPage onNavigate={applyRoute} />
              </Suspense>
            </ErrorBoundary>
          )}
          {activeTab === "chat" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <ChatTab
                selectedConversation={selectedConversation}
                onSelectConversation={setSelectedConversation}
                onNavigate={applyRoute}
                openInfoFor={chatInfoRequest}
                onOpenInfoConsumed={() => setChatInfoRequest(null)}
              />
            </Suspense>
          )}
          {activeTab === "discover" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <StoreScreen
                onNavigate={applyRoute}
                ownCoachId={editingCoachId}
              />
            </Suspense>
          )}
          {activeTab === "settings" && isAdminUser && (
            <div className={PAGE_GUTTER_CLASS}>
              <Suspense fallback={null}>
                <ScreenTheoryPanel tab="settings" />
              </Suspense>
              <Suspense
                fallback={
                  <div className="flex justify-center py-8">
                    <div className="pierre-spinner"></div>
                  </div>
                }
              >
                <UserSettings
                  key={settingsTab ?? "profile"}
                  initialTab={settingsTab ?? undefined}
                />
              </Suspense>
            </div>
          )}
          {/* An athlete's settings are a menu beside the open section — the
            shape of every messenger's settings pane. A provider connection is
            one of those sections, reached at #settings/connections like any
            other. Admins run the platform and keep the strip without it. */}
          {activeTab === "settings" && !isAdminUser && (
            <SettingsShell
              tab={settingsTab}
              onSelect={setSettingsTab}
              onBack={() => setSettingsTab(null)}
              dataAccessRequest={dataAccessRequest}
              onDataAccessRequestOpened={() => setDataAccessRequest(null)}
            />
          )}
          {activeTab === FEEDBACK_TAB && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <FeedbackThread
                about={feedbackAbout}
                openedFrom={() => feedbackScreen.current}
                onClearAbout={() => setFeedbackAbout(null)}
              />
            </Suspense>
          )}
          {activeTab === "notifications" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <NotificationsPanel onNavigate={applyRoute} />
            </Suspense>
          )}
          {activeTab === "whats-new" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <WhatsNewPage
                onBack={() => applyRoute("home")}
                onNavigate={applyRoute}
                onUnavailable={leaveWhatsNew}
              />
            </Suspense>
          )}
          {teamPickerOpen && (
            <Suspense fallback={null}>
              <PickTeamSheet
                side={isMobile ? "bottom" : "right"}
                onClose={() => setTeamPickerOpen(false)}
              />
            </Suspense>
          )}
          {chatAppOpen && (
            <Suspense fallback={null}>
              <ChatAppSheet
                side={isMobile ? "bottom" : "right"}
                onClose={() => setChatAppOpen(false)}
              />
            </Suspense>
          )}
          {firstStep && (
            <Suspense fallback={null}>
              <FirstStepSheet
                request={firstStep}
                side={isMobile ? "bottom" : "right"}
                onClose={() => setFirstStep(null)}
              />
            </Suspense>
          )}
          {activeTab === "coach-replies" && (
            <Suspense
              fallback={
                <div className="flex justify-center py-8">
                  <div className="pierre-spinner"></div>
                </div>
              }
            >
              <CoachReplies
                key={coachRepliesAthlete ?? "all"}
                initialAthleteId={coachRepliesAthlete}
              />
            </Suspense>
          )}
        </div>
      </main>

      {/* Mobile chrome: bottom tab bar + off-canvas drawer. Gated at the
          React level on `isMobile` so the desktop DOM stays unchanged and
          doesn't ship the drawer's slide-in slab as hidden offscreen
          markup. */}
      {isMobile && (
        <>
          <MobileDrawer
            open={drawerOpen}
            onClose={() => setDrawerOpen(false)}
            secondary={secondaryMobileTabs}
            activeTab={activeTab}
            onSelect={(id) => {
              setActiveTab(id);
              if (id === "chat") setSelectedConversation(null);
            }}
            userLabel={user?.display_name || user?.email || ""}
            userInitial={
              (user?.display_name || user?.email)?.charAt(0).toUpperCase() ??
              "?"
            }
            userRole={adminRoleBadge ?? undefined}
            onOpenSettings={() => setActiveTab("settings")}
            onSendFeedback={() => applyRoute(FEEDBACK_TAB)}
            onSignOut={logout}
            feedbackUnread={feedbackUnread}
            modeSwitch={modeSwitch}
          />
          {!composing && (
            <BottomTabBar
              primary={primaryMobileTabs}
              activeTab={activeTab}
              onSelect={(id) => {
                setActiveTab(id);
                if (id === "chat") setSelectedConversation(null);
              }}
              onOpenDrawer={() => setDrawerOpen(true)}
              drawerHasBadge={drawerHasBadge}
            />
          )}
        </>
      )}
    </div>
  );
}
