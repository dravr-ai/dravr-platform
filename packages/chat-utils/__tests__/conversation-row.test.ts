// ABOUTME: Unit tests for the unified conversation-list row model both clients render
// ABOUTME: Pins kind precedence, initials, the avatar hash, preview prefixes, timestamp buckets, sort and search

import { describe, it, expect } from 'vitest';
import type { Conversation } from '@pierre/shared-types';
import {
  AVATAR_SLOT_HUES,
  AVATAR_SLOTS,
  avatarSlot,
  buildConversationRow,
  CONVERSATION_ROW_LABEL_KEYS,
  conversationRowLabels,
  deriveKind,
  filterRows,
  formatListTimestamp,
  initialsFor,
  listsConversation,
  previewFor,
  scopeOfKind,
  sortRowsByActivity,
} from '../src/conversation-row';

/** The words the row cannot spell itself, as the English client resolves them. */
const LABELS = { locale: 'en-US', you: 'You', coach: 'Coach', untitled: 'Untitled chat' };

function conversation(overrides: Partial<Conversation> = {}): Conversation {
  return {
    id: 'conv-1',
    title: 'Marathon plan',
    agent_id: null,
    group_id: null,
    channel_type: 'web',
    message_count: 4,
    created_at: '2026-08-20T10:00:00Z',
    updated_at: '2026-08-26T10:00:00Z',
    ...overrides,
  };
}

/** A fixed "now": Thursday 2026-08-27 at 15:00, in the test runner's own zone. */
const NOW = new Date(2026, 7, 27, 15, 0, 0);

function localIso(year: number, month: number, day: number, hour = 9, minute = 50): string {
  return new Date(year, month - 1, day, hour, minute, 0).toISOString();
}

describe('deriveKind', () => {
  it('ranks group over channel over coach over plain', () => {
    expect(
      deriveKind(conversation({ group_id: 'g1', channel_type: 'telegram', agent_id: 'c1' })),
    ).toBe('group');
    expect(deriveKind(conversation({ channel_type: 'telegram', agent_id: 'c1' }))).toBe('channel');
    expect(deriveKind(conversation({ agent_id: 'c1' }))).toBe('coach');
    expect(deriveKind(conversation())).toBe('plain');
  });

  it("ranks a coach's plan thread under a group and over channel and coach", () => {
    // A plan thread runs on its group's agent, so it carries an agent id; it
    // is still about the athlete before it is about that agent.
    expect(deriveKind(conversation({ subject_user_id: 'user-alice', agent_id: 'c1' }))).toBe('subject');
    expect(
      deriveKind(conversation({ subject_user_id: 'user-alice', agent_id: 'c1', channel_type: 'telegram' })),
    ).toBe('subject');
    expect(deriveKind(conversation({ group_id: 'g1', subject_user_id: 'user-alice' }))).toBe('group');
    expect(deriveKind(conversation({ subject_user_id: null, agent_id: 'c1' }))).toBe('coach');
  });

  it('reads the channel from the column alone; the title names no channel', () => {
    expect(deriveKind(conversation({ title: 'Telegram', channel_type: 'web' }))).toBe('plain');
    expect(deriveKind(conversation({ title: 'Trail Coach', channel_type: 'whatsapp' }))).toBe(
      'channel',
    );
  });
});

describe('scopeOfKind', () => {
  it('puts a room in Groups and every one-to-one thread on Home, whatever its channel or agent', () => {
    expect(scopeOfKind(deriveKind(conversation({ group_id: 'g1', agent_id: 'c1' })))).toBe('groups');
    expect(scopeOfKind(deriveKind(conversation({ channel_type: 'telegram' })))).toBe('personal');
    expect(scopeOfKind(deriveKind(conversation({ agent_id: 'c1' })))).toBe('personal');
    expect(scopeOfKind(deriveKind(conversation()))).toBe('personal');
  });

  it("lists a coach's plan thread under Groups, beside the group it is scoped to", () => {
    expect(scopeOfKind('subject')).toBe('groups');
    expect(
      scopeOfKind(deriveKind(conversation({ subject_user_id: 'user-alice', subject_group_id: 'g1', agent_id: 'c1' }))),
    ).toBe('groups');
  });
});

