// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: a group's room follows its membership, for an owner, a member who stays and one who leaves or is removed
// ABOUTME: The former member's thread stays their own: what they write there and what the room says no longer meet

import { randomUUID } from 'node:crypto';
import { test, expect, request as apiRequest } from '@playwright/test';
import { PIERRE_URL } from './passkey-fixture';
import { retireAccounts, setPlan, signedInAccount, type Account } from './signed-in-browser';

// The lane's server has no model to answer with, and none is needed: a message
// is stored in its author's thread and copied to the room before the turn asks
// for a reply. So a send's status is not read here; where the message landed is.

interface TranscriptEntry {
  id: string;
  withheld: boolean;
  author_user_id: string | null;
  content: string | null;
}

/** An account in the group, with its own thread there. */
interface Seat {
  account: Account;
  threadId: string;
}

const accounts: Account[] = [];

test.afterAll(async () => {
  await retireAccounts(accounts, 'group membership spec');
});

async function account(displayName: string): Promise<Account> {
  const made = await signedInAccount(displayName);
  accounts.push(made);
  return made;
}

/** Open `member`'s own thread in the group. */
async function openThread(member: Account, groupId: string): Promise<Seat> {
  const created = await member.browser.post('/api/chat/conversations', {
    headers: member.bearer,
    data: { title: 'Room', group_id: groupId, model: 'e2e-model' },
  });
  expect(created.status(), `thread: ${await created.text()}`).toBe(201);
  return { account: member, threadId: ((await created.json()) as { id: string }).id };
}

/** Join the group on the owner's invite, consent to sharing, and open a thread there. */
async function join(owner: Account, member: Account, groupId: string): Promise<Seat> {
  const invited = await owner.browser.post(`/api/groups/${groupId}/invites`, { headers: owner.bearer, data: {} });
  expect(invited.ok(), `invite: ${invited.status()} ${await invited.text()}`).toBeTruthy();
  const { code } = (await invited.json()) as { code: string };

  const held = await member.browser.put('/api/user/group-invite', { headers: member.bearer, data: { code } });
  expect(held.ok(), `hold the invite: ${held.status()} ${await held.text()}`).toBeTruthy();
  const joined = await member.browser.post('/api/chat/groups/join', { headers: member.bearer });
  expect(joined.ok(), `join: ${joined.status()} ${await joined.text()}`).toBeTruthy();
  expect((await joined.json()) as object).toMatchObject({ outcome: 'joined', group_id: groupId });

  await consent(member, groupId);
  return openThread(member, groupId);
}

async function consent(member: Account, groupId: string): Promise<void> {
  const consented = await member.browser.put(`/api/groups/${groupId}/members/me/consent`, {
    headers: member.bearer,
    data: { consent: true },
  });
  expect(consented.ok(), `consent: ${consented.status()} ${await consented.text()}`).toBeTruthy();
}

/** What `seat`'s own thread holds. */
async function threadWords(seat: Seat): Promise<string[]> {
  const read = await seat.account.browser.get(`/api/chat/conversations/${seat.threadId}/messages`, {
    headers: seat.account.bearer,
  });
  expect(read.ok(), `own thread: ${read.status()}`).toBeTruthy();
  return ((await read.json()) as { messages: { content: string }[] }).messages.map((message) => message.content);
}

/** Send `words` from `seat`'s thread, and check they are stored there. */
async function say(seat: Seat, words: string): Promise<void> {
  const sent = await seat.account.browser.post(`/api/chat/conversations/${seat.threadId}/messages`, {
    headers: seat.account.bearer,
    data: { content: words },
  });
  expect(await threadWords(seat), `the message is in its author's thread (send: ${sent.status()})`).toContain(words);
}

async function room(reader: Account, groupId: string): Promise<TranscriptEntry[]> {
  const read = await reader.browser.get(`/api/chat/groups/${groupId}/transcript`, {
    headers: reader.bearer,
    params: { limit: 100 },
  });
  expect(read.ok(), `room of a current member: ${read.status()} ${await read.text()}`).toBeTruthy();
  return ((await read.json()) as { entries: TranscriptEntry[] }).entries;
}

