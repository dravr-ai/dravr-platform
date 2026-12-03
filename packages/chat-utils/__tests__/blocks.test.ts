// ABOUTME: Unit tests for decoding a persisted transcript row into a live turn's ReplyBlock shape
// ABOUTME: Red when a history read stops producing the block a live turn carries for the same reply

import { describe, it, expect } from 'vitest';
import type { ClaimVerdict, Message, ReplyBlock } from '@pierre/shared-types';
import { isModelReply, planCardDraft, threadCarriesDraft, transcriptBlocks, withVerdictRows } from '../src/blocks';

const CHART = {
  kind: 'chart',
  view_box: { width: 640, height: 360 },
  nodes: [{ node: 'path', d: 'M40 300 L520 120', stroke: 'activity', width: 2 }],
  title: 'Weekly load',
};

const PLAN = { kind: 'workout_plan', plan: { plan_window: { start: '2026-09-01', end: '2026-09-07' } } };

/** The athlete a coach's plan thread is about, as the block names them. */
const SUBJECT = { user_id: 'user-alice', display_name: 'Alice Runner' };

/** The coach's open draft, with one week the athlete also changed. */
const DRAFT = {
  draft_id: 'draft-7',
  updated_at: '2026-10-16T14:05:00Z',
  conflicts: [{ week_start: '2026-10-19', reason: 'athlete_changed_week' as const }],
  season_relaid: false,
};

function assistantRow(overrides: Partial<Message> = {}): Message {
  return {
    id: 'msg-1',
    role: 'assistant',
    content: 'Your load is climbing.',
    created_at: '2026-08-24T10:00:00Z',
    ...overrides,
  };
}

function verdictRow(overrides: Partial<ClaimVerdict> = {}): ClaimVerdict {
  return {
    id: 'v1',
    conversation_id: 'conv-1',
    message_id: 'msg-1',
    agent_id: 'coach-1',
    claim_text: 'Your VO2max is 82.',
    category: 'physiological',
    status: 'contradicted',
    evidence_strength: 'none',
    confidence: 0.9,
    layer_fired: 'deterministic',
    explanation: null,
    evidence_refs: null,
    created_at: '2026-08-24T10:00:01Z',
    ...overrides,
  };
}

