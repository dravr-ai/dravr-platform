// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One persisted message as a messenger bubble — one switch over the turn's reply blocks inside it
// ABOUTME: The server decided what this surface draws; nothing here re-derives it from the reply prose

import { lazy, memo, Suspense, useEffect, useMemo, useState, type ReactNode } from 'react';
import Markdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import {
  ArrowRight,
  ClipboardList,
  Copy,
  Share2,
  ThumbsUp,
  ThumbsDown,
  RefreshCw,
  Shield,
  ShieldAlert,
} from 'lucide-react';
import type { ChatMessageAction, ClaimVerdict, ReplyBlock } from '@pierre/shared-types';
import {
  parsePlanSubject,
  parseWorkoutPlan,
  summarizeVerdicts,
  verdictChipSeverity,
  verdictToneAlerts,
} from '@pierre/shared-types';
import type { Message, MessageMetadata, MessageFeedback, WorkspacePlanSurface } from './types';
import {
  AGENT_WELCOME_FINISH_REASON,
  audienceOf,
  copyableText,
  correctionAuthorLabel,
  countActivities,
  formatDecimal,
  isModelReply,
  parseSceneBlocks,
  planCardDraft,
  PRIVATE_LANE_KEYS,
  splitVizMarkers,
  transcriptBlocks,
  withVerdictRows,
} from '@pierre/chat-utils';
import {
  CLAIM_VERDICT_SUMMARY_KEYS,
  CLAIM_VERDICT_SUMMARY_STATUS_ONLY_KEYS,
  COMMAND_PREFIX,
  countKey,
  EVIDENCE_STRENGTH_LABEL_KEY,
  VERDICT_SPOKEN_SEPARATOR,
  VERDICT_STATUS_LABEL_KEY,
  verdictChipLabel,
} from '@pierre/shared-constants';
import { linkifyUrls } from './utils';
import { SceneView } from './SceneView';
import CoachAvatar from './CoachAvatar';
import WorkoutPlanCard from './WorkoutPlanCard';
import CoachPlanCard from './CoachPlanCard';
import PlanChangeEntry from './PlanChangeEntry';
import EnvelopeNotice from './EnvelopeNotice';
import AiConsentCard from './AiConsentCard';
import PlanDraftControls from './PlanDraftControls';
import { verdictBadgeTone } from './verdictBadgeTone';
import { BADGE_TONE } from '../ui';
import MessageBubble from './MessageBubble';
import { PrivateReplyTag } from './PrivateLane';
import { MARKDOWN_COMPONENTS } from './markdownComponents';
import { feedbackReplyRoute } from '../feedback/feedbackRoute';
import { useTranslation } from '@pierre/i18n';
import { startOAuthInNewTab } from '../../utils/oauthReturn';

// The own Plan tab's line loads with the tab: its strings are the tab's,
// which the entry does not carry.
const OwnPlanChangeEntry = lazy(() => import('./OwnPlanChangeEntry'));

