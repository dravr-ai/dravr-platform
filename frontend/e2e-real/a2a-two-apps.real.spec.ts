// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: one athlete connects two apps through the authorization flow; an A2A task belongs to the app that opened it
// ABOUTME: Also covers the allowance: a tool call over A2A and one over /mcp are counted together

import { randomUUID } from 'node:crypto';
import { test, expect, request as apiRequest, type APIRequestContext } from '@playwright/test';
import { connectApp, registerApp } from './connected-app';
import { PIERRE_URL, withDatabase } from './passkey-fixture';
import { retireAccounts, setPlan, signedInAccount, type Account } from './signed-in-browser';

/** The specification's codes for a task the caller has none of, and for one that has already ended. */
const TASK_NOT_FOUND = -32001;
const UNSUPPORTED_OPERATION = -32004;

/** A read that needs no connected provider. */
const TOOL = 'get_connection_status';

interface RpcAnswer {
  result?: Record<string, unknown>;
  error?: { code: number; message: string; data?: { reason?: string }[] };
}

const accounts: Account[] = [];
/** The apps' own connection: no browser cookie rides with a bearer. */
let apps: APIRequestContext;

test.beforeAll(async () => {
  apps = await apiRequest.newContext({ baseURL: PIERRE_URL });
});

test.afterAll(async () => {
  await apps?.dispose();
  await retireAccounts(accounts, 'two connected apps spec');
});

async function athlete(displayName: string): Promise<Account> {
  const made = await signedInAccount(displayName);
  accounts.push(made);
  return made;
}

function a2a(token: string, method: string, params: object) {
  return apps.post('/a2a/jsonrpc', {
    headers: { Authorization: `Bearer ${token}`, 'A2A-Version': '1.0' },
    data: { jsonrpc: '2.0', id: 1, method, params },
  });
}

async function call(token: string, method: string, params: object): Promise<RpcAnswer> {
  const answered = await a2a(token, method, params);
  // Only an accepted bearer reaches a method: a refused one would read as a refusal of the task.
  expect(answered.status(), `${method}: ${await answered.text()}`).not.toBe(401);
  return (await answered.json()) as RpcAnswer;
}

function toolMessage(): object {
  return {
    message: {
      messageId: randomUUID(),
      role: 'ROLE_USER',
      parts: [{ data: { tool_name: TOOL, parameters: {} } }],
    },
  };
}

async function openTask(token: string): Promise<string> {
  const sent = await call(token, 'SendMessage', toolMessage());
  const task = sent.result?.task as { id: string } | undefined;
  expect(task?.id, `the app opened a task: ${JSON.stringify(sent)}`).toBeTruthy();
  return (task as { id: string }).id;
}

async function taskIds(token: string): Promise<string[]> {
  const listed = await call(token, 'ListTasks', {});
  expect(listed.error, 'the app lists its own tasks').toBeUndefined();
  return (listed.result?.tasks as { id: string }[]).map((task) => task.id);
}

test('an A2A task is reached by the app that opened it, and by no other app of the athlete', async () => {
  test.setTimeout(90_000);
  const owner = await athlete('E2E Two Apps');
  const [appX, appY] = [
    await connectApp(owner.browser, apps, await registerApp(apps, 'E2E App X'), 'a2a'),
    await connectApp(owner.browser, apps, await registerApp(apps, 'E2E App Y'), 'a2a'),
  ];
  const taskX = await openTask(appX);
  // App Y is a working app: it opens and lists a task of its own.
  const taskY = await openTask(appY);

  // Reading and listing.
  expect((await call(appX, 'GetTask', { id: taskX })).result, 'app X reads its task').toMatchObject({ id: taskX });
  expect((await call(appY, 'GetTask', { id: taskX })).error?.code).toBe(TASK_NOT_FOUND);
  expect(await taskIds(appX)).toEqual([taskX]);
  expect(await taskIds(appY)).toEqual([taskY]);

  // Subscribing. The task has ended, so its own app is told that; the other
  // app is answered as for a task that does not exist.
  expect((await call(appX, 'SubscribeToTask', { id: taskX })).error?.code).toBe(UNSUPPORTED_OPERATION);
  expect((await call(appY, 'SubscribeToTask', { id: taskX })).error?.code).toBe(TASK_NOT_FOUND);

  // Setting where updates are pushed.
  const target = { taskId: taskX, config: { url: 'https://example.com/hook' } };
  expect((await call(appY, 'CreateTaskPushNotificationConfig', target)).error?.code).toBe(TASK_NOT_FOUND);
  const stored = await call(appX, 'CreateTaskPushNotificationConfig', target);
  expect(stored.error, 'app X sets a push target on its task').toBeUndefined();
  const held = await call(appX, 'ListTaskPushNotificationConfigs', { taskId: taskX });
  expect(held.result?.configs, 'the one target is app X’s').toHaveLength(1);
  expect((await call(appY, 'ListTaskPushNotificationConfigs', { taskId: taskX })).error?.code).toBe(TASK_NOT_FOUND);
});