describe('transcriptBlocks', () => {
  it('decodes a plain assistant row into exactly one prose block', () => {
    expect(transcriptBlocks(assistantRow())).toEqual([
      { type: 'prose', text: 'Your load is climbing.' },
    ]);
  });

  it('lifts a baked-in activity list into its own block, ahead of the prose', () => {
    const row = assistantRow({
      content:
        'Your Activities:\n1. Long run - 24 km - 2h02\n2. Threshold 3x10 - 14 km - 1h05' +
        '\n\n---\n\n**Analysis:**\n\n' +
        'Your load is climbing.',
    });

    const blocks = transcriptBlocks(row);
    expect(blocks[0].type).toBe('activity_list');
    expect(blocks[0]).toHaveProperty('text');
    const list = blocks[0] as { type: 'activity_list'; text: string };
    expect(list.text).toContain('1. Long run - 24 km - 2h02');
    expect(blocks[1]).toEqual({ type: 'prose', text: 'Your load is climbing.' });
  });

  it('keeps scene_blocks verbatim so the prose markers still index them', () => {
    // The plan sits at index 1 of the stored array. Filtering it out of the
    // `scene` block would shift ⟦viz:1⟧ onto the wrong chart.
    const sceneBlocks = JSON.stringify([CHART, PLAN]);
    const blocks = transcriptBlocks(
      assistantRow({ content: 'Look: ⟦viz:0⟧', scene_blocks: sceneBlocks }),
    );

    expect(blocks).toEqual([
      { type: 'prose', text: 'Look: ⟦viz:0⟧' },
      { type: 'scene', scene_blocks: sceneBlocks },
      { type: 'workout_plan', plan: PLAN.plan },
    ]);
  });

  it('draws a stored envelope notice after the plan card, as the live turn did', () => {
    const notice = {
      heading: 'Saved as written, outside what the evidence supports:',
      lines: ['2026-07-14 Tue: The average of work and float is about 72% of maximal aerobic intensity.'],
    };
    const blocks = transcriptBlocks(
      assistantRow({ scene_blocks: JSON.stringify([PLAN]), envelope_notice: notice }),
    );
    const kinds = blocks.map((block) => block.type);
    expect(kinds.indexOf('envelope_notice')).toBe(kinds.indexOf('workout_plan') + 1);
    expect(blocks.find((block) => block.type === 'envelope_notice')).toEqual({
      type: 'envelope_notice',
      ...notice,
    });

    const empty = transcriptBlocks(assistantRow({ envelope_notice: { heading: notice.heading, lines: [] } }));
    expect(empty.some((block) => block.type === 'envelope_notice')).toBe(false);
  });

  it('draws the stored consent switches after the prose and activities, before the verdicts (carnet#1968)', () => {
    const consents = [
      { provider: 'garmin', relayed_through: ['intervals_icu'] },
      { provider: 'whoop', relayed_through: [] },
    ];
    const blocks = transcriptBlocks(
      assistantRow({
        content: 'Your Activities:\n1. Long run - 24 km - 2h02\n\n---\n\n**Analysis:**\n\nYour load is climbing.',
        ai_consent: { consents },
      }),
      [verdictRow()],
    );
    expect(blocks.map((block) => block.type)).toEqual(['activity_list', 'prose', 'ai_consent', 'verdicts']);
    expect(blocks[2]).toEqual({ type: 'ai_consent', consents });

    const empty = transcriptBlocks(assistantRow({ ai_consent: { consents: [] } }));
    expect(empty.some((block) => block.type === 'ai_consent')).toBe(false);
  });

  it('keeps the consent switches ahead of the controls a reply carried, as the live turn does', () => {
    const blocks = transcriptBlocks(
      assistantRow({
        ai_consent: { consents: [{ provider: 'garmin', relayed_through: [] }] },
        actions: { actions: [{ label: 'Plan my week', action_type: 'postback', value: 'Plan my week' }] },
      }),
    );
    expect(blocks.map((block) => block.type)).toEqual(['prose', 'ai_consent', 'actions']);
  });

  it('turns the conversation\'s verdict rows into the reply\'s verdicts block', () => {
    const blocks = transcriptBlocks(assistantRow(), [
      verdictRow(),
      verdictRow({ id: 'v2', claim_text: 'Sleep 6h is plenty.', status: 'unsupported' }),
    ]);

    expect(blocks[1]).toEqual({
      type: 'verdicts',
      chips: [
        { claim: 'Your VO2max is 82.', contradicted: true },
        { claim: 'Sleep 6h is plenty.', contradicted: false },
      ],
    });
  });

  it('strips residual tool scaffolding before anything else reads the content', () => {
    const blocks = transcriptBlocks(
      assistantRow({ content: 'Recovery is fine. <tool_result>{"hrv":65}</tool_result> Keep going.' }),
    );

    expect(blocks).toHaveLength(1);
    const prose = blocks[0] as { type: 'prose'; text: string };
    expect(prose.text).not.toContain('tool_result');
    expect(prose.text).toContain('Recovery is fine.');
    expect(prose.text).toContain('Keep going.');
  });

  it('re-emits the controls a persisted command reply carried, after the prose', () => {
    const actions = [
      { label: 'Marathon Coach', action_type: 'postback', value: '/coach add @marathon-coach' },
      { label: 'Trail Coach', action_type: 'postback', value: '/coach add @trail-coach' },
    ];
    const blocks = transcriptBlocks(
      assistantRow({
        content: 'Your installed coaches:',
        finish_reason: 'command',
        actions: { title: 'Pick a coach', actions },
      }),
    );

    expect(blocks).toEqual([
      { type: 'prose', text: 'Your installed coaches:' },
      { type: 'actions', title: 'Pick a coach', actions },
    ]);
  });

  it('emits the actions block without a title key when the reply had none', () => {
    const actions = [{ label: 'Yes', action_type: 'postback', value: '/coach create confirm abc' }];
    const blocks = transcriptBlocks(
      assistantRow({ content: 'Create this coach?', actions: { actions } }),
    );

    expect(blocks[1]).toEqual({ type: 'actions', actions });
    expect(blocks[1]).not.toHaveProperty('title');
  });

  it('draws no controls for a persisted reply whose action list is empty', () => {
    expect(transcriptBlocks(assistantRow({ actions: { title: 'Nothing', actions: [] } }))).toEqual([
      { type: 'prose', text: 'Your load is climbing.' },
    ]);
  });

  it("carries a coach's draft and its athlete from the stored plan entry, as the live block does", () => {
    const stored = { ...PLAN, subject: SUBJECT, draft: DRAFT };
    const blocks = transcriptBlocks(assistantRow({ scene_blocks: JSON.stringify([stored]) }));

    expect(blocks.find((block) => block.type === 'workout_plan')).toEqual({
      type: 'workout_plan',
      plan: PLAN.plan,
      subject: SUBJECT,
      draft: DRAFT,
    });
  });

  it('keeps the athlete and an explicit no-draft, and drops a draft that breaks its shape', () => {
    const noDraft = transcriptBlocks(
      assistantRow({ scene_blocks: JSON.stringify([{ ...PLAN, subject: SUBJECT, draft: null }]) }),
    );
    expect(noDraft.find((block) => block.type === 'workout_plan')).toEqual({
      type: 'workout_plan',
      plan: PLAN.plan,
      subject: SUBJECT,
      draft: null,
    });

    const broken = transcriptBlocks(
      assistantRow({ scene_blocks: JSON.stringify([{ ...PLAN, subject: SUBJECT, draft: { draft_id: 7 } }]) }),
    );
    expect(broken.find((block) => block.type === 'workout_plan')).toEqual({
      type: 'workout_plan',
      plan: PLAN.plan,
      subject: SUBJECT,
    });

    // A draft with no athlete to name is no draft view at all.
    const orphan = transcriptBlocks(assistantRow({ scene_blocks: JSON.stringify([{ ...PLAN, draft: DRAFT }]) }));
    expect(orphan.find((block) => block.type === 'workout_plan')).toEqual({ type: 'workout_plan', plan: PLAN.plan });
  });

  it('gives a user row a single prose block and nothing else', () => {
    expect(
      transcriptBlocks({
        id: 'msg-0',
        role: 'user',
        content: 'How was my week?',
        created_at: '2026-08-24T09:59:00Z',
      }),
    ).toEqual([{ type: 'prose', text: 'How was my week?' }]);
  });
});

