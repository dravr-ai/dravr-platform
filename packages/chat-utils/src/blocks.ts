// ABOUTME: Decodes a persisted transcript row into the same ReplyBlock list a live turn arrives in
// ABOUTME: So each client walks one block list, whether the turn just landed or was read back from history; a command reply keeps its line breaks on the way

import type { ClaimVerdict, DraftState, Message, PlanSubject, ReplyBlock } from '@pierre/shared-types';
import { cardShowsOpenDraft, parseDraftState, parsePlanSubject } from '@pierre/shared-types';
import { splitActivityContent } from './activity';
import { stripToolScaffolding } from './conversation';
import { parseSceneBlocks } from './viz';

/** `kind` marking the stored scene entry that is a workout plan, not a chart. */
const WORKOUT_PLAN_KIND = 'workout_plan';

/** The `finish_reason` of a turn a slash command answered, not a coach. */
export const COMMAND_FINISH_REASON = 'command';

/**
 * The `finish_reason` of the opening an agent posts, as itself, when it is
 * bound into a thread (carnet#735): written by the platform, no model call.
 */
export const AGENT_WELCOME_FINISH_REASON = 'agent_welcome';

/**
 * The `finish_reason` of the localized `messaging.turn_interrupted` notice the
 * platform closes a turn with when it fails after its question was stored
 * (carnet#1362): written by the platform, no model call. The notice itself
 * says to send the question again, so it offers no second retry (carnet#1363).
 */
const INTERRUPTED_FINISH_REASON = 'interrupted';

/**
 * The `finish_reason` of the `system` row that opens a new topic inside the
 * athlete's personal thread — what "+" and `/reset` write there instead of a
 * new conversation. It has no content: each client draws it as a rule with
 * its date.
 */
export const DIVIDER_FINISH_REASON = 'divider';

/** Whether a transcript row is the divider a new topic opened with. */
export function isDivider(message: Pick<Message, 'finish_reason'>): boolean {
  return message.finish_reason === DIVIDER_FINISH_REASON;
}

/**
 * Whether a model wrote this row.
 *
 * A command's answer, an agent's welcome and a failed turn's notice are
 * written by the platform: there is no model reply to rate, regenerate or
 * label with a model, nor an answer to share. Every client offers such a row
 * its copy action only.
 */
export function isModelReply(finishReason: string | undefined): boolean {
  return (
    finishReason !== COMMAND_FINISH_REASON &&
    finishReason !== AGENT_WELCOME_FINISH_REASON &&
    finishReason !== INTERRUPTED_FINISH_REASON
  );
}

/**
 * Keep every line of a command reply on its own line under a markdown renderer.
 *
 * Command handlers answer in inline markdown, so the text itself needs no
 * repair. What a markdown renderer does change is the line structure: a lone
 * newline is a soft break, which is how `/help` collapsed into a single
 * paragraph, so each one becomes a hard break. A blank line still separates
 * paragraphs, and a hard break at the end of a list item is inert.
 */
function commandReplyMarkdown(text: string): string {
  return text
    .split('\n')
    .map((line) => (line.trim().length === 0 ? '' : `${line.trimEnd()}  `))
    .join('\n');
}

/**
 * Rebuild the reply blocks for a message the server sent no block list for.
 *
 * A live turn arrives already decomposed — the pipeline read the surface's
 * render capabilities and decided what gets its own block. A history read has
 * only the persisted row, so the same decomposition is done here, once, from
 * the columns that row carries: the activity list baked into older content,
 * the resolved scenes, and the workout plan among them.
 *
 * The `scene` block keeps `scene_blocks` verbatim rather than filtering the
 * plan out of it, because the prose's `⟦viz:N⟧` markers index that array
 * positionally and a filtered copy would shift every chart by one.
 *
 * @param message the persisted row.
 * @param verdicts the conversation's verdict rows for this message, when the
 *   surface read them. They become the reply's `verdicts` block, the same one a
 *   live turn carries.
 */
export function transcriptBlocks(
  message: Message,
  verdicts: readonly ClaimVerdict[] = [],
): ReplyBlock[] {
  const blocks: ReplyBlock[] = [];

  // Defensive: whole tool-plumbing rows are filtered upstream; this guards the
  // rarer case of scaffolding leaking into a visible turn's own content.
  const cleaned = stripToolScaffolding(message.content);

  if (message.role === 'user') {
    const asked = cleaned.trim();
    return asked.length > 0 ? [{ type: 'prose', text: asked }] : [];
  }

  // A command's reply is one prose block in the dialect the surface reads;
  // it never carries an activity list, a scene or a plan.
  const isCommandReply = message.finish_reason === COMMAND_FINISH_REASON;
  const [activityList, analysis] = isCommandReply ? [null, cleaned] : splitActivityContent(cleaned);

  if (activityList) {
    blocks.push({ type: 'activity_list', text: activityList });
  }

  const body = activityList ? analysis : cleaned;
  const prose = (isCommandReply ? commandReplyMarkdown(body) : body).trim();
  if (prose.length > 0) {
    blocks.push({ type: 'prose', text: prose });
  }

  if (message.scene_blocks) {
    blocks.push({ type: 'scene', scene_blocks: message.scene_blocks });
  }

  const plan = parseSceneBlocks(message.scene_blocks).find(
    (block) => block.kind === WORKOUT_PLAN_KIND,
  );
  if (plan && 'plan' in plan) {
    blocks.push({ type: 'workout_plan', plan: plan.plan, ...storedPlanDraft(plan) });
  }

  // The envelope notice the platform wrote beside the plan: the same block the
  // live turn drew, so a reload shows what the edit left outside the evidence.
  const notice = message.envelope_notice;
  if (notice && notice.lines.length > 0) {
    blocks.push({ type: 'envelope_notice', heading: notice.heading, lines: notice.lines });
  }

  // The consent switches the reply offered (carnet#1968), ahead of its
  // controls as the live turn lays them out, so a reload still offers them.
  const consent = message.ai_consent;
  if (consent && consent.consents.length > 0) {
    blocks.push({ type: 'ai_consent', consents: consent.consents });
  }

  // A persisted command reply keeps the controls it carried, so a reload
  // draws the same buttons the live turn did. The block is the live shape
  // exactly — no `title` key when the reply had no title — so both renderers'
  // existing `actions` arm draws it unchanged.
  const actions = message.actions;
  if (actions && actions.actions.length > 0) {
    blocks.push(
      actions.title
        ? { type: 'actions', title: actions.title, actions: actions.actions }
        : { type: 'actions', actions: actions.actions },
    );
  }

  const rail = verdictsBlock(verdicts);
  if (rail) {
    blocks.push(rail);
  }

  return blocks;
}