describe('listsConversation', () => {
  it("draws no row for the athlete's own plan thread, which only the Plan tab opens", () => {
    // Bound to the personal agent, it derives as a Home thread: the list rule is what keeps it out.
    const planThread = conversation({ agent_id: 'c1', plan_thread: true });
    expect(scopeOfKind(deriveKind(planThread))).toBe('personal');
    expect(listsConversation(planThread)).toBe(false);
  });

  it('draws every other thread, the personal one and the server rows that never say', () => {
    expect(listsConversation(conversation({ agent_id: 'c1', personal: true, plan_thread: false }))).toBe(true);
    expect(listsConversation(conversation({ group_id: 'g1' }))).toBe(true);
    expect(listsConversation(conversation({ subject_user_id: 'user-alice', subject_group_id: 'g1' }))).toBe(true);
    expect(listsConversation(conversation())).toBe(true);
  });
});

describe('initialsFor', () => {
  it('takes the first letter of the first two words, upper-cased', () => {
    expect(initialsFor('marathon plan')).toBe('MP');
    expect(initialsFor('Sunday long run')).toBe('SL');
  });

  it('yields one letter for a single word and skips opening punctuation', () => {
    expect(initialsFor('Tempo')).toBe('T');
    expect(initialsFor('«Plan» "B"')).toBe('PB');
    expect(initialsFor('@tempo-coach')).toBe('T');
  });

  it('skips a word of dashes or punctuation alone, so a group name gets no dash for an initial', () => {
    expect(initialsFor('Tri — longue distance')).toBe('TL');
    expect(initialsFor('Club – Montréal')).toBe('CM');
    expect(initialsFor('Run - 10K')).toBe('R1');
    expect(initialsFor('Base · Build')).toBe('BB');
    expect(initialsFor('… Tempo')).toBe('T');
    expect(initialsFor('— · —')).toBe('?');
  });

  it('yields ? when there is nothing to take a letter from', () => {
    expect(initialsFor('')).toBe('?');
    expect(initialsFor('   ')).toBe('?');
  });
});

describe('avatarSlot', () => {
  it('is deterministic and stays inside the palette', () => {
    const ids = Array.from({ length: 200 }, (_, i) => `conv-${i}`);
    const slots = ids.map((id) => avatarSlot({ id, agent_id: null, group_id: null }));
    expect(slots).toEqual(ids.map((id) => avatarSlot({ id, agent_id: null, group_id: null })));
    expect(slots.every((slot) => Number.isInteger(slot) && slot >= 0 && slot < AVATAR_SLOTS)).toBe(
      true,
    );
    // Two hundred ids over six colours must actually spread; a hash that
    // collapsed onto one slot would pass a range check and still be useless.
    expect(new Set(slots).size).toBe(AVATAR_SLOTS);
  });

  it('keys on the group, then the coach, then the conversation', () => {
    const byGroup = avatarSlot({ id: 'a', agent_id: 'coach-x', group_id: 'group-z' });
    expect(byGroup).toBe(avatarSlot({ id: 'b', agent_id: 'coach-y', group_id: 'group-z' }));

    const byCoach = avatarSlot({ id: 'a', agent_id: 'coach-x', group_id: null });
    expect(byCoach).toBe(avatarSlot({ id: 'b', agent_id: 'coach-x', group_id: null }));

    expect(avatarSlot({ id: 'a', agent_id: null, group_id: null })).toBe(
      avatarSlot({ id: 'a', agent_id: null, group_id: null }),
    );
  });

  it("keys a plan thread on its athlete, the key that athlete's member row hashes", () => {
    // Group info draws a member with `{ id: user_id }`; the plan thread about
    // them lands on the same colour, whichever agent it runs on.
    const memberRow = avatarSlot({ id: 'user-alice', agent_id: null, group_id: null });
    expect(
      avatarSlot({ id: 'conv-1', agent_id: 'coach-x', group_id: null, subject_user_id: 'user-alice' }),
    ).toBe(memberRow);
  });

  it('names the six hues in the one order both clients bind to', () => {
    // Both clients follow this list silently, so a reorder here is a change
    // to every avatar on every device and must be a deliberate edit of this
    // literal, never a side effect of touching one client's palette.
    expect(AVATAR_SLOT_HUES).toEqual([
      'primary',
      'activity',
      'nutrition',
      'recovery',
      'mobility',
      'tertiary',
    ]);
    expect(AVATAR_SLOTS).toBe(AVATAR_SLOT_HUES.length);
    expect(new Set(AVATAR_SLOT_HUES).size).toBe(AVATAR_SLOTS);
  });

  it('lands fixed keys on fixed hues, so a client that hashes or keys differently is caught', () => {
    // Concrete values from the FNV-1a hash over the precedence key. The three
    // rows share an id and land on three different hues, so a client that
    // keyed on the id alone, or on the coach under a group, cannot pass by
    // coincidence: each precedence step changes the answer.
    const byId = avatarSlot({ id: 'conv-1', agent_id: null, group_id: null });
    expect(byId).toBe(1);
    expect(AVATAR_SLOT_HUES[byId]).toBe('activity');

    const byCoach = avatarSlot({ id: 'conv-1', agent_id: 'coach-x', group_id: null });
    expect(byCoach).toBe(4);
    expect(AVATAR_SLOT_HUES[byCoach]).toBe('mobility');

    const byGroup = avatarSlot({ id: 'conv-1', agent_id: 'coach-x', group_id: 'group-2' });
    expect(byGroup).toBe(5);
    expect(AVATAR_SLOT_HUES[byGroup]).toBe('tertiary');
  });
});