/** The athlete's tool calls counted today. */
function countedCalls(userId: string): number {
  return withDatabase((db) => {
    const row = db
      .prepare(
        `SELECT COALESCE(SUM(value), 0) AS calls FROM usage_counters
         WHERE user_id = ? AND counter_key = 'daily_tool_calls'`,
      )
      .get(userId) as unknown as { calls: number };
    return Number(row.calls);
  });
}

test('a tool call over A2A and one over /mcp spend the same allowance', async () => {
  test.setTimeout(90_000);
  const owner = await athlete('E2E One Allowance');
  const admin = await apiRequest.newContext({ baseURL: PIERRE_URL });
  await setPlan(admin, owner, 'starter');
  await admin.dispose();
  const clientId = await registerApp(apps, 'E2E Allowance App');
  const a2aToken = await connectApp(owner.browser, apps, clientId, 'a2a');
  const mcpToken = await connectApp(owner.browser, apps, clientId, 'mcp');
  const overMcp = async (): Promise<RpcAnswer> => {
    const answered = await apps.post('/mcp', {
      headers: { Authorization: `Bearer ${mcpToken}`, Accept: 'application/json, text/event-stream' },
      data: { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: TOOL, arguments: {} } },
    });
    const body = await answered.text();
    expect(answered.status(), `/mcp: ${body}`).toBe(200);
    // The answer is one JSON document, or one event of a stream.
    const event = /^data: ?(\{.*)$/m.exec(body);
    return JSON.parse(event ? event[1] : body) as RpcAnswer;
  };

  // With allowance left, both doors serve and each call counts once.
  const served = await overMcp();
  expect(served.error, `/mcp serves the call: ${JSON.stringify(served)}`).toBeUndefined();
  expect(served.result?.isError, `/mcp serves the call: ${JSON.stringify(served)}`).not.toBe(true);
  await expect.poll(() => countedCalls(owner.userId)).toBe(1);
  await openTask(a2aToken);
  await expect.poll(() => countedCalls(owner.userId)).toBe(2);

  // The day's counter moved past any plan's cap: both doors read it.
  withDatabase((db) => {
    db.prepare(`UPDATE usage_counters SET value = 1000000 WHERE user_id = ? AND counter_key = 'daily_tool_calls'`).run(
      owner.userId,
    );
  });
  // A tool's refusal is its result over MCP, never a protocol error.
  const spent = await overMcp();
  expect(spent.result?.isError, `/mcp refuses the call: ${JSON.stringify(spent)}`).toBe(true);
  const refused = await a2a(a2aToken, 'SendMessage', toolMessage());
  expect(refused.status(), await refused.text()).toBe(429);
  expect(refused.headers()['retry-after']).toBeTruthy();
  expect(((await refused.json()) as RpcAnswer).error?.data?.[0]?.reason).toBe('RATE_LIMIT_EXCEEDED');
  expect(await taskIds(a2aToken), 'the refused call opened no task').toHaveLength(1);
});
