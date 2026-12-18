// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One conversation's transcript and composer — the part of a thread every chat surface on the web shares
// ABOUTME: The Groups tab, Home and an activity's view each own the thread's state (useChatThread) and draw it here

import { useCallback, useMemo, useState, type ReactNode, type UIEvent } from 'react';
import {
  coachComposerPlaceholder,
  GROUP_ROOM_KEYS,
  isOutsideAppThread,
  PLAN_THREAD_KEYS,
  threadCarriesDraft,
  transcriptBlocks,
  trustedActionUrl,
  verdictSupportReference,
} from '@pierre/chat-utils';
import type { ChatMessageAction, ClaimVerdict } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import { useInfoToast, useSuccessToast, useErrorToast } from '../ui';
import MessageList, { type TranscriptPrivateLane } from './MessageList';
import MessageInput, { type ComposerPrivateLane } from './MessageInput';
import UsageWarningBanner from './UsageWarningBanner';
import ReplyLimitCard from './ReplyLimitCard';
import VerdictDrawer, { type VerdictSource } from './VerdictDrawer';
import PlanThreadOpenDraft from './PlanThreadOpenDraft';
import { usePlanThreadDraft } from '../../hooks/useCoachPlan';
import type { ChatThreadState } from './useChatThread';
import type { WorkspacePlanSurface } from './types';

export interface ChatThreadProps {
  /** The thread's state, owned by the host so its own chrome reads and drives the same thread. */
  thread: ChatThreadState;
  /**
   * What the conversation is called, as the host's header names it. The
   * verdict drawer names the thread a claim came from by it.
   */
  conversationTitle: string;
  /** Drawn under the usage banner, above the transcript — the host's connect nudge. */
  banner?: ReactNode;
  /**
   * Drawn at the end of the transcript, in the agent's voice — the host's
   * one-time offer, such as a coach's chat-app card in their group.
   */
  offer?: ReactNode;
  /**
   * Drawn between the transcript and the composer, in the composer's column —
   * Home's one quiet question, such as What's new by email.
   */
  aboveComposer?: ReactNode;
  /**
   * Whether the transcript scrolls to its latest message when a thread
   * opens. An embedded thread leaves the page where the athlete put it.
   */
  followOnOpen: boolean;
  /**
   * Whether the composer takes focus on its own. Only on a wide screen: on a
   * phone a focus without a tap opens no keyboard, yet it would fold the tab
   * bar and Home's Today line away as if the athlete were typing.
   */
  focusComposerOnOpen: boolean;
  /** Every scroll of the transcript, for a host that follows the athlete's reading. */
  onTranscriptScroll?: (event: UIEvent<HTMLDivElement>) => void;
  /**
   * The thread is drawn beside the athlete workspace's calendar: plan cards
   * are one line each and the open draft is not drawn at its end, since the
   * calendar is that draft. Absent everywhere else.
   */
  planSurface?: WorkspacePlanSurface | null;
}

/**
 * Open a reply's link — but only after {@link trustedActionUrl} vouches for
 * the host: the value reaches the client inside a model-adjacent reply, so an
 * unvouched address is an open redirect wearing a button. A refused URL opens
 * nothing.
 */
function openTrustedUrl(value: string): void {
  const target = trustedActionUrl(value, [window.location.origin]);
  if (target) window.open(target, '_blank', 'noopener,noreferrer');
}

/**
 * A thread: the usage banner, the transcript, the composer and the verdict
 * drawer, with every handler a reply's controls need.
 *
 * A reply can carry links, postback buttons and claim verdicts; each is
 * handled here once, so a thread opened from an activity's view behaves
 * exactly as one opened from Home or the Groups tab.
 */