async function roomWords(reader: Account, groupId: string): Promise<(string | null)[]> {
  return (await room(reader, groupId)).map((entry) => entry.content);
}

const DEPARTURES = [
  {
    name: 'leaves',
    depart: (_owner: Account, member: Account, groupId: string) =>
      member.browser.post(`/api/groups/${groupId}/leave`, { headers: member.bearer }),
  },
  {
    name: 'is removed by the owner',
    depart: (owner: Account, member: Account, groupId: string) =>
      owner.browser.delete(`/api/groups/${groupId}/members/${member.userId}`, { headers: owner.bearer }),
  },
];

for (const { name, depart } of DEPARTURES) {
  test(`a member who ${name} and the group's room no longer reach each other`, async () => {
    test.setTimeout(120_000);
    const owner = await account('E2E Group Owner');
    const staying = await account('E2E Staying Member');
    const departing = await account('E2E Departing Member');
    const admin = await apiRequest.newContext({ baseURL: PIERRE_URL });
    // The entry plan seats two.
    await setPlan(admin, owner, 'enterprise');
    await admin.dispose();

    const listed = await owner.browser.get('/api/agents', { headers: owner.bearer });
    expect(listed.ok(), `agents: ${listed.status()}`).toBeTruthy();
    const agent = ((await listed.json()) as { agents: { id: string; is_system: boolean }[] }).agents.find(
      (candidate) => candidate.is_system,
    );
    expect(agent, 'the seeded catalogue offers an agent').toBeDefined();
    const created = await owner.browser.post('/api/groups', {
      headers: owner.bearer,
      data: { name: `E2E Room ${randomUUID().slice(0, 8)}`, agent_id: agent?.id },
    });
    expect(created.status(), `group: ${await created.text()}`).toBe(201);
    const { id: groupId } = (await created.json()) as { id: string };
    await consent(owner, groupId);

    const ownerSeat = await openThread(owner, groupId);
    const stayingSeat = await join(owner, staying, groupId);
    const departingSeat = await join(owner, departing, groupId);

    // While all three are members, each one's words reach the others.
    const before = `Easy spin before ${randomUUID()}`;
    await say(departingSeat, before);
    await expect.poll(() => roomWords(staying, groupId)).toContain(before);
    const ownerBefore = `Long run plan ${randomUUID()}`;
    await say(ownerSeat, ownerBefore);
    await expect.poll(() => roomWords(departing, groupId)).toContain(ownerBefore);
    const statsBefore = await departing.browser.get(`/api/groups/${groupId}/stats`, { headers: departing.bearer });
    expect(statsBefore.status(), 'a member reads the group stats').toBe(200);

    const departed = await depart(owner, departing, groupId);
    expect(departed.ok(), `departure: ${departed.status()} ${await departed.text()}`).toBeTruthy();

    // Nothing new about the others comes back to the former member.
    const ownerAfter = `Tempo plan ${randomUUID()}`;
    await say(ownerSeat, ownerAfter);
    await expect.poll(() => roomWords(staying, groupId)).toContain(ownerAfter);
    for (const path of [`/api/chat/groups/${groupId}/transcript`, `/api/groups/${groupId}/stats`]) {
      const refused = await departing.browser.get(path, { headers: departing.bearer });
      expect([403, 404], `${path} after the departure: ${refused.status()}`).toContain(refused.status());
      expect(await refused.text()).not.toContain(ownerAfter);
    }
    const seen = new Set((await room(staying, groupId)).map((entry) => entry.id));

    // The old thread still takes the former member's words, and keeps them.
    await say(departingSeat, `Swim on my own ${randomUUID()}`);
    expect((await threadWords(departingSeat)).join('\n')).not.toContain(ownerAfter);

    // The member who stays writes last: once those words are in the room,
    // whatever was copied before them is too. Only that member is behind the
    // new entries; one withheld from the reader names no author and fails too.
    const last = `Rest day ${randomUUID()}`;
    await say(stayingSeat, last);
    await expect.poll(() => roomWords(staying, groupId)).toContain(last);
    const authors = (await room(staying, groupId))
      .filter((entry) => !seen.has(entry.id))
      .map((entry) => entry.author_user_id);
    expect(new Set(authors)).toEqual(new Set([staying.userId]));
  });
}