describe('previewFor', () => {
  const assistant = { preview: 'Ease off this week.', role: 'assistant' as const, created_at: '2026-08-26T10:00:00Z' };
  const user = { preview: 'How was my week?', role: 'user' as const, created_at: '2026-08-26T10:00:00Z' };

  it('prefixes the athlete\'s own rows with You: on every kind of row', () => {
    expect(previewFor(conversation({ last_message: user }), LABELS)).toBe('You: How was my week?');
    expect(previewFor(conversation({ group_id: 'g1', agent_title: 'Phil', last_message: user }), LABELS)).toBe(
      'You: How was my week?',
    );
  });

  it('names the coach only in a group row', () => {
    expect(
      previewFor(conversation({ group_id: 'g1', agent_title: 'Marathon Coach', last_message: assistant }), LABELS),
    ).toBe('Marathon Coach: Ease off this week.');
    expect(previewFor(conversation({ agent_id: 'c1', agent_title: 'Marathon Coach', last_message: assistant }), LABELS)).toBe(
      'Ease off this week.',
    );
    expect(previewFor(conversation({ channel_type: 'telegram', last_message: assistant }), LABELS)).toBe(
      'Ease off this week.',
    );
  });

  it('falls to "Coach" in a group whose coach no longer exists', () => {
    expect(previewFor(conversation({ group_id: 'g1', agent_title: null, last_message: assistant }), LABELS)).toBe(
      'Coach: Ease off this week.',
    );
  });

  it('is empty for a thread with no message yet', () => {
    expect(previewFor(conversation(), LABELS)).toBe('');
    expect(previewFor(conversation({ last_message: null }), LABELS)).toBe('');
  });
});

describe('formatListTimestamp', () => {
  it('shows the clock time for today', () => {
    expect(formatListTimestamp(localIso(2026, 8, 27, 9, 50), 'en-US', NOW)).toBe('09:50');
    expect(formatListTimestamp(localIso(2026, 8, 27, 0, 5), 'en-US', NOW)).toBe('00:05');
  });

  it('shows the weekday inside the last week', () => {
    expect(formatListTimestamp(localIso(2026, 8, 26), 'en-US', NOW)).toBe('Wed');
    expect(formatListTimestamp(localIso(2026, 8, 24), 'en-US', NOW)).toBe('Mon');
    expect(formatListTimestamp(localIso(2026, 8, 21), 'en-US', NOW)).toBe('Fri');
  });

  it('shows the date from seven days back, with the year once it is another year', () => {
    expect(formatListTimestamp(localIso(2026, 8, 20), 'en-US', NOW)).toBe('Aug 20');
    expect(formatListTimestamp(localIso(2026, 1, 3), 'en-US', NOW)).toBe('Jan 3');
    expect(formatListTimestamp(localIso(2025, 12, 31), 'en-US', NOW)).toBe('Dec 31, 2025');
  });

  it('is empty for a stamp that does not parse', () => {
    expect(formatListTimestamp('not a date', 'en-US', NOW)).toBe('');
  });
});

