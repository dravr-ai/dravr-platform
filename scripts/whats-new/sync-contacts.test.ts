// ABOUTME: Tests for the What's New contact repair script: the request it makes, its counts and its refusals
// ABOUTME: Run with `bun test scripts/whats-new`; fetch is mocked, nothing leaves the machine

import { describe, expect, test } from "bun:test";
import { run, syncContacts } from "./sync-contacts";

const auth = { server: "https://example.test/", token: "secret-token" };
const repair = { subscribed: 3, removed: 1, not_held: 2, orphans_removed: 4, failed: 0 };

describe("contact repair", () => {
  test("posts with a bearer to /admin/whats-new/contacts/sync and returns the counts", async () => {
    const seen: { url: string; init: RequestInit }[] = [];
    const f = (async (url: string, init: RequestInit) => {
      seen.push({ url, init });
      return new Response(JSON.stringify(repair));
    }) as unknown as typeof fetch;
    expect(await syncContacts(auth, f)).toEqual(repair);
    expect(seen[0].url).toBe("https://example.test/admin/whats-new/contacts/sync");
    expect(seen[0].init.method).toBe("POST");
    expect((seen[0].init.headers as Record<string, string>).authorization).toBe("Bearer secret-token");
  });

  test("a refusal names the status and the server's message, never the token", async () => {
    const f = (async () =>
      new Response(JSON.stringify({ message: "What's New email is not configured on this server" }), { status: 400 })) as unknown as typeof fetch;
    const err = await syncContacts(auth, f).catch((e: Error) => e);
    expect((err as Error).message).toMatch(/400.*not configured/);
    expect((err as Error).message).not.toContain("secret-token");
  });

  test("a failed sync makes the run exit 1 and prints every count", async () => {
    const lines: string[] = [];
    const reply = (body: unknown) => (async () => new Response(JSON.stringify(body))) as unknown as typeof fetch;
    expect(await run({ auth, fetchImpl: reply(repair), log: (s) => lines.push(s) })).toBe(0);
    expect(await run({ auth, fetchImpl: reply({ ...repair, failed: 1 }), log: (s) => lines.push(s) })).toBe(1);
    expect(lines[0]).toContain("3 subscribed, 1 removed, 2 not held, 4 without an account removed, 0 failed");
  });
});
