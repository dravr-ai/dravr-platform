#!/usr/bin/env bun
// ABOUTME: Re-syncs every What's New reader's Resend contact through POST /admin/whats-new/contacts/sync
// ABOUTME: The repair after contact syncs Resend refused, or once the email configuration is first set (carnet#2017)

import { type Auth, resolveAuth } from "./publish";

/** What the server's repair did, one count per outcome. */
export interface ContactRepair {
  subscribed: number;
  removed: number;
  not_held: number;
  orphans_removed: number;
  failed: number;
}

export async function syncContacts(auth: Auth, fetchImpl: typeof fetch = fetch): Promise<ContactRepair> {
  const url = `${auth.server.replace(/\/+$/, "")}/admin/whats-new/contacts/sync`;
  const res = await fetchImpl(url, { method: "POST", headers: { authorization: `Bearer ${auth.token}` } });
  const text = await res.text();
  if (!res.ok) {
    let message = text.slice(0, 500);
    try {
      const j = JSON.parse(text) as { message?: string; error?: string };
      message = j.message ?? j.error ?? message;
    } catch {
      /* body is not JSON */
    }
    throw new Error(`the server answered ${res.status}: ${message}`);
  }
  return JSON.parse(text) as ContactRepair;
}

/** Run the repair and print its counts; exit 1 when a sync failed (the server logged each with its user id). */
export async function run(deps: { fetchImpl?: typeof fetch; auth?: Auth; log?: (s: string) => void } = {}): Promise<number> {
  const log = deps.log ?? console.log;
  const auth = deps.auth ?? resolveAuth();
  const repair = await syncContacts(auth, deps.fetchImpl);
  log(`contacts synced on ${auth.server}: ${repair.subscribed} subscribed, ${repair.removed} removed, ${repair.not_held} not held, ${repair.orphans_removed} without an account removed, ${repair.failed} failed`);
  return repair.failed > 0 ? 1 : 0;
}

if (import.meta.main) {
  run()
    .then((code) => process.exit(code))
    .catch((e) => {
      console.error(e instanceof Error ? e.message : String(e));
      process.exit(1);
    });
}