describe('buildConversationRow', () => {
  it('assembles every field a row draws', () => {
    const row = buildConversationRow(
      conversation({
        id: 'conv-9',
        title: 'Harricana 80',
        group_id: 'group-1',
        group_name: 'Harricana crew',
        agent_id: 'coach-1',
        agent_handle: 'trail-coach',
        agent_title: 'Trail Coach',
        unread_count: 3,
        last_message: {
          preview: 'Long run Sunday, 28 km.',
          role: 'assistant',
          created_at: localIso(2026, 8, 27, 9, 50),
        },
      }),
      LABELS,
      NOW,
    );

    expect(row).toEqual({
      id: 'conv-9',
      kind: 'group',
      title: 'Harricana 80',
      agentHandle: 'trail-coach',
      agentTitle: 'Trail Coach',
      groupName: 'Harricana crew',
      groupId: 'group-1',
      subjectName: null,
      channel: null,
      initials: 'H8',
      avatarSlot: avatarSlot({ id: 'conv-9', agent_id: 'coach-1', group_id: 'group-1' }),
      preview: 'Trail Coach: Long run Sunday, 28 km.',
      timestamp: '09:50',
      unreadCount: 3,
      lastActivityAt: localIso(2026, 8, 27, 9, 50),
      listedAt: localIso(2026, 8, 27, 9, 50),
      archived: false,
    });
  });

  it('names an untitled thread and stamps it from updated_at when it has no message', () => {
    const row = buildConversationRow(
      conversation({ title: null, updated_at: localIso(2026, 8, 24, 8, 0) }),
      LABELS,
      NOW,
    );
    expect(row.title).toBe(LABELS.untitled);
    expect(row.initials).toBe('UC');
    expect(row.preview).toBe('');
    expect(row.timestamp).toBe('Mon');
    expect(row.lastActivityAt).toBe(localIso(2026, 8, 24, 8, 0));
    expect(row.unreadCount).toBe(0);
  });

  it('marks a thread archived only when the server stamped archived_at', () => {
    expect(
      buildConversationRow(conversation({ archived_at: localIso(2026, 8, 26, 7, 0) }), LABELS, NOW).archived,
    ).toBe(true);
    expect(buildConversationRow(conversation({ archived_at: null }), LABELS, NOW).archived).toBe(false);
    expect(buildConversationRow(conversation({}), LABELS, NOW).archived).toBe(false);
  });

  it('badges a messaging-origin thread from its channel_type', () => {
    const row = buildConversationRow(conversation({ channel_type: 'telegram' }), LABELS, NOW);
    expect(row.kind).toBe('channel');
    expect(row.channel).toEqual({ channel: 'telegram', label: 'Telegram' });
  });

  it('prints the stored title as-is and its initials, whatever the thread is with', () => {
    // The server names a thread after its room or its agent; the row derives
    // nothing. A Telegram DM titled with its agent reads the agent.
    const dm = buildConversationRow(
      conversation({
        title: 'Ultra-Endurance Cycling Workout Builder',
        channel_type: 'telegram',
        agent_id: 'coach-1',
        agent_handle: 'ultra-cycling-workout-builder',
        agent_title: 'Ultra-Endurance Cycling Workout Builder',
      }),
      LABELS,
      NOW,
    );
    expect(dm.title).toBe('Ultra-Endurance Cycling Workout Builder');
    expect(dm.initials).toBe('UC');
    // A Telegram room titled with the room's name reads the room.
    const room = buildConversationRow(
      conversation({ title: 'Vélo dimanche', group_id: 'g1', group_name: 'Vélo dimanche', channel_type: 'telegram' }),
      LABELS,
      NOW,
    );
    expect(room.title).toBe('Vélo dimanche');
    expect(room.initials).toBe('VD');
  });

  it('drops the handle when the title already names the agent, and keeps it otherwise', () => {
    const named = buildConversationRow(
      conversation({ title: 'Trail Coach', agent_id: 'coach-1', agent_handle: 'trail', agent_title: 'Trail Coach' }),
      LABELS,
      NOW,
    );
    expect(named.agentHandle).toBeNull();
    expect(named.agentTitle).toBe('Trail Coach');

    const renamed = buildConversationRow(
      conversation({ title: 'Bloc hivernal', agent_id: 'coach-1', agent_handle: 'trail', agent_title: 'Trail Coach' }),
      LABELS,
      NOW,
    );
    expect(renamed.agentHandle).toBe('trail');

    // A room keeps its agent's handle: the agent is a participant of it, not
    // the thing the row is named after.
    const room = buildConversationRow(
      conversation({ title: 'Harricana', group_id: 'g1', group_name: 'Harricana', agent_id: 'coach-1', agent_handle: 'trail', agent_title: 'Trail Coach' }),
      LABELS,
      NOW,
    );
    expect(room.agentHandle).toBe('trail');
  });

  it("names the athlete on a plan thread whose title does not, and never the group's agent", () => {
    const planThread = {
      subject_user_id: 'user-alice',
      subject_group_id: 'g1',
      subject_display_name: 'Alice Runner',
      agent_id: 'coach-1',
      agent_handle: 'trail',
      agent_title: 'Trail Coach',
    };
    const byAgent = buildConversationRow(conversation({ ...planThread, title: 'Trail Coach' }), LABELS, NOW);
    expect(byAgent.kind).toBe('subject');
    expect(byAgent.subjectName).toBe('Alice Runner');
    // Every plan thread of one group runs on the same agent; its handle
    // would print the same word on each of them.
    expect(byAgent.agentHandle).toBeNull();

    const byAthlete = buildConversationRow(conversation({ ...planThread, title: 'Alice Runner' }), LABELS, NOW);
    expect(byAthlete.subjectName).toBeNull();

    // Any other row names no athlete, whatever it carries.
    expect(buildConversationRow(conversation({ subject_display_name: 'Alice' }), LABELS, NOW).subjectName).toBeNull();
  });
});

