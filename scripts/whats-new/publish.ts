#!/usr/bin/env bun
// ABOUTME: Publishes an approved What's New post note from the vault to POST /admin/whats-new/posts
// ABOUTME: Dry run first; only --yes publishes, then the post and entry notes are rewritten (carnet#2018)

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { asList, asString, parseNote, quoted, setKeys } from "./frontmatter";

export const DEFAULT_VAULT = "/Users/ptremblay/projects/dravr-vault";
/** pierre-cli has no built-in server: its cached login names one. This is the fallback with a token in the environment. */

/** Mirror of `WHATS_NEW_CTA_DESTINATIONS` in pierre-core's whats_new model. */
export const CTA_DESTINATIONS = [
  "home", "plan", "chat", "discover", "profile", "physiology", "connections", "gear",
  "coaching", "messaging", "notifications", "memory", "privacy", "about", "account",
];

const LOCALES = ["fr", "en"] as const;
type Locale = (typeof LOCALES)[number];

export interface WireEntry {
  id: string;
  audience: string[];
  surface: string[];
  weight: string;
  title: string;
  body: string;
  cta?: { label: string; screen: string };
}

export interface WireLocale {
  subject: string;
  preview: string;
  notice: string;
  intro: string;
  signoff: string;
  entries: WireEntry[];
}

export interface PublishBody {
  kind: string;
  slug: string;
  week: string;
  content: Record<Locale, WireLocale>;
  notify_in_app: boolean;
  send_email: boolean;
  dry_run: boolean;
}

export interface LoadedEntry {
  path: string;
  name: string;
  data: ReturnType<typeof parseNote>["data"];
  body: string;
}

export interface LoadedPost {
  path: string;
  name: string;
  data: ReturnType<typeof parseNote>["data"];
  body: string;
  entries: LoadedEntry[];
}

/** `## FR` style sections of a note body, keyed by lowercase heading. */
export function sectionsOf(body: string, level: number): Record<string, string> {
  const mark = "#".repeat(level);
  const re = new RegExp(`^${mark}\\s+(.+?)\\s*$`);
  const out: Record<string, string> = {};
  let key: string | null = null;
  let buf: string[] = [];
  const flush = () => {
    if (key !== null) out[key] = buf.join("\n").trim();
  };
  for (const line of body.split("\n")) {
    const m = re.exec(line.replace(/\r$/, ""));
    if (m && !line.startsWith(`${mark}#`)) {
      flush();
      key = m[1].toLowerCase();
      buf = [];
    } else if (key !== null) {
      buf.push(line.replace(/\r$/, ""));
    }
  }
  flush();
  return out;
}

