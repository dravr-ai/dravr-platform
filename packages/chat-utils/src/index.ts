// ABOUTME: Main entry point for @pierre/chat-utils package
// ABOUTME: Re-exports all chat utility functions for convenient importing

// The trusted-domain gate a `url` reply action passes before a client opens it
export { trustedActionUrl } from './action-url';

// The usage banner both clients show, decided from the status counters or a
// turn's `notice` block, and the reset instant and compacted counter every
// usage surface prints
export { computeWarningState, formatCompactNumber, formatResetTime, warningStateFromNotice } from './quota';
export type { UsageWarningState, WarningLevel } from './quota';

// Persisted transcript row -> the ReplyBlock list a live turn arrives in.
// The command-reply normaliser is private to that decoder: the live turn path
// never called it, and an export nobody reads is a promise nobody keeps.
// A live turn's streamed blocks take the same verdicts block once its rows are read.
// A command's answer, an agent's welcome and a failed turn's notice are the platform's rows, not a model's.
export {
  AGENT_WELCOME_FINISH_REASON,
  COMMAND_FINISH_REASON,
  DIVIDER_FINISH_REASON,
  isDivider,
  isModelReply,
  planCardDraft,
  threadCarriesDraft,
  transcriptBlocks,
  withVerdictRows,
} from './blocks';

// Activity list parsing (backward compat for old messages with baked-in content)
export { splitActivityContent, countActivities } from './activity';

// Cross-surface conversation rendering helpers (web + mobile parity):
// hide tool-plumbing rows, strip residual tool XML, label the channel.
export {
  isToolPlumbingMessage,
  filterDisplayMessages,
  stripToolScaffolding,
  resolveChannelOrigin,
  isOutsideAppThread,
} from './conversation';
export type { MessageChannelOrigin } from './conversation';

// A thread read in windows (carnet#840): the windows read back joined to the
// newest one, and the tag an athlete's messaging-app row carries in the
// personal thread the app and their DM share.
export {
  hasEarlierMessages,
  joinMessageWindows,
  messageChannelOrigin,
  prependWindow,
} from './message-window';
export type { EarlierWindows } from './message-window';

// A turn lost while the athlete was away: when both clients keep its note,
// and when a re-read of the thread has answered it.
export { readLostTurn, reduceLostTurn } from './lost-turn';
export type { LostTurn } from './lost-turn';

// The unified conversation-list row: one model, one preview rule, one
// timestamp rule, one avatar colour — derived identically on web and mobile.
// The words it cannot spell itself arrive as labels each client resolves
// from CONVERSATION_ROW_LABEL_KEYS with its own t().
export {
  AVATAR_SLOT_HUES,
  AVATAR_SLOTS,
  CONVERSATION_ROW_LABEL_KEYS,
  conversationRowLabels,
  deriveKind,
  scopeOfKind,
  listsConversation,
  initialsFor,
  avatarSlot,
  previewFor,
  formatListTimestamp,
  buildConversationRow,
  sortRowsByActivity,
  filterRows,
} from './conversation-row';
export type {
  AvatarSlotHue,
  ConversationKind,
  ConversationScope,
  ConversationRowLabels,
  ConversationRowModel,
} from './conversation-row';

// A running turn as a trail of steps: the reducer both clients feed progress
// frames into, the thread-level state machine both clients' hooks hold, the
// words of the step key each tool frame carries, the timer and the
// safe-to-leave note's thresholds, the line a finished turn folds into, and
// when a thread the server says is still being answered has its reply.
export {
  AWAITING_REPLY_POLL_MS,
  EMPTY_TURN_TRAILS,
  TURN_ELAPSED_AFTER_MS,
  TURN_SAFE_TO_LEAVE_AFTER_MS,
  TURN_STEP_KEYS,
  TURN_FOLDED_KEYS,
  TURN_TRAIL_KEYS,
  awaitedSince,
  doneSteps,
  foldTurnTrail,
  formatTurnDuration,
  reduceTurnTrail,
  reduceTurnTrails,
  runningStep,
  startTurnTrail,
  turnCurrentLine,
  turnElapsedMs,
  turnIndicator,
} from './turn-trail';
export type {
  FoldedTrail,
  TurnIndicator,
  TurnPhase,
  TurnStep,
  TurnTrail,
  TurnTrailEvent,
  TurnTrails,
  TurnTrailsAction,
} from './turn-trail';
export type { TranslatableText, Translate } from './text';

// Inline visual blocks: split a reply on its positional markers, parse the
// resolved scenes. Shared so web and mobile interleave prose and charts the
// same way.
export { splitVizMarkers, parseSceneBlocks, blockAt } from './viz';
export type { VizSegment } from './viz';

// What a reply becomes on the clipboard or in a share sheet: the same prose,
// with every marker replaced by a line naming the chart that stood there.
export { copyableText } from './copy-text';