describe('sortRowsByActivity', () => {
  it('orders newest activity first, by the last message or else updated_at', () => {
    const quiet = buildConversationRow(
      conversation({ id: 'quiet', updated_at: '2026-08-25T10:00:00Z' }),
      LABELS,
      NOW,
    );
    const busy = buildConversationRow(
      conversation({
        id: 'busy',
        updated_at: '2026-08-20T10:00:00Z',
        last_message: { preview: 'hi', role: 'user', created_at: '2026-08-27T10:00:00Z' },
      }),
      LABELS,
      NOW,
    );
    const middle = buildConversationRow(
      conversation({ id: 'middle', updated_at: '2026-08-26T10:00:00Z' }),
      LABELS,
      NOW,
    );

    const input = [quiet, busy, middle];
    expect(sortRowsByActivity(input).map((row) => row.id)).toEqual(['busy', 'middle', 'quiet']);
    // The caller's array is not reordered in place.
    expect(input.map((row) => row.id)).toEqual(['quiet', 'busy', 'middle']);
  });

  it('heads the list with a thread the coach just opened, by its updated_at like the server', () => {
    // Opening a coach's thread touches its updated_at and adds no message, so
    // its last message is older than another thread's while the server lists
    // it first (carnet#1364).
    const opened = buildConversationRow(
      conversation({
        id: 'opened',
        updated_at: '2026-08-27T12:00:00Z',
        last_message: { preview: 'plan', role: 'assistant', created_at: '2026-08-20T10:00:00Z' },
      }),
      LABELS,
      NOW,
    );
    const recent = buildConversationRow(
      conversation({
        id: 'recent',
        updated_at: '2026-08-27T10:00:00Z',
        last_message: { preview: 'hi', role: 'user', created_at: '2026-08-27T10:00:00Z' },
      }),
      LABELS,
      NOW,
    );

    expect(sortRowsByActivity([recent, opened]).map((row) => row.id)).toEqual(['opened', 'recent']);
    // The row still stamps the time of its last message, not of the open.
    expect(opened.lastActivityAt).toBe('2026-08-20T10:00:00Z');
  });
});