export default function ChatThread({
  thread,
  conversationTitle,
  banner,
  offer,
  aboveComposer,
  followOnOpen,
  focusComposerOnOpen,
  onTranscriptScroll,
  planSurface = null,
}: ChatThreadProps) {
  const { t } = useTranslation();
  const showSuccessToast = useSuccessToast();
  const showInfoToast = useInfoToast();
  const showErrorToast = useErrorToast();
  const { verdicts, refetchVerdicts, seedDraft, sendTurn, sendPrivateTurn, threadMessages, privateLane: lane } = thread;
  // The agent the room's replies are signed with — and the one a coach's
  // private lane speaks to.
  const agentName = thread.activeCoachTitle ?? t('shell.brandName');

  // The message whose verdicts the drawer shows. The rows are written right
  // after the reply row, so a chip that landed before the read did opens the
  // drawer on a refetch rather than on nothing — joining the read a completed
  // turn already started instead of cancelling it.
  const [verdictMessageId, setVerdictMessageId] = useState<string | null>(null);
  const drawerVerdicts = useMemo(
    () => (verdictMessageId ? verdicts.filter((v) => v.message_id === verdictMessageId) : []),
    [verdicts, verdictMessageId],
  );
  const handleShowVerdict = useCallback(
    (messageVerdicts: ClaimVerdict[], messageId: string) => {
      setVerdictMessageId(messageId);
      if (messageVerdicts.length === 0) refetchVerdicts();
    },
    [refetchVerdicts],
  );

  const handleAskAboutClaim = useCallback((verdict: ClaimVerdict) => {
    seedDraft(t('app.backUpClaim', { claim: verdict.claim_text }));
  }, [seedDraft, t]);

  // The reply the drawer's verdicts were drawn from, for the pill that names
  // its conversation. The drawer opens from a chip under that reply, so the
  // reply is in the thread on screen.
  const verdictSource = useMemo<VerdictSource | undefined>(() => {
    const reply = verdictMessageId ? threadMessages.find((m) => m.id === verdictMessageId) : undefined;
    return reply ? { title: conversationTitle, content: reply.content, createdAt: reply.created_at } : undefined;
  }, [verdictMessageId, threadMessages, conversationTitle]);

  // What support needs to find a verdict. The athlete's card does not print
  // these ids; it hands them over from its actions menu.
  const handleCopyVerdictReference = useCallback((verdict: ClaimVerdict) => {
    navigator.clipboard.writeText(verdictSupportReference(verdict)).then(
      () => showSuccessToast(t('app.copiedTitle'), undefined, 2000),
      () => showErrorToast(t('app.copyFailed')),
    );
  }, [showSuccessToast, showErrorToast, t]);

  const handleCopyMessage = useCallback((content: string) => {
    navigator.clipboard.writeText(content);
    showSuccessToast(t('app.copiedTitle'), t('app.copiedBody'), 2000);
  }, [showSuccessToast, t]);

  /**
   * Press handler for a control the reply's `actions` block carried.
   *
   * A `postback` sends its `value` as the next turn, so the press flows
   * through the exact same pipeline a typed command would. A command's value
   * is the line the athlete would type, so it is what their bubble shows; any
   * other value is a suggestion's postback, which the server resolves into
   * its words, so the bubble shows the label until the turn echoes them
   * (carnet#828). A `url` opens its
   * `value` — but only after {@link trustedActionUrl} vouches for the host:
   * the value reaches the client inside a model-adjacent reply, so an
   * unvouched address is an open redirect wearing a button. A refused URL
   * opens nothing.
   */
  const handleActionClick = useCallback((action: ChatMessageAction) => {
    if (action.action_type === 'url') {
      openTrustedUrl(action.value);
      return;
    }
    void sendTurn(action.value, action.value.startsWith('/') ? {} : { display: action.label });
  }, [sendTurn]);

  // A control on a coach's private reply answers in the private lane: a
  // suggestion from what only the coach and the agent read never lands in
  // the room (carnet#1249).
  const handlePrivateActionClick = useCallback((action: ChatMessageAction) => {
    if (action.action_type === 'url') {
      openTrustedUrl(action.value);
      return;
    }
    void sendPrivateTurn(action.value, action.value.startsWith('/') ? {} : { display: action.label });
  }, [sendPrivateTurn]);

  // A follow-up on a private reply's claim is drafted for the private lane.
  const { setAudience } = lane;
  const handlePrivateAskAboutClaim = useCallback((verdict: ClaimVerdict) => {
    setAudience('private');
    seedDraft(t('app.backUpClaim', { claim: verdict.claim_text }));
  }, [setAudience, seedDraft, t]);

  // What the transcript and the composer need of the coach's private lane,
  // when this room has one; nothing in every other thread.
  const transcriptLane = useMemo<TranscriptPrivateLane | null>(
    () =>
      lane.available
        ? {
            conversationId: lane.conversationId,
            canAdjustFrom: lane.canAdjustFrom,
            onAdjustFrom: lane.adjustFrom,
            onActionClick: handlePrivateActionClick,
            onAskAboutClaim: handlePrivateAskAboutClaim,
          }
        : null,
    [
      lane.available,
      lane.conversationId,
      lane.canAdjustFrom,
      lane.adjustFrom,
      handlePrivateActionClick,
      handlePrivateAskAboutClaim,
    ],
  );
  const composerLane: ComposerPrivateLane | null =
    lane.available && lane.athlete
      ? {
          audience: lane.audience,
          agentName,
          athleteName: lane.athlete.display_name.trim() || t('app.unknownMember'),
          onToggle: lane.toggleAudience,
          quote: lane.quote,
          onRemoveQuote: lane.removeQuote,
        }
      : null;

  // A coach's own threads — the plan thread on an athlete, the group's room —
  // say whom the line goes to; an athlete's keep the app's own words; one not
  // yet known says nothing.
  const { planSubjectName, coachRoomName, roomName, composerPending } = thread;
  // A thread an outside app owns (an API key's, an A2A agent's) is read-only
  // here: a turn the app ran there would carry the agent's memory to that app,
  // and the server refuses the post (carnet#1966). The composer is disabled
  // there, and says where to reply instead; the transcript stays readable.
  const outsideAppThread = isOutsideAppThread(thread.activeConversation);
  const coachPlaceholder = coachComposerPlaceholder(t, {
    planSubjectName,
    coachRoomName,
    roomName,
    pending: composerPending,
    outsideApp: outsideAppThread,
  });

  // The coach's open draft on the plan thread's athlete, drawn whenever no
  // card in the thread shows it: "Review the draft" lands on a thread whose
  // saving reply may be elsewhere, or not there at all.
  // A row read back carries no block list on the wire: its blocks are decoded
  // from the row, as its bubble decodes them.
  const planDraft = usePlanThreadDraft(thread.conversationId, planSubjectName !== null);
  const openDraftState = planDraft.open?.draft ?? null;
  const { messageBlocks } = thread;
  const draftCarried = useMemo(
    () =>
      openDraftState !== null &&
      threadCarriesDraft(
        threadMessages.map((message) => messageBlocks.get(message.id) ?? transcriptBlocks(message)),
        openDraftState,
      ),
    [openDraftState, threadMessages, messageBlocks],
  );
  const openDraft = draftCarried ? null : planDraft.open;
  // Beside the workspace's calendar the draft is the calendar itself.
  const draftCard =
    planSurface === null && openDraft !== null && thread.conversationId !== null ? (
      <PlanThreadOpenDraft conversationId={thread.conversationId} open={openDraft} />
    ) : null;

  // What an opened thread with nothing in it says, in the coach's voice: the
  // plan thread with its one-tap start while no draft is open, or the room.
  const opening =
    planSubjectName !== null ? (
      <div className="flex flex-col items-center gap-3 text-center">
        <p className="max-w-[520px] text-sm text-on-surface-variant" data-testid="chat-plan-thread-empty">
          {t(PLAN_THREAD_KEYS.empty, { name: planSubjectName })}
        </p>
        {planDraft.noDraft ? (
          <button
            type="button"
            onClick={() => void sendTurn(t(PLAN_THREAD_KEYS.starterMessage, { name: planSubjectName }))}
            disabled={thread.turnInFlight || thread.usageStatus.sendDisabled}
            data-testid="chat-plan-thread-starter"
            className="inline-flex items-center rounded text-sm font-medium text-primary transition-colors hover:text-primary-hover disabled:cursor-not-allowed disabled:opacity-50 focus-ring touch-target"
          >
            {t(PLAN_THREAD_KEYS.starterLabel, { name: planSubjectName })}
          </button>
        ) : null}
      </div>
    ) : coachRoomName !== null ? (
      <p className="text-center text-sm text-on-surface-variant" data-testid="chat-coach-room-empty">
        {t(GROUP_ROOM_KEYS.empty, { group: coachRoomName })}
      </p>
    ) : null;

  const handleShareMessage = useCallback((content: string) => {
    // Use native Web Share API if available, otherwise copy to clipboard
    if (navigator.share) {
      navigator.share({
        title: t('chat.aiInsightLabel'),
        text: content,
      }).catch(() => {
        // User cancelled share, ignore
      });
    } else {
      navigator.clipboard.writeText(content);
      showInfoToast(t('app.copiedTitle'), t('app.messageCopiedForSharing'), 2000);
    }
  }, [showInfoToast, t]);

  return (
    <>
      <UsageWarningBanner level={thread.usageStatus.level} text={thread.usageStatus.text} />
      {banner}
      {/* The scroller is the containing block for everything positioned inside
          the transcript — a screen-reader-only label is `position: absolute`,
          and without `relative` here it resolves against the tab root, where
          twenty of them stretch the outer pane to the transcript's full height
          and the first focus scrolls the header and the list off screen. */}
      <div className="relative min-h-0 flex-1 overflow-y-auto" onScroll={onTranscriptScroll}>
        <div className="px-4 py-4 md:px-6">
          {thread.roomFailed ? (
            <p className="mx-auto mb-2 max-w-[720px] text-center text-sm text-outline" data-testid="room-load-failed">
              {t('groups.roomLoadFailed')}
            </p>
          ) : null}
          <MessageList
            conversationId={thread.conversationId}
            editsPlanDays={planSubjectName !== null && (planDraft.open !== null || planDraft.noDraft)}
            planSurface={planSurface}
            messages={threadMessages}
            messageMetadata={thread.messageMetadata}
            messageFeedback={thread.messageFeedback}
            messageFeedbackComment={thread.messageFeedbackComment}
            messageBlocks={thread.messageBlocks}
            verdicts={verdicts}
            assistantLabel={thread.activeCoachTitle ?? undefined}
            isLoading={thread.messagesLoading}
            isStreaming={thread.isStreaming}
            streamingContent={thread.streamingContent}
            liveTrail={thread.liveTrail}
            awaitingSince={thread.awaitingSince}
            turnTrails={thread.turnTrails}
            errorMessage={thread.shownError}
            errorCard={
              thread.replyLimitCard ? (
                <ReplyLimitCard card={thread.replyLimitCard} onDismiss={thread.dismissError} />
              ) : null
            }
            oauthNotification={thread.oauthNotification}
            onDismissError={thread.dismissError}
            onRetryError={thread.retryFailedTurn}
            onDismissOAuthNotification={thread.dismissOAuthNotification}
            onCopyMessage={handleCopyMessage}
            onShareMessage={handleShareMessage}
            onThumbsUp={thread.thumbsUp}
            onThumbsDown={thread.thumbsDown}
            onSubmitFeedbackReason={thread.submitFeedbackReason}
            onRetryMessage={thread.retryMessage}
            onShowVerdict={handleShowVerdict}
            onAskAboutClaim={handleAskAboutClaim}
            onActionClick={handleActionClick}
            followOnOpen={followOnOpen}
            hasEarlier={thread.history.hasEarlier}
            loadingEarlier={thread.history.earlierLoading}
            onReachStart={thread.reachStart}
            privateLane={transcriptLane}
            liveAudience={thread.liveAudience}
            opening={opening}
            tail={
              offer ? (
                <>
                  {draftCard}
                  {offer}
                </>
              ) : (
                draftCard
              )
            }
          />
        </div>
      </div>

      {aboveComposer}

      <MessageInput
        value={thread.composerText}
        onChange={thread.setComposerText}
        onSend={thread.sendComposer}
        isStreaming={thread.turnInFlight}
        onStop={() => void thread.stopTurn()}
        isStopping={thread.isStopping}
        disabled={thread.usageStatus.sendDisabled || outsideAppThread}
        conversationId={thread.conversationId}
        focusOnMount={focusComposerOnOpen}
        privateLane={composerLane}
        placeholder={coachPlaceholder}
      />

      {verdictMessageId ? (
        <VerdictDrawer
          verdicts={drawerVerdicts}
          loading={thread.verdictsFetching && drawerVerdicts.length === 0}
          onClose={() => setVerdictMessageId(null)}
          onAskAboutClaim={(verdict) => {
            handleAskAboutClaim(verdict);
            setVerdictMessageId(null);
          }}
          onCopyReference={handleCopyVerdictReference}
          source={verdictSource}
        />
      ) : null}
    </>
  );
}