/**
 * The draft fields a stored plan entry carries beside its plan, in the shape
 * the live `workout_plan` block carries them: `subject` and `draft` when the
 * entry is a coach's draft view of the thread's athlete, `draft: null` when it
 * names the athlete with no draft open, nothing at all on any other card — so
 * a reload draws the controls the live turn did.
 */
function storedPlanDraft(entry: object): { subject?: PlanSubject; draft?: DraftState | null } {
  const fields = entry as { subject?: unknown; draft?: unknown };
  const subject = parsePlanSubject(fields.subject);
  if (subject === null) return {};
  if (fields.draft === null) return { subject, draft: null };
  const draft = parseDraftState(fields.draft);
  return draft === null ? { subject } : { subject, draft };
}

/**
 * The coach's draft a `workout_plan` block shows, with the athlete it is for,
 * or `null` for a card that shows no draft — every card outside a coach's plan
 * thread, and one inside it with no draft open.
 *
 * Read from the block whether it arrived live or was decoded from history,
 * and validated here either way: what decides whether the Publish and Discard
 * controls exist is never taken on trust from the wire.
 */
export function planCardDraft(
  block: Extract<ReplyBlock, { type: 'workout_plan' }>,
): { subject: PlanSubject; draft: DraftState } | null {
  const subject = parsePlanSubject(block.subject);
  const draft = parseDraftState(block.draft);
  return subject !== null && draft !== null ? { subject, draft } : null;
}

/**
 * Whether a plan card in the thread already shows the coach's open draft
 * `open` as it stands — so its Publish and Discard controls are on screen.
 * The open draft is drawn on its own only when none does: one saved from an
 * MCP client, from the coach's own chat or editor, or whose saving reply sits
 * outside what the thread has read, is still theirs to review. Matched by
 * `cardShowsOpenDraft`, the rule the card's controls follow: a card left by a
 * draft since discarded, or by an earlier save of this one, never hides it.
 */
export function threadCarriesDraft(
  blocksByMessage: Iterable<readonly ReplyBlock[]>,
  open: DraftState,
): boolean {
  for (const blocks of blocksByMessage) {
    for (const block of blocks) {
      const card = block.type === 'workout_plan' ? planCardDraft(block) : null;
      if (card !== null && cardShowsOpenDraft(open, card.draft)) return true;
    }
  }
  return false;
}

/**
 * The `verdicts` block a reply carries for its persisted verdict rows, or
 * `null` when it has none. One conversion for both a history read and a live
 * turn whose rows were read after it landed.
 */
function verdictsBlock(verdicts: readonly ClaimVerdict[]): ReplyBlock | null {
  if (verdicts.length === 0) return null;
  return {
    type: 'verdicts',
    chips: verdicts.map((verdict) => ({
      claim: verdict.claim_text,
      contradicted: verdict.status === 'contradicted',
    })),
  };
}

/**
 * Put a live turn's persisted verdict rows into the blocks it streamed.
 *
 * The stream's `verdicts` block names only the claims the pipeline flagged,
 * so a reply whose claims were all supported streams no chip at all, while
 * the conversation's verdict read returns every row. Once those rows are
 * read, they become the reply's one `verdicts` block — in the streamed
 * block's place when there was one, after the rest otherwise — so a live
 * reply draws the same rail a reload of it does. With no rows yet, the
 * streamed blocks stand as they arrived.
 *
 * @param blocks the blocks the turn streamed for this message.
 * @param verdicts the conversation's verdict rows for this message.
 */
export function withVerdictRows(
  blocks: readonly ReplyBlock[],
  verdicts: readonly ClaimVerdict[],
): ReplyBlock[] {
  const rail = verdictsBlock(verdicts);
  if (!rail) return [...blocks];
  const at = blocks.findIndex((block) => block.type === 'verdicts');
  if (at === -1) return [...blocks, rail];
  return blocks
    .filter((block, index) => block.type !== 'verdicts' || index === at)
    .map((block) => (block.type === 'verdicts' ? rail : block));
}