describe('filterRows', () => {
  const rows = [
    buildConversationRow(
      conversation({ id: 'a', title: 'Marathon plan', agent_id: 'c1', agent_handle: 'marathon-coach' }),
      LABELS,
      NOW,
    ),
    buildConversationRow(
      conversation({
        id: 'b',
        title: 'Tuesday',
        last_message: { preview: 'Deadlift form check', role: 'user', created_at: '2026-08-27T10:00:00Z' },
      }),
      LABELS,
      NOW,
    ),
    buildConversationRow(conversation({ id: 'c', title: 'Recovery week' }), LABELS, NOW),
  ];

  it('matches the title, the coach handle and the preview, case-insensitively', () => {
    expect(filterRows(rows, 'MARATHON').map((row) => row.id)).toEqual(['a']);
    expect(filterRows(rows, 'marathon-co').map((row) => row.id)).toEqual(['a']);
    expect(filterRows(rows, '@marathon').map((row) => row.id)).toEqual(['a']);
    expect(filterRows(rows, 'deadlift').map((row) => row.id)).toEqual(['b']);
    expect(filterRows(rows, 'kettlebell')).toEqual([]);
  });

  it('keeps every row for a blank query', () => {
    expect(filterRows(rows, '   ').map((row) => row.id)).toEqual(['a', 'b', 'c']);
  });

  it("finds a plan thread by its athlete's name", () => {
    const planRow = buildConversationRow(
      conversation({
        id: 'plan',
        title: 'Trail Coach',
        agent_id: 'c1',
        subject_user_id: 'user-alice',
        subject_display_name: 'Alice Runner',
      }),
      LABELS,
      NOW,
    );
    expect(filterRows([...rows, planRow], 'alice').map((row) => row.id)).toEqual(['plan']);
  });
});

describe('locale-aware formatting', () => {
  const NOW = new Date(2026, 7, 27, 16, 18); // Thu 27 Aug 2026 16:18 local

  it('spells the weekday and the month in the reader\'s language, on one 24-hour clock', () => {
    expect(formatListTimestamp(new Date(2026, 7, 26).toISOString(), 'fr', NOW)).toMatch(/^mer/);
    expect(formatListTimestamp(new Date(2026, 7, 20).toISOString(), 'fr', NOW)).toMatch(/^20 août/);
    expect(formatListTimestamp(new Date(2026, 7, 27, 9, 5).toISOString(), 'fr', NOW)).toBe('09:05');
  });

  it('spells You, Coach and the untitled fallback from the labels it is handed', () => {
    const fr = { locale: 'fr', you: 'Toi', coach: 'Coach', untitled: 'Discussion sans titre' };
    const mine = conversation({ last_message: { role: 'user', preview: 'Salut', created_at: NOW.toISOString() } });
    expect(previewFor(mine, fr)).toBe('Toi: Salut');
    expect(buildConversationRow(conversation({ title: '  ' }), fr, NOW).title).toBe('Discussion sans titre');
  });
});

describe('conversationRowLabels', () => {
  /**
   * Both clients wrote this resolution themselves — ten identical lines each,
   * comment included. The key set was already shared; which keys a row needs
   * is the other half of the rule, and it lives here now.
   */
  it("resolves every key a row needs through the caller's translator", () => {
    const seen: string[] = [];
    const t = (key: string) => {
      seen.push(key);
      return `<${key}>`;
    };

    const labels = conversationRowLabels(t, 'fr');

    expect(labels).toEqual({
      locale: 'fr',
      you: '<chat.previewYou>',
      coach: '<chat.previewAgent>',
      untitled: '<app.untitledChat>',
    });
    expect(seen.sort()).toEqual(Object.values(CONVERSATION_ROW_LABEL_KEYS).sort());
  });
});