describe('withVerdictRows', () => {
  const prose: ReplyBlock = { type: 'prose', text: 'Your load is climbing.' };
  const actions: ReplyBlock = { type: 'actions', actions: [] };

  it('adds the rail a supported-only reply never streamed, as a reload draws it', () => {
    const rows = [verdictRow({ status: 'supported', evidence_strength: 'strong' })];

    const live = withVerdictRows([prose], rows);

    expect(live).toEqual(transcriptBlocks(assistantRow(), rows));
    expect(live[1]).toEqual({
      type: 'verdicts',
      chips: [{ claim: 'Your VO2max is 82.', contradicted: false }],
    });
  });

  it('replaces the streamed flagged-only block in place, leaving one rail', () => {
    const streamed: ReplyBlock[] = [
      prose,
      { type: 'verdicts', chips: [{ claim: 'Your VO2max is 82.', contradicted: true }] },
      actions,
    ];
    const rows = [
      verdictRow(),
      verdictRow({ id: 'v2', claim_text: 'Sleep 6h is plenty.', status: 'supported' }),
    ];

    const merged = withVerdictRows(streamed, rows);

    expect(merged).toEqual([
      prose,
      {
        type: 'verdicts',
        chips: [
          { claim: 'Your VO2max is 82.', contradicted: true },
          { claim: 'Sleep 6h is plenty.', contradicted: false },
        ],
      },
      actions,
    ]);
    expect(merged.filter((block) => block.type === 'verdicts')).toHaveLength(1);
  });

  it('keeps the streamed blocks as they arrived while no rows have been read', () => {
    const streamed: ReplyBlock[] = [
      prose,
      { type: 'verdicts', chips: [{ claim: 'Your VO2max is 82.', contradicted: true }] },
    ];

    expect(withVerdictRows(streamed, [])).toEqual(streamed);
  });
});