interface MessageItemProps {
  /**
   * The thread the message is in. A plan card showing a coach's draft acts
   * on that thread's draft; without it the card shows the plan alone.
   */
  conversationId?: string | null;
  /**
   * The host is a coach's plan thread on one athlete: a plan card naming
   * that athlete offers "Edit day" on each day, to the thread's
   * owner. False everywhere else — the athlete's own threads, Home, a room
   * and the private rows drawn in it.
   */
  editsPlanDays?: boolean;
  /**
   * The thread is drawn beside the athlete workspace's calendar: a plan card
   * is one line leading to that calendar instead of the card. Absent
   * everywhere else.
   */
  planSurface?: WorkspacePlanSurface | null;
  message: Message;
  metadata?: MessageMetadata;
  feedback?: MessageFeedback;
  isError?: boolean;
  /**
   * What the server decided this surface draws for this turn, in its order.
   *
   * Present on the turn that just landed — the pipeline read the web surface's
   * render capabilities and produced this list. A history row has no block list
   * on the wire, so one is decoded from the persisted row instead; either way
   * the switch below walks exactly one list.
   */
  blocks?: ReplyBlock[];
  /** Claim verdicts attached to this message, if any. */
  verdicts?: ClaimVerdict[];
  /** Label shown above assistant turns — the active agent's name, or
   *  'Dravr' when the conversation has no agent attached. */
  assistantLabel?: string;
  /** The clock inside the bubble, already formatted for the reader. */
  timestamp?: string;
  /** First row of a run by the same author — gets the avatar and the author line. */
  groupStart?: boolean;
  /**
   * What sits above an agent reply's words inside its bubble — the line the
   * turn that wrote it folded into. Absent on every other row.
   */
  lead?: ReactNode;
  /**
   * Put this reply on the clipboard.
   *
   * Receives the reply as text a reader outside the app can use — its charts
   * named in a line each, rather than the ⟦viz:N⟧ markers this surface draws
   * them from.
   */
  onCopy?: (text: string) => void;
  /** Share this reply, as the same reader-facing text `onCopy` receives. */
  onShare?: (text: string) => void;
  onThumbsUp?: () => void;
  onThumbsDown?: () => void;
  /** Saved thumbs-down reason for this message, hydrated on reload. */
  feedbackComment?: string;
  /** Persist an optional "what went wrong?" reason for a thumbs-down. */
  onSubmitReason?: (comment: string) => void;
  onRetry?: () => void;
  /**
   * Open the verdict drawer for this message. Receives the rows the surface
   * has for it — possibly none yet, when only the turn's chips have landed,
   * in which case the host fetches them.
   */
  onShowVerdict?: (verdicts: ClaimVerdict[], messageId: string) => void;
  /** Send a follow-up user message (used by "ask me about this claim"). */
  onAskAboutClaim?: (verdict: ClaimVerdict) => void;
  /** Press handler for a control the reply's `actions` block carried. */
  onActionClick?: (action: ChatMessageAction) => void;
  /**
   * "Adjust plan from this" on the room's athlete's message, for their coach
   * (carnet#1249): quotes it and turns the composer to the agent alone.
   * Absent wherever the row cannot be quoted.
   */
  onAdjustPlan?: () => void;
}

/**
 * Optional "what went wrong?" reason captured after a thumbs-down. Submitting
 * is optional — the down rating is already persisted; this only adds a comment
 * to the same feedback row. Pre-fills with any saved reason on reload.
 */
function FeedbackReasonForm({
  initialComment,
  onSubmit,
}: {
  initialComment?: string;
  onSubmit: (comment: string) => void;
}) {
  const { t } = useTranslation();
  const [value, setValue] = useState(initialComment ?? '');
  const [saved, setSaved] = useState(false);

  // The saved reason can arrive after mount (conversation reload); sync it in
  // as long as the user hasn't started editing.
  useEffect(() => {
    setValue(initialComment ?? '');
  }, [initialComment]);

  const submit = () => {
    onSubmit(value.trim());
    setSaved(true);
  };

  return (
    <div className="mt-2 flex items-center gap-2">
      <input
        type="text"
        value={value}
        onChange={(e) => {
          setValue(e.target.value);
          setSaved(false);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') submit();
        }}
        placeholder={t('chat.feedbackReasonPlaceholder')}
        aria-label={t('chat.feedbackReasonLabel')}
        className="touch-target flex-1 max-w-xs rounded border ghost-border bg-surface-container-high px-2 py-1 text-xs text-on-surface placeholder:text-outline focus:border-primary focus:outline-none"
      />
      <button
        type="button"
        onClick={submit}
        className={`${BADGE_TONE.primary.tone} ${BADGE_TONE.primary.hover} touch-target rounded px-2 py-1 text-xs transition-colors`}
      >
        {saved ? t('chat.feedbackReasonSaved') : t('chat.feedbackReasonSend')}
      </button>
    </div>
  );
}

/**
 * The action-row icon buttons share one shape; only the active feedback tones
 * differ. 18px on a fine pointer at desktop width; `touch-target` grows the
 * button to 44px elsewhere, and the flex centring keeps the 14px icon in the
 * middle of that growth (DESIGN.md "Layout").
 */
const ACTION_BUTTON_SHAPE = 'touch-target flex items-center justify-center p-0.5 transition-colors';
const ACTION_TONE_IDLE = 'text-outline hover:text-on-surface';
const ACTION_BUTTON = `${ACTION_BUTTON_SHAPE} ${ACTION_TONE_IDLE}`;