export function slugify(text: string): string {
  return text
    .normalize("NFD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
}

/** `[[Name|alias]]` / `[[Name#heading]]` -> `Name`. */
export function wikilinkTarget(link: string): string {
  const m = /^\s*\[\[([^\]|#]+)(?:[|#][^\]]*)?\]\]\s*$/.exec(link);
  if (!m) throw new Error(`not a [[wikilink]]: ${link}`);
  return m[1].trim();
}

function findNotes(dir: string, name: string): string[] {
  if (!existsSync(dir)) return [];
  const hits: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, ent.name);
    if (ent.isDirectory()) hits.push(...findNotes(p, name));
    else if (ent.name === `${name}.md`) hits.push(p);
  }
  return hits;
}

/** Load the post and its linked entries, collecting every refusal before throwing. */
export function loadPost(postPath: string, vault: string): LoadedPost {
  const problems: string[] = [];
  const raw = readFileSync(postPath, "utf8");
  const post = parseNote(raw);
  const name = basename(postPath, ".md");
  if (asString(post.data.type) !== "whats-new-post") problems.push(`${postPath} is not a type: whats-new-post note`);
  if (asString(post.data.approved_by).trim() === "") problems.push("approved_by is empty: a founder must approve the post before it is sent");
  const status = asString(post.data.status);
  if (status === "sent") problems.push("the post is already status: sent");
  if (status === "skipped") problems.push("the post is status: skipped");
  const links = asList(post.data.entries);
  if (links.length === 0) problems.push("entries: is empty");

  const entries: LoadedEntry[] = [];
  for (const link of links) {
    let target: string;
    try {
      target = wikilinkTarget(link);
    } catch (e) {
      problems.push((e as Error).message);
      continue;
    }
    const hits = findNotes(join(vault, "What's New", "Entries"), target);
    if (hits.length !== 1) {
      problems.push(hits.length === 0 ? `entry [[${target}]] not found under What's New/Entries` : `entry [[${target}]] is ambiguous: ${hits.length} notes`);
      continue;
    }
    const note = parseNote(readFileSync(hits[0], "utf8"));
    const entryStatus = asString(note.data.status);
    if (asString(note.data.type) !== "whats-new-entry") problems.push(`[[${target}]] is not a type: whats-new-entry note`);
    if (entryStatus === "held") problems.push(`[[${target}]] is held: a held entry is never announced`);
    else if (entryStatus !== "ready") problems.push(`[[${target}]] is status: ${entryStatus || "(none)"}, not ready`);
    entries.push({ path: hits[0], name: target, data: note.data, body: note.body });
  }
  if (problems.length > 0) throw new Error(`refusing to publish ${name}:\n- ${problems.join("\n- ")}`);
  return { path: postPath, name, data: post.data, body: post.body, entries };
}

/** The title line and body of an entry's `## FR` / `## EN` section. */
export function entryText(entry: LoadedEntry, locale: Locale): { title: string; body: string } {
  const section = sectionsOf(entry.body, 2)[locale];
  if (!section) throw new Error(`[[${entry.name}]] has no ## ${locale.toUpperCase()} section`);
  const lines = section.split("\n");
  const first = lines.findIndex((l) => l.trim() !== "");
  const title = lines[first].replace(/^[#\s*_]+|[\s*_]+$/g, "").trim();
  const body = lines.slice(first + 1).join("\n").trim();
  if (!title || !body) throw new Error(`[[${entry.name}]] ## ${locale.toUpperCase()} needs a title line and a body`);
  return { title, body };
}

function wireEntry(entry: LoadedEntry, locale: Locale): WireEntry {
  const { title, body } = entryText(entry, locale);
  const wire: WireEntry = {
    id: slugify(entry.name),
    audience: asList(entry.data.audience),
    surface: asList(entry.data.surface),
    weight: asString(entry.data.weight) || "normal",
    title,
    body,
  };
  const screen = asString(entry.data.cta_screen);
  if (screen) {
    if (!CTA_DESTINATIONS.includes(screen)) throw new Error(`[[${entry.name}]] cta_screen ${screen} is not one of ${CTA_DESTINATIONS.join(", ")}`);
    const label = asString(entry.data[`cta_label_${locale}`]);
    if (!label) throw new Error(`[[${entry.name}]] has cta_screen but no cta_label_${locale}`);
    wire.cta = { label, screen };
  }
  return wire;
}

/** The slug the server stores: the ISO week for a weekly, the slugified file name for a launch. */
export function postSlug(post: LoadedPost): string {
  return asString(post.data.kind) === "launch" ? slugify(post.name) : asString(post.data.week);
}

export function buildBody(post: LoadedPost, opts: { notify: boolean; email: boolean; dryRun: boolean }): PublishBody {
  const sections = sectionsOf(post.body, 2);
  const content = {} as Record<Locale, WireLocale>;
  for (const locale of LOCALES) {
    const block = sections[locale];
    if (block === undefined) throw new Error(`the post has no ## ${locale.toUpperCase()} section`);
    const parts = sectionsOf(block, 3);
    const need = (k: string) => {
      const v = parts[k];
      if (!v) throw new Error(`the post's ## ${locale.toUpperCase()} section lacks a non-empty ### ${k[0].toUpperCase()}${k.slice(1)}`);
      return v;
    };
    content[locale] = {
      subject: need("subject"),
      preview: need("preview"),
      notice: need("notice"),
      intro: need("intro"),
      signoff: need("signoff"),
      entries: post.entries.map((e) => wireEntry(e, locale)),
    };
  }
  const kind = asString(post.data.kind);
  if (kind !== "weekly" && kind !== "launch") throw new Error(`kind must be weekly or launch, got ${kind || "(none)"}`);
  return {
    kind,
    slug: postSlug(post),
    week: asString(post.data.week),
    content,
    notify_in_app: opts.notify,
    send_email: opts.email,
    dry_run: opts.dryRun,
  };
}

export interface Auth {
  server: string;
  token: string;
}

interface Cached {
  server: string;
  access_token: string;
  expires_at?: number;
}

function sameServer(a: string, b: string): boolean {
  return a.replace(/\/+$/, "") === b.replace(/\/+$/, "");
}

/**
 * Find the admin login the way pierre-cli does. A token in `PIERRE_ADMIN_TOKEN` (or
 * `PIERRE_TOKEN`) wins, with the server from `PIERRE_SERVER_URL` / `PIERRE_SERVER`, else the
 * cached login's, else the dev server. Otherwise the cached `~/.pierre/credentials.json` is used,
 * and only for the server that issued it.
 */
export function resolveAuth(env: Record<string, string | undefined> = process.env, home = homedir(), nowEpoch = Math.floor(Date.now() / 1000)): Auth {
  const envToken = env.PIERRE_ADMIN_TOKEN || env.PIERRE_TOKEN;
  const envServer = env.PIERRE_SERVER_URL || env.PIERRE_SERVER;
  const file = join(home, ".pierre", "credentials.json");
  let cached: Cached | null = null;
  if (existsSync(file)) {
    try {
      cached = JSON.parse(readFileSync(file, "utf8")) as Cached;
    } catch {
      throw new Error(`the login cache ${file} is corrupt: run \`pierre-cli auth login --server <url>\``);
    }
  }
  if (envToken) {
    const server = envServer || cached?.server;
    if (!server) throw new Error("PIERRE_ADMIN_TOKEN needs PIERRE_SERVER_URL (or a cached pierre-cli login): the publish step never guesses a server");
    return { server, token: envToken };
  }
  if (!cached?.access_token) throw new Error("not logged in: run `pierre-cli auth login --server <url>`, or set PIERRE_ADMIN_TOKEN and PIERRE_SERVER_URL");
  if (cached.expires_at !== undefined && cached.expires_at <= nowEpoch) throw new Error("the cached login has expired: run `pierre-cli auth login` again");
  if (envServer && !sameServer(envServer, cached.server)) {
    throw new Error(`the cached login is for ${cached.server}, not ${envServer}: set PIERRE_ADMIN_TOKEN for ${envServer}`);
  }
  return { server: cached.server, token: cached.access_token };
}

export interface Outcome {
  post_id: string | null;
  notified: number;
  skipped: number;
  email: unknown;
}

export async function callServer(auth: Auth, body: PublishBody, fetchImpl: typeof fetch = fetch): Promise<Outcome> {
  const url = `${auth.server.replace(/\/+$/, "")}/admin/whats-new/posts`;
  const res = await fetchImpl(url, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Bearer ${auth.token}` },
    body: JSON.stringify(body),
  });
  const text = await res.text();
  if (!res.ok) {
    let message = text.slice(0, 500);
    try {
      const j = JSON.parse(text) as { message?: string; error?: string };
      message = j.message ?? j.error ?? message;
    } catch {
      /* body is not JSON */
    }
    const hint = res.status === 409 ? " (that slug is already published)" : "";
    throw new Error(`the server answered ${res.status}${hint}: ${message}`);
  }
  return JSON.parse(text) as Outcome;
}

/** Rewrite the post and its entries after a real publish. Returns the paths written. */
export function writeBack(post: LoadedPost, postId: string, sentAt: string): string[] {
  const written: string[] = [];
  const rewrite = (path: string, values: Record<string, string>) => {
    writeFileSync(path, setKeys(readFileSync(path, "utf8"), values));
    written.push(path);
  };
  rewrite(post.path, { status: "sent", sent_at: quoted(sentAt), post_id: quoted(postId) });
  for (const entry of post.entries) rewrite(entry.path, { status: "published", post: quoted(`[[${post.name}]]`) });
  return written;
}

export interface Options {
  postPath: string;
  vault: string;
  yes: boolean;
  notify: boolean;
  email: boolean;
}

export async function run(opts: Options, deps: { fetchImpl?: typeof fetch; auth?: Auth; now?: () => Date; log?: (s: string) => void } = {}): Promise<number> {
  const log = deps.log ?? console.log;
  const post = loadPost(opts.postPath, opts.vault);
  const auth = deps.auth ?? resolveAuth();
  const base = { notify: opts.notify, email: opts.email };
  const dry = await callServer(auth, buildBody(post, { ...base, dryRun: true }), deps.fetchImpl);
  log(`dry run against ${auth.server}: slug ${postSlug(post)}, ${post.entries.length} entries, notified ${dry.notified}, skipped ${dry.skipped}`);
  if (!opts.yes) {
    log("nothing published: re-run with --yes to publish");
    return 0;
  }
  const real = await callServer(auth, buildBody(post, { ...base, dryRun: false }), deps.fetchImpl);
  if (!real.post_id) throw new Error("the server stored no post: answered post_id null");
  const sentAt = (deps.now ?? (() => new Date()))().toISOString();
  const written = writeBack(post, real.post_id, sentAt);
  log(`published post ${real.post_id}: notified ${real.notified}, skipped ${real.skipped}`);
  log(`rewrote ${written.length} notes. Commit the vault with:`);
  log(`  ${join(opts.vault, ".claude/skills/obsidian-writer/vault-sync.sh")} push -m "whats-new: ${postSlug(post)} sent" ${written.map((p) => JSON.stringify(p.replace(`${opts.vault}/`, ""))).join(" ")}`);
  return 0;
}

export function parseArgs(argv: string[]): Options {
  const opts: Options = { postPath: "", vault: DEFAULT_VAULT, yes: false, notify: false, email: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--yes") opts.yes = true;
    else if (a === "--notify") opts.notify = true;
    else if (a === "--email") opts.email = true;
    else if (a === "--vault") opts.vault = argv[++i] ?? "";
    else if (a.startsWith("--")) throw new Error(`unknown argument ${a}`);
    else if (!opts.postPath) opts.postPath = a;
    else throw new Error("one post path only");
  }
  if (!opts.postPath) throw new Error("Usage: publish.ts <path-to-post.md> [--vault <path>] [--yes] [--notify] [--email]");
  return opts;
}

if (import.meta.main) {
  run(parseArgs(process.argv.slice(2)))
    .then((code) => process.exit(code))
    .catch((e) => {
      console.error(e instanceof Error ? e.message : String(e));
      process.exit(1);
    });
}