// The passage of a reply a verdict's claim sits in, as plain prose, for the
// preview the verdict drawer shows on its source pill.
export { claimInContext } from './claim-context';
export type { ClaimContext } from './claim-context';

// A verdict's evidence references, each with the doi.org or PubMed page it
// opens — built from the id, never from a stored address.
export { parseEvidenceRefs } from './evidence-refs';
export type { EvidenceRef } from './evidence-refs';

// Whether a stored reply may be re-run: one rule for both clients.
export { canRegenerateReply } from './regenerate';

// The ids support needs to find a verdict, as both clients copy them.
export { verdictSupportReference } from './verdict-support';

// The route card's frame, geometry and captions, and the plan card's figures:
// the pure halves of two blocks both clients draw, so the box a map opens on,
// the words under it and the durations on a plan read the same on web and on
// the phone.
export {
  alignedSeries,
  climbGeometry,
  climbGradient,
  climbGrade,
  climbRange,
  kilometres,
  metresAt,
  routeFrame,
  routeLabel,
  routeMarkers,
  routeMissingText,
  trackGeometry,
  DENSE_MARKER_LIMIT,
  LONG_ROUTE_STEP,
} from './route';
export type { RouteMarker } from './route';

// Distances, elevation, pace and speed in the athlete's unit system (carnet#835)
export {
  METRES_PER_FOOT,
  METRES_PER_KILOMETRE,
  METRES_PER_MILE,
  distanceInUnit,
  distanceSymbol,
  formatDistance,
  formatElevation,
  formatSignedElevation,
  formatSpeedIn,
  formatSpokenDistance,
  metresPerDistanceUnit,
  paceSymbol,
  secondsPerDistanceUnit,
} from './units';
export type { DistanceUnit } from './units';
export {
  clockDuration,
  countsAsLine,
  evidenceChipDetail,
  evidenceChipLabel,
  fuelParts,
  outsideEvidenceLabel,
  stepDuration,
} from './workout-plan';

// A figure in the athlete's own decimal notation, for every figure both clients print
export { formatCount, formatDecimal, formatMajorCurrency, formatMinorCurrency } from './number-format';

// The bubble clock, the day pill and the grouping window of the messenger thread
export {
  MESSAGE_GROUP_WINDOW_MS,
  dayLabelFor,
  formatMessageTime,
  isSameMessageGroup,
  localDayKey,
} from './message-time';
export type { DayLabel } from './message-time';

// A group thread: the room's entries woven through the caller's own
// conversation, with a placeholder where the author's consent withholds one.
export { composeRoomThread, correctionAuthorLabel, readMarkerRowId } from './room-thread';
export type { RoomMessage } from './room-thread';

// A coach's private lane in a one-athlete room (carnet#1249): its words, which
// rows are private, where the divider goes and what "Adjust plan from this" quotes.
export {
  PRIVATE_LANE_KEYS,
  audienceOf,
  opensPrivateStretch,
  privateLaneComposerText,
  roomQuoteOf,
} from './private-lane';
export type { PrivateLaneComposerText, QuotableRow } from './private-lane';

// One localized date-and-time stamp, and its date-only sibling, for everything
// a surface saved earlier — memory facts, verdicts, invites, admin tables.
export { formatDate, formatDateTime } from './date-format';

// What a chat header says under the title, with one precedence for both clients
export { threadSubtitle } from './thread-subtitle';
export type { ThreadSubtitle } from './thread-subtitle';

// Several items as one phrase in the reader's language, on every runtime
export { formatList } from './list-format';

// A coach's plan thread for one athlete and the draft card in it: the
// catalogue keys, and how a refused publish names what it collided with
export {
  COACH_CALL_KEYS,
  coachRoomName,
  GROUP_ROOM_KEYS,
  PLAN_DRAFT_KEYS,
  PLAN_THREAD_KEYS,
  PLAN_VIEW_KEYS,
  planConflictText,
  planPushComplete,
  planPushText,
} from './plan-draft';
export type { PlanConflictText, PlanDraftConflict } from './plan-draft';

// A coach's athlete workspace (carnet#1816): a week by date, why a session is
// the coach's call to make, and the sessions asked about before publish
export { entriesByDate, evidenceCallReason, prePublishChecks } from './plan-proposals';
export type { EvidenceCallReason, PrePublishItem } from './plan-proposals';

// Whose composer it is, and when that is not yet known.
export { coachComposerPlaceholder, composerVoicePending } from './composer-voice';
export type { ComposerVoice, ComposerVoiceInputs } from './composer-voice';

// Singular or plural catalogue key for a count, per locale (no Intl.PluralRules).
// It lives here, below shared-constants (which depends on this package and
// re-exports it), so this package's own counts pick their form the same way.
export { countKey, ordinalCategory, ordinalKey } from './plural';
export type { CountKeys, OrdinalCategory } from './plural';