const MessageItem = memo(function MessageItem({
  conversationId = null,
  editsPlanDays = false,
  planSurface = null,
  message,
  metadata,
  feedback,
  isError = false,
  blocks,
  verdicts,
  assistantLabel,
  timestamp,
  groupStart = true,
  lead,
  onCopy,
  onShare,
  onThumbsUp,
  onThumbsDown,
  feedbackComment,
  onSubmitReason,
  onRetry,
  onShowVerdict,
  onAskAboutClaim,
  onActionClick,
  onAdjustPlan,
}: MessageItemProps) {
  const { t, i18n } = useTranslation();
  // A row a group thread shows from the room. Another member's, or the
  // coach's reply to another member, speaks from the room's side of the
  // thread under that member's name, whatever its role.
  const room = message.room;
  const fromPeer = room !== undefined && !room.own;
  const isUser = message.role === 'user' && !fromPeer;
  // A command's answer, an agent's welcome or a failed turn's notice: the
  // platform wrote it, so it has no model to label, rate or regenerate, and no
  // answer to share.
  const platformRow = !isModelReply(message.finish_reason);
  // The agent that answered this row when it says so: an `@mention` hands a
  // turn to another agent than the thread's (carnet#1836).
  const agent = message.answered_by_title ?? assistantLabel ?? t('shell.brandName');
  const peerName = room?.author_name ?? room?.author_user_id ?? '';
  const author = fromPeer ? `${agent} · ${t('chat.roomReplyTo', { name: peerName })}` : agent;
  // A row of the coach's private lane in a room (carnet#1249): only the coach
  // and the agent see it, and the row says so to the eye and to a screen reader.
  const audience = audienceOf(message);
  const privateAria = audience === 'private' ? t(PRIVATE_LANE_KEYS.bubbleAria, { agent }) : undefined;

  const messageVerdicts = useMemo(
    () => (verdicts ?? []).filter((v) => v.message_id === message.id),
    [verdicts, message.id],
  );

  // One list, whatever the turn's age: the server's own blocks when it just
  // landed, the same shape decoded from the persisted row when it did not.
  // Either way the verdict rows, once read, are the reply's one chip rail.
  const replyBlocks = useMemo(
    () => (blocks ? withVerdictRows(blocks, messageVerdicts) : transcriptBlocks(message, messageVerdicts)),
    [blocks, message, messageVerdicts],
  );

  // The reply's charts, which the prose positions with its ⟦viz:N⟧ markers
  // rather than appending in a lump — so they are resolved once here and drawn
  // inside the prose arm below.
  const scenes = useMemo(() => {
    const scene = replyBlocks.find((block) => block.type === 'scene');
    return scene?.type === 'scene' ? parseSceneBlocks(scene.scene_blocks) : [];
  }, [replyBlocks]);

  // What the copy and share buttons hand out. The reply's own text carries the
  // ⟦viz:N⟧ markers this surface turns into charts; pasted anywhere else they
  // are a token that means nothing, so each becomes a line naming its chart.
  const readableCopy = useMemo(
    () => copyableText(message.content, scenes, t),
    [message.content, scenes, t],
  );

  /**
   * Draw one reply block.
   *
   * The only place this surface decides what a piece of a reply looks like.
   * Every arm renders what the server already chose to send; none of them
   * inspects the prose to work out whether a different arm should have fired.
   */
  function renderBlock(block: ReplyBlock, key: number): ReactNode {
    switch (block.type) {
      case 'prose': {
        // The athlete's own words are shown as typed — a question is not
        // markdown, and a stray asterisk should stay an asterisk.
        if (isUser) {
          return (
            <p key={key} className="whitespace-pre-wrap break-words text-base leading-relaxed">
              {block.text}
            </p>
          );
        }
        const segments = splitVizMarkers(linkifyUrls(block.text));
        return (
          <div
            key={key}
            className={`text-on-surface text-base leading-relaxed prose prose-sm dark:prose-invert max-w-none prose-a:text-primary prose-a:underline hover:prose-a:text-primary/80 ${isError ? 'text-error' : ''}`}
          >
            {segments.map((segment, i) =>
              segment.kind === 'prose' ? (
                <Markdown key={i} remarkPlugins={[remarkGfm]} components={MARKDOWN_COMPONENTS}>
                  {segment.text}
                </Markdown>
              ) : (
                scenes[segment.index] && <SceneView key={i} block={scenes[segment.index]} />
              ),
            )}
          </div>
        );
      }

      case 'activity_list':
        return (
          <details key={key} className="mb-3">
            <summary className="cursor-pointer select-none text-sm text-on-surface-variant transition-colors hover:text-on-surface">
              {t('app.yourActivitiesCount', { count: countActivities(block.text) })}
            </summary>
            <div className="mt-2 ml-4 text-on-surface text-sm prose prose-sm dark:prose-invert max-w-none">
              <Markdown remarkPlugins={[remarkGfm]} components={MARKDOWN_COMPONENTS}>
                {block.text}
              </Markdown>
            </div>
          </details>
        );

      case 'workout_plan': {
        const plan = parseWorkoutPlan(JSON.stringify(block.plan));
        if (!plan) return null;
        // Beside the athlete workspace's calendar the card is one line: the
        // calendar draws the plan, and publishing lives in its header. On the
        // athlete's own Plan tab the line reads the own plan again instead.
        if (planSurface?.kind === 'own') {
          return (
            <Suspense key={key} fallback={null}>
              <OwnPlanChangeEntry onShowCalendar={planSurface.onShowCalendar} />
            </Suspense>
          );
        }
        if (planSurface !== null) {
          return (
            <PlanChangeEntry
              key={key}
              conversationId={conversationId}
              draft={planCardDraft(block)?.draft ?? null}
              onShowCalendar={planSurface.onShowCalendar}
            />
          );
        }
        // A coach's draft for the thread's athlete carries its controls on
        // the card; the controls decide for themselves who may see them.
        const shown = conversationId === null ? null : planCardDraft(block);
        const controls =
          shown && conversationId !== null ? (
            <PlanDraftControls conversationId={conversationId} subject={shown.subject} draft={shown.draft} />
          ) : null;
        // In a coach's plan thread, a card naming its athlete offers the
        // family editor on each day; the card decides who may see it.
        const subject = editsPlanDays && conversationId !== null ? parsePlanSubject(block.subject) : null;
        if (subject !== null && conversationId !== null) {
          return (
            <CoachPlanCard key={key} conversationId={conversationId} subject={subject} plan={plan}>
              {controls}
            </CoachPlanCard>
          );
        }
        return (
          <WorkoutPlanCard key={key} plan={plan}>
            {controls}
          </WorkoutPlanCard>
        );
      }

      // The charts this block carries are positioned by the prose's own
      // ⟦viz:N⟧ markers and drawn in the prose arm. Drawing them here too is
      // the same chart twice.
      case 'scene':
        return null;

      case 'scene_image':
        return (
          <img
            key={key}
            src={block.url}
            alt={block.caption ?? t('chat.chartAlt')}
            className="mt-3 max-w-full rounded-lg"
          />
        );

      case 'verdicts': {
        // The turn's chips preview the verdicts until the rows land; once the
        // rows exist they are the count, so the chip cannot grow when a chip
        // and its row spell the claim differently.
        const severities =
          messageVerdicts.length > 0
            ? messageVerdicts.map((row) => ({ status: row.status, evidence_strength: row.evidence_strength }))
            : block.chips.map(verdictChipSeverity);
        const summary = summarizeVerdicts(severities);
        if (!summary || isUser) return null;
        const single = messageVerdicts.length === 1 ? messageVerdicts[0] : null;
        const tone = verdictBadgeTone(summary.tone);
        return (
          <div key={key} className="mt-2 flex flex-wrap items-center gap-2">
            <button
              type="button"
              data-testid="verdict-chip"
              // A screen reader names the chip's middle dot or swallows it, so
              // the spoken label joins the counts with a pause instead.
              aria-label={t('app.claimVerdictsStatus', {
                status: verdictChipLabel(t, summary, i18n.language, VERDICT_SPOKEN_SEPARATOR),
              })}
              onClick={onShowVerdict ? () => onShowVerdict(messageVerdicts, message.id) : undefined}
              className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs transition-colors focus-ring ${BADGE_TONE[tone].tone} ${BADGE_TONE[tone].hover}`}
              title={
                // The tooltip names the status the chip leads with — a
                // supported reply's is « supported », never the « worst » —
                // and the evidence behind it only when the rows carry one.
                summary.worstStrength === null
                  ? t(countKey(summary.count, i18n.language, CLAIM_VERDICT_SUMMARY_STATUS_ONLY_KEYS), {
                      count: summary.count,
                      status: t(VERDICT_STATUS_LABEL_KEY[summary.headlineStatus]),
                    })
                  : t(countKey(summary.count, i18n.language, CLAIM_VERDICT_SUMMARY_KEYS), {
                      count: summary.count,
                      status: t(VERDICT_STATUS_LABEL_KEY[summary.headlineStatus]),
                      strength: t(EVIDENCE_STRENGTH_LABEL_KEY[summary.worstStrength]),
                    })
              }
            >
              {verdictToneAlerts(summary.tone) ? (
                <ShieldAlert className="h-3 w-3" aria-hidden="true" />
              ) : (
                <Shield className="h-3 w-3" aria-hidden="true" />
              )}
              <span>{verdictChipLabel(t, summary, i18n.language)}</span>
            </button>
            {summary.count > 1 ? <span className="text-xs text-outline">{t('chat.clickForDetails')}</span> : null}
            {onAskAboutClaim && single ? (
              <button
                type="button"
                onClick={() => onAskAboutClaim(single)}
                className="text-xs text-primary hover:underline"
              >
                {t('chat.askAboutClaim')}
              </button>
            ) : null}
          </div>
        );
      }

      case 'actions':
        // An agent's welcome offers its starters as the empty thread does:
        // ink links in a row under a caption, no pill (D3, carnet#1528). A
        // command it offers (Change agent, carnet#2200) is not something to
        // ask, so it takes a row of its own under them.
        if (message.finish_reason === AGENT_WELCOME_FINISH_REASON) {
          const isCommand = (action: ChatMessageAction) => action.value.startsWith(COMMAND_PREFIX);
          const rows = [
            { id: 'welcome-starters', title: block.title, actions: block.actions.filter((action) => !isCommand(action)) },
            { id: 'welcome-commands', title: null, actions: block.actions.filter(isCommand) },
          ].filter((row) => row.actions.length > 0);
          return (
            <div key={key} className="mt-5 flex flex-col gap-3">
              {rows.map((row) => (
                <div key={row.id} data-testid={row.id}>
                  {row.title ? <p className="text-xs text-on-surface-variant">{row.title}</p> : null}
                  <div className="mt-0.5 flex flex-wrap items-center gap-x-5">
                    {row.actions.map((action, idx) => (
                      <button
                        key={`${action.value}-${idx}`}
                        type="button"
                        onClick={() => onActionClick?.(action)}
                        className="inline-flex items-center rounded text-sm font-medium text-primary transition-colors hover:text-primary-hover focus-ring touch-target"
                      >
                        {action.label}
                      </button>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          );
        }
        return (
          <div key={key} className="mt-3">
            {block.title ? (
              <div className="mb-1.5 text-xs font-medium text-on-surface-variant">{block.title}</div>
            ) : null}
            <div className="flex flex-wrap gap-2">
              {block.actions.map((action, idx) => (
                <button
                  key={`${action.value}-${idx}`}
                  type="button"
                  onClick={() => onActionClick?.(action)}
                  className={`${BADGE_TONE.primary.tone} ${BADGE_TONE.primary.hover} touch-target inline-flex items-center rounded-lg px-3 py-1.5 text-sm transition-colors`}
                >
                  {action.label}
                </button>
              ))}
            </div>
          </div>
        );

      case 'reconnect':
        return (
          <div key={key} className="mt-3">
            {/* Why, where the prose does not say it. A sentence with the link
                written in it is for a surface with no control. */}
            {block.text && !block.text.includes(block.url) && (
              <p className="mb-2 text-sm text-on-surface">{block.text}</p>
            )}
            <a
              href={block.url}
              target="_blank"
              rel="noopener noreferrer"
              // A click opens the reconnect in a tab of the app's own, which
              // closes itself when the connect comes back, so the athlete is
              // back in this thread; the attributes cover a middle-click.
              onClick={(event) => {
                event.preventDefault();
                startOAuthInNewTab(block.url);
              }}
              className="inline-flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-medium text-on-primary no-underline transition-colors hover:bg-primary/90"
            >
              <RefreshCw className="h-4 w-4" />
              {t('companion.sources.reconnect', { provider: block.display_name })}
            </a>
          </div>
        );

      // The switch for each consent to AI use the turn's reads were withheld
      // for, under the reply: the agent's prose names it, this gives it
      // (carnet#1968).
      case 'ai_consent':
        return <AiConsentCard key={key} consents={block.consents} />;

      // What the envelope check found on this turn's sessions, in the
      // platform's own sentences beside the plan card (carnet#1495).
      case 'envelope_notice':
        return <EnvelopeNotice key={key} heading={block.heading} lines={block.lines} />;

      // A quota notice is a fact about the turn, not about the message: the
      // conversation's usage banner shows it once, above the transcript.
      case 'notice':
        return null;
    }
  }

  // The group's coach correcting one of the agent's replies (carnet#847): the
  // coach's words from the room's side, never the athlete's own bubble and
  // never a rateable reply, under the opening of the reply it corrects.
  if (room?.speaker === 'correction' && !room.withheld) {
    const label = correctionAuthorLabel(t, {
      own: room.own,
      memberName: peerName,
      correctorName: room.corrector_name,
    });
    return (
      <MessageBubble side="assistant" authorLabel={label} timestamp={timestamp} groupStart={groupStart}>
        {room.corrects && (
          <p
            data-testid="room-correction-quote"
            className="mb-1 truncate border-l-2 ghost-border pl-2 text-xs text-on-surface-variant"
          >
            {t('chat.roomCorrectionOf', { excerpt: room.corrects.excerpt })}
          </p>
        )}
        <p
          data-testid="room-entry-correction"
          className="whitespace-pre-wrap break-words text-base leading-relaxed text-on-surface"
        >
          {message.content}
        </p>
      </MessageBubble>
    );
  }

  // An entry the author's sharing consent withholds keeps its place in the
  // room as a placeholder — never a silent gap — naming no one.
  if (room?.withheld) {
    return (
      <MessageBubble side="assistant" timestamp={timestamp} groupStart={groupStart}>
        <p data-testid="room-entry-withheld" className="text-sm italic text-on-surface-variant">
          {t(room.speaker === 'coach' ? 'chat.roomReplyHidden' : 'chat.roomEntryHidden')}
        </p>
      </MessageBubble>
    );
  }

  // Another member's own words, shown as typed under their name. On the
  // room's athlete's message their coach can start a private plan change from
  // it — on hover, on focus, or always on a coarse pointer, like every action.
  if (fromPeer && room.speaker === 'member') {
    return (
      <MessageBubble
        side="assistant"
        authorLabel={peerName}
        avatar={<CoachAvatar label={peerName} />}
        timestamp={timestamp}
        groupStart={groupStart}
        actions={
          onAdjustPlan ? (
            <button
              type="button"
              onClick={onAdjustPlan}
              data-testid="adjust-plan-from-message"
              className="touch-target inline-flex items-center gap-1.5 rounded py-1 text-sm font-medium text-primary transition-colors hover:underline focus-ring"
            >
              <ClipboardList className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              {t(PRIVATE_LANE_KEYS.adjustFromMessage)}
            </button>
          ) : undefined
        }
      >
        <p data-testid="room-entry-member" className="whitespace-pre-wrap break-words text-base leading-relaxed text-on-surface">
          {message.content}
        </p>
      </MessageBubble>
    );
  }

  if (isUser) {
    return (
      <MessageBubble
        side="user"
        timestamp={timestamp}
        groupStart={groupStart}
        audience={audience}
        ariaLabel={privateAria}
      >
        <span className="sr-only">{t('chat.senderYou')}</span>
        {message.quote ? (
          <div data-testid="message-quote" className="mb-1.5 border-l-2 border-warning/60 pl-2">
            <p className="text-xs font-medium text-on-warning-container">
              {t(PRIVATE_LANE_KEYS.quoteChip, { name: message.quote.author_display_name })}
            </p>
            <p className="line-clamp-3 whitespace-pre-wrap break-words text-sm text-on-surface-variant">
              {message.quote.content}
            </p>
          </div>
        ) : null}
        {replyBlocks.map((block, index) => renderBlock(block, index))}
      </MessageBubble>
    );
  }

  // The row's actions live under the bubble and show on hover, focus or a
  // coarse pointer. An error row offers only the retry; a command reply or an
  // agent's welcome, only the copy — there is no model to rate or re-run.
  // Each icon-only button is named by `aria-label`; the `title` is its
  // pointer tooltip, which assistive tech does not reliably read as a name.
  const actions = isError ? (
    onRetry && (
      <button
        onClick={onRetry}
        className="flex items-center gap-1 rounded bg-surface-container-high px-2 py-1 text-xs font-medium text-on-surface transition-colors hover:bg-surface-container-highest"
      >
        <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
        <span>{t('chat.retry')}</span>
      </button>
    )
  ) : (
    <div role="group" aria-label={t('chat.messageActions')} className="flex flex-wrap items-center gap-3">
      {onCopy && (
        <button
          onClick={() => onCopy(readableCopy)}
          className={ACTION_BUTTON}
          title={t('chat.copyMessage')}
          aria-label={t('chat.copyMessage')}
        >
          <Copy className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      )}
      {onShare && !platformRow && (
        <button
          onClick={() => onShare(readableCopy)}
          className={ACTION_BUTTON}
          title={t('chat.share')}
          aria-label={t('chat.share')}
        >
          <Share2 className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      )}
      {onThumbsUp && !platformRow && (
        <button
          onClick={onThumbsUp}
          className={`${ACTION_BUTTON_SHAPE} ${feedback === 'up' ? 'text-primary' : ACTION_TONE_IDLE}`}
          title={t('chat.feedbackGood')}
          aria-label={t('chat.feedbackGood')}
        >
          <ThumbsUp className={`h-3.5 w-3.5 ${feedback === 'up' ? 'fill-current' : ''}`} aria-hidden="true" />
        </button>
      )}
      {onThumbsDown && !platformRow && (
        <button
          onClick={onThumbsDown}
          className={`${ACTION_BUTTON_SHAPE} ${feedback === 'down' ? 'text-error' : ACTION_TONE_IDLE}`}
          title={t('chat.feedbackPoor')}
          aria-label={t('chat.feedbackPoor')}
        >
          <ThumbsDown className={`h-3.5 w-3.5 ${feedback === 'down' ? 'fill-current' : ''}`} aria-hidden="true" />
        </button>
      )}
      {onRetry && !platformRow && (
        <button
          onClick={onRetry}
          className={ACTION_BUTTON}
          title={t('chat.regenerateResponse')}
          aria-label={t('chat.regenerateResponse')}
        >
          <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      )}
      {metadata && !platformRow && (
        <span className="ml-2 text-xs text-outline">
          {metadata.model}{metadata.executionTimeMs ? ` · ${formatDecimal(metadata.executionTimeMs / 1000, 1, i18n.language)}s` : ''}
        </span>
      )}
    </div>
  );

  return (
    <>
      <MessageBubble
        side="assistant"
        authorLabel={author}
        avatar={<CoachAvatar label={agent} />}
        timestamp={timestamp}
        groupStart={groupStart}
        finishReason={message.finish_reason}
        actions={room ? undefined : actions}
        audience={audience}
        ariaLabel={privateAria}
        tag={audience === 'private' ? <PrivateReplyTag /> : undefined}
      >
        {lead}
        {replyBlocks.map((block, index) => renderBlock(block, index))}
      </MessageBubble>
      {/* Optional thumbs-down reason — the down rating is already saved; this
          adds/updates the free-text comment on the same feedback row. */}
      {!isError && feedback === 'down' && onSubmitReason && (
        <div className="ml-10">
          <FeedbackReasonForm initialComment={feedbackComment} onSubmit={onSubmitReason} />
          {/* More than a reason fits: the feedback thread, with this reply
              attached, is a hash link the shell's router opens. */}
          {conversationId !== null ? (
            <a
              href={`#${feedbackReplyRoute(conversationId, message.id)}`}
              data-testid="feedback-tell-team-more"
              className="mt-1.5 inline-flex items-center gap-1 rounded text-xs font-medium text-primary hover:underline focus-ring"
            >
              {t('feedback.tellTeamMore')}
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
            </a>
          ) : null}
        </div>
      )}
    </>
  );
});

export default MessageItem;