describe('isModelReply', () => {
  it("is false for the platform's rows: a command's answer and an agent's welcome", () => {
    expect(isModelReply('command')).toBe(false);
    expect(isModelReply('agent_welcome')).toBe(false);
  });

  it("is false for the notice the platform closes a failed turn with (carnet#1363)", () => {
    // The `messaging.turn_interrupted` notice already says to send the
    // question again: a Regenerate on it offered retry twice and re-sent the
    // question, and a rating filed feedback against a row no model wrote.
    expect(isModelReply('interrupted')).toBe(false);
  });

  it('is true for a model turn, whatever it stopped on, and for a row with no stamp', () => {
    expect(isModelReply('stop')).toBe(true);
    expect(isModelReply('length')).toBe(true);
    expect(isModelReply(undefined)).toBe(true);
  });
});

describe('planCardDraft', () => {
  it("returns the draft and its athlete a coach's plan card shows", () => {
    expect(planCardDraft({ type: 'workout_plan', plan: PLAN.plan, subject: SUBJECT, draft: DRAFT })).toEqual({
      subject: SUBJECT,
      draft: DRAFT,
    });
  });

  it('is null for every card that shows no draft', () => {
    // A card outside a plan thread, one inside it with no draft open, and one
    // whose draft or athlete did not survive the wire.
    expect(planCardDraft({ type: 'workout_plan', plan: PLAN.plan })).toBeNull();
    expect(planCardDraft({ type: 'workout_plan', plan: PLAN.plan, subject: SUBJECT, draft: null })).toBeNull();
    expect(planCardDraft({ type: 'workout_plan', plan: PLAN.plan, draft: DRAFT })).toBeNull();
    expect(
      planCardDraft({
        type: 'workout_plan',
        plan: PLAN.plan,
        subject: { user_id: '', display_name: 'Alice' },
        draft: DRAFT,
      }),
    ).toBeNull();
  });
});

describe('threadCarriesDraft', () => {
  const card = (draftId: string, updatedAt = DRAFT.updated_at) => ({
    type: 'workout_plan' as const,
    plan: PLAN.plan,
    subject: SUBJECT,
    draft: { ...DRAFT, draft_id: draftId, updated_at: updatedAt },
  });

  it('is true when a plan card in the thread shows the open draft', () => {
    const thread = [[{ type: 'prose' as const, text: 'Here it is.' }], [card(DRAFT.draft_id)]];
    expect(threadCarriesDraft(thread, DRAFT)).toBe(true);
  });

  it('is false for an empty thread, prose only, a card with no draft, or a discarded draft', () => {
    expect(threadCarriesDraft([], DRAFT)).toBe(false);
    expect(threadCarriesDraft([[{ type: 'prose', text: 'Hi' }]], DRAFT)).toBe(false);
    expect(threadCarriesDraft([[{ type: 'workout_plan', plan: PLAN.plan }]], DRAFT)).toBe(false);
    // A card left by a draft the coach since discarded never hides the new one.
    expect(threadCarriesDraft([[card('draft-old')]], DRAFT)).toBe(false);
  });

  it('is false when the only card shows an earlier save of the open draft', () => {
    // The coach saved into the same draft since (the family editor, carnet#1515):
    // the id stays, the save moved on, and that card's controls are hidden, so the
    // open draft must be drawn on its own or Publish is nowhere on screen.
    const saved = { ...DRAFT, updated_at: '2026-10-16T15:30:00Z' };
    expect(threadCarriesDraft([[card(DRAFT.draft_id)]], saved)).toBe(false);
    expect(threadCarriesDraft([[card(DRAFT.draft_id)], [card(DRAFT.draft_id, saved.updated_at)]], saved)).toBe(true);
  });

  it('reads a Map of blocks keyed by message as the threads hold them', () => {
    const blocks = new Map([['m1', [card(DRAFT.draft_id)]]]);
    expect(threadCarriesDraft(blocks.values(), DRAFT)).toBe(true);
  });
});
