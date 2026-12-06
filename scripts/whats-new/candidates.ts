#!/usr/bin/env bun
// ABOUTME: Lists user-facing commits on origin/main since a watermark, as JSON for the What's New drafting skill
// ABOUTME: The watermark lives outside the repo and only moves with --advance (carnet#2018)

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export interface FeaturePhase {
  name: string;
  surface: string;
  review_by?: string;
}

export interface HeldHint {
  name: string;
  surface: string;
  review_by?: string;
}

export interface Commit {
  sha: string;
  subject: string;
  body: string;
  files: string[];
  held_hint?: HeldHint;
}

/** Conventional types and scopes that never reach a user. */
const SKIPPED_TYPES = new Set(["ci", "chore", "test", "tests", "docs", "build", "style", "refactor"]);
const SKIPPED_SCOPES = new Set(["ci", "deps", "deps-dev", "test", "tests", "docs", "build", "chore", "satellite", "satellites"]);
const CONVENTIONAL = /^(\w+)(?:\(([^)]*)\))?(!)?:\s/;
const DEP_BUMP = /^bump\b|^(?:\w+)\(deps[\w-]*\)|^(?:bump|update|upgrade)\b.*\bdependenc|\bfrom v?\d[\w.-]* to v?\d/i;

/** Whether a commit subject is user-facing: not a skipped type or scope, and not a dependency bump. */
export function isUserFacing(subject: string): boolean {
  if (/^(Merge|Revert)\b/.test(subject)) return false;
  if (DEP_BUMP.test(subject)) return false;
  const m = CONVENTIONAL.exec(subject);
  if (!m) return true;
  const type = m[1].toLowerCase();
  const scope = m[2]?.toLowerCase();
  if (SKIPPED_TYPES.has(type)) return false;
  return !(scope && SKIPPED_SCOPES.has(scope));
}

/** Parse feature-phases.yaml: `  - name:` starts an entry, `    key: value` lines fill it. */
export function parseFeaturePhases(text: string): FeaturePhase[] {
  const phases: FeaturePhase[] = [];
  let cur: Partial<FeaturePhase> | null = null;
  const flush = () => {
    if (cur?.name && cur.surface) phases.push(cur as FeaturePhase);
  };
  for (const line of text.split("\n")) {
    const start = /^\s*-\s+name:\s*(.+?)\s*$/.exec(line);
    if (start) {
      flush();
      cur = { name: start[1] };
      continue;
    }
    const kv = /^\s{2,}(surface|review_by):\s*(.*?)\s*$/.exec(line);
    if (kv && cur) cur[kv[1] as "surface" | "review_by"] = kv[2];
  }
  flush();
  return phases;
}

/** The feature-phases entry whose `surface:` a changed file is, or sits under; `undefined` if none. */
export function heldHint(files: string[], phases: FeaturePhase[]): HeldHint | undefined {
  for (const phase of phases) {
    const surface = phase.surface.replace(/\/+$/, "");
    if (files.some((f) => f === surface || f.startsWith(`${surface}/`))) {
      return { name: phase.name, surface: phase.surface, ...(phase.review_by ? { review_by: phase.review_by } : {}) };
    }
  }
  return undefined;
}

const RS = "\x1e";
const US = "\x1f";
const GS = "\x1d";
/** `git log` format: record, sha, subject, body, end of message (then `--name-only` files). */
export const LOG_FORMAT = `${RS}%H${US}%s${US}%b${GS}`;

export function parseLog(raw: string): Omit<Commit, "held_hint">[] {
  return raw
    .split(RS)
    .filter((r) => r.trim() !== "")
    .map((record) => {
      const [head, filesPart = ""] = record.split(GS);
      const [sha, subject = "", body = ""] = head.split(US);
      return {
        sha: sha.trim(),
        subject: subject.trim(),
        body: body.trim(),
        files: filesPart.split("\n").map((f) => f.trim()).filter(Boolean),
      };
    });
}

export function watermarkPath(home = homedir()): string {
  return join(home, ".local", "state", "dravr", "whats-new", "watermark");
}

export function readWatermark(path = watermarkPath()): string | null {
  if (!existsSync(path)) return null;
  const sha = readFileSync(path, "utf8").trim();
  return sha === "" ? null : sha;
}

export function writeWatermark(sha: string, path = watermarkPath()): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${sha}\n`);
}

/** Keep the user-facing commits and attach held hints. Order is preserved (newest first). */
export function selectCandidates(commits: Omit<Commit, "held_hint">[], phases: FeaturePhase[]): Commit[] {
  return commits
    .filter((c) => isUserFacing(c.subject))
    .map((c) => {
      const hint = heldHint(c.files, phases);
      return hint ? { ...c, held_hint: hint } : c;
    });
}

async function git(args: string[]): Promise<string> {
  const proc = Bun.spawn(["git", ...args], { stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  if (code !== 0) throw new Error(`git ${args.join(" ")} failed: ${err.trim()}`);
  return out;
}

async function main(argv: string[]): Promise<void> {
  let since: string | null = null;
  let advance = false;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--since") since = argv[++i] ?? null;
    else if (argv[i] === "--advance") advance = true;
    else throw new Error(`unknown argument ${argv[i]}. Usage: candidates.ts [--since <sha>] [--advance]`);
  }
  since ??= readWatermark();
  const range = since ? [`${since}..origin/main`] : ["--since=7.days", "origin/main"];
  if (!since) console.error("no watermark: listing the last 7 days of origin/main (pass --since <sha> to choose)");
  const raw = await git(["log", "--no-merges", `--format=${LOG_FORMAT}`, "--name-only", ...range]);
  const root = (await git(["rev-parse", "--show-toplevel"])).trim();
  const phasesFile = join(root, "feature-phases.yaml");
  // Without the ledger no change could be flagged held, and a dark feature would read as shipped.
  if (!existsSync(phasesFile)) throw new Error(`${phasesFile} is missing: no change could be flagged held`);
  const phases = parseFeaturePhases(readFileSync(phasesFile, "utf8"));
  const commits = selectCandidates(parseLog(raw), phases);
  console.log(JSON.stringify({ since, commits }, null, 2));
  if (advance && commits.length > 0) {
    writeWatermark(commits[0].sha);
    console.error(`watermark moved to ${commits[0].sha.slice(0, 9)}`);
  }
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  });
}
