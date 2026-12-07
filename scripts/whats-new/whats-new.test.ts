// ABOUTME: Tests for the What's New collector and publish step: filter, YAML, parsing, content shape, refusals, rewrite, HTTP
// ABOUTME: Run with `bun test scripts/whats-new`; fixtures live in a temp dir, fetch is mocked

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { announcementFiles, heldHints, isUserFacing, LOG_FORMAT, parseFeaturePhases, parseLog, readWatermark, selectCandidates, writeWatermark } from "./candidates";
import { parseNote, setKeys } from "./frontmatter";
import { broadcastIds, buildBody, callServer, loadPost, resolveAuth, run, slugify, writeBack } from "./publish";

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "whats-new-"));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

describe("commit filter", () => {
  test("skips non-user-facing types and scopes", () => {
    for (const s of ["ci: x", "chore(release): x", "test: x", "docs(readme): x", "build: x", "style: x", "refactor(core): x", "fix(ci): heal lane", "feat(deps): x"]) {
      expect(isUserFacing(s)).toBe(false);
    }
  });
  test("skips dependency bumps and merges", () => {
    for (const s of ["Bump serde from 1.0.1 to 1.0.2", "chore(deps): bump axum", "Update dependencies", "Merge branch 'x'"]) {
      expect(isUserFacing(s)).toBe(false);
    }
  });
  test("keeps feat, fix and perf, conventional or not", () => {
    for (const s of ["feat(coach-home): a card", "fix: a bug", "perf(api): faster", "feat!: breaking", "Add a thing"]) {
      expect(isUserFacing(s)).toBe(true);
    }
  });
  test("parses git log records with files", () => {
    const raw = `${LOG_FORMAT.replaceAll("%H", "abc").replaceAll("%s", "feat: a").replaceAll("%b", "body line")}\n\nsrc/a.rs\nsrc/b.rs\n`;
    const [c] = parseLog(raw);
    expect(c).toEqual({ sha: "abc", subject: "feat: a", body: "body line", files: ["src/a.rs", "src/b.rs"] });
  });
});

describe("feature-phases", () => {
  const yaml = `features:
  - name: routines-about-athletes
    surface: crates/pierre-routines/src/flag.rs
    current: off, with: colons
    review_by: 2026-12-31
  - name: other
    surface: crates/x/
    current: y
    review_by: 2027-01-01
`;
  test("parses entries", () => {
    expect(parseFeaturePhases(yaml)).toEqual([
      { name: "routines-about-athletes", surface: "crates/pierre-routines/src/flag.rs", review_by: "2026-12-31" },
      { name: "other", surface: "crates/x/", review_by: "2027-01-01" },
    ]);
  });
  test("names every entry whose surface a file is or sits under", () => {
    const phases = parseFeaturePhases(yaml);
    const names = (files: string[]) => heldHints(files, phases).map((h) => h.name);
    expect(names(["crates/pierre-routines/src/flag.rs"])).toEqual(["routines-about-athletes"]);
    expect(names(["crates/x/src/lib.rs"])).toEqual(["other"]);
    expect(names(["crates/xy/lib.rs"])).toEqual([]);
    expect(names(["crates/x/src/lib.rs", "crates/pierre-routines/src/flag.rs"])).toEqual(["routines-about-athletes", "other"]);
  });
  test("names every entry that shares one surface, not only the first", () => {
    const shared = parseFeaturePhases(`features:
  - name: first-flag
    surface: crates/pierre-core/src/feature_flags.rs
  - name: second-flag
    surface: crates/pierre-core/src/feature_flags.rs
`);
    expect(heldHints(["crates/pierre-core/src/feature_flags.rs"], shared).map((h) => h.name)).toEqual(["first-flag", "second-flag"]);
  });
  test("selectCandidates attaches the hint only to user-facing commits", () => {
    const phases = parseFeaturePhases(yaml);
    const out = selectCandidates(
      [
        { sha: "1", subject: "feat: r", body: "", files: ["crates/x/a.rs"] },
        { sha: "2", subject: "chore: r", body: "", files: ["crates/x/a.rs"] },
      ],
      phases,
    );
    expect(out.map((c) => c.sha)).toEqual(["1"]);
    expect(out[0].held_hints?.map((h) => h.name)).toEqual(["other"]);
  });
  test("names the announcement sources a commit changed, never their tests or look-alikes", () => {
    const files = [
      "crates/pierre-cli/src/commands/announce.rs",
      "crates/pierre-server/src/routes/announcements.rs",
      "crates/pierre-server/src/services/workout_credit_announcement.rs",
      "crates/pierre-server/tests/it/workout_credit_announcement_test.rs",
      "crates/pierre-server/src/services/announcement_helpers.rs",
      "frontend/src/announcements.rs",
      "crates/pierre-core/src/models/platform_post.rs",
    ];
    expect(announcementFiles(files)).toEqual(files.slice(0, 3));
    expect(announcementFiles(["crates/x/src/lib.rs"])).toEqual([]);
  });
  test("selectCandidates attaches the announcement hint only when a source changed", () => {
    const out = selectCandidates(
      [
        { sha: "1", subject: "feat(calendar): credit", body: "", files: ["crates/pierre-cli/src/commands/announce.rs", "crates/y/src/a.rs"] },
        { sha: "2", subject: "feat: other", body: "", files: ["crates/y/src/a.rs"] },
      ],
      [],
    );
    expect(out[0].announcement_files).toEqual(["crates/pierre-cli/src/commands/announce.rs"]);
    expect(out[1]).toEqual({ sha: "2", subject: "feat: other", body: "", files: ["crates/y/src/a.rs"] });
  });
  test("the watermark round-trips and starts absent", () => {
    const p = join(dir, "state", "watermark");
    expect(readWatermark(p)).toBeNull();
    writeWatermark("deadbeef", p);
    expect(readWatermark(p)).toBe("deadbeef");
  });
});

describe("frontmatter", () => {
  const note = `---
type: whats-new-entry
status: ready   # checked
audience: [athlete, coach]
entries:
  - "[[a]]"
  - "[[b]]"
broadcast_ids: {}
post: ""
---
# Body
status: not frontmatter
`;
  test("parses scalars, inline lists, block lists and comments", () => {
    const { data, body } = parseNote(note);
    expect(data.status).toBe("ready");
    expect(data.audience).toEqual(["athlete", "coach"]);
    expect(data.entries).toEqual(["[[a]]", "[[b]]"]);
    expect(data.post).toBe("");
    expect(body).toContain("status: not frontmatter");
  });
  test("rewrite changes only the named keys, byte for byte elsewhere", () => {
    const out = setKeys(note, { status: "published", post: '"[[2026-W50]]"', sent_at: '"t"' });
    expect(out).toBe(note.replace("status: ready   # checked", "status: published").replace('post: ""', 'post: "[[2026-W50]]"').replace("---\n# Body", 'sent_at: "t"\n---\n# Body'));
  });
  test("rewrite replaces a block list whole", () => {
    expect(setKeys(note, { entries: "[]" })).toContain("entries: []\nbroadcast_ids: {}");
  });
});

function vaultFixture(opts: { approved?: string; entryStatus?: string } = {}) {
  const vault = join(dir, "vault");
  mkdirSync(join(vault, "What's New", "Entries", "2026-12"), { recursive: true });
  mkdirSync(join(vault, "What's New", "Posts", "2026"), { recursive: true });
  const entry = (name: string, extra: string, status = "ready") =>
    writeFileSync(
      join(vault, "What's New", "Entries", "2026-12", `${name}.md`),
      `---\ntype: whats-new-entry\ntitle: t\nstatus: ${status}\naudience: [athlete]\nsurface: [web, iphone]\nweight: ${extra}\nupdated: 2026-12-06\n---\n# T\n\n## FR\nTitre ${name}\n\nCorps FR ${name}.\n\n## EN\nTitle ${name}\n\nBody EN ${name}.\n`,
    );
  entry("2026-12-01 Alpha", "headline", opts.entryStatus ?? "ready");
  entry("2026-12-02 Beta", "normal");
  const postPath = join(vault, "What's New", "Posts", "2026", "2026-W49.md");
  const locale = (n: string) => `### Subject\nSubject ${n}\n\n### Preview\nPreview ${n}\n\n### Notice\nNotice ${n}\n\n### Intro\nIntro ${n}\n\n### Signoff\nSignoff ${n}\n`;
  writeFileSync(
    postPath,
    `---\ntype: whats-new-post\nkind: weekly\nweek: 2026-W49\nstatus: approved\nchannels: [email, in-app]\nentries: ["[[2026-12-01 Alpha]]", "[[2026-12-02 Beta|beta]]"]\napproved_by: ${opts.approved ?? "Phil"}\nbroadcast_ids: {}\nsent_at: ""\nupdated: 2026-12-06\n---\n\n## FR\n${locale("fr")}\n## EN\n${locale("en")}`,
  );
  return { vault, postPath };
}

describe("post and entry parsing, content JSON", () => {
  test("loads the linked entries in order and builds the per-locale shape", () => {
    const { vault, postPath } = vaultFixture();
    const post = loadPost(postPath, vault);
    expect(post.entries.map((e) => e.name)).toEqual(["2026-12-01 Alpha", "2026-12-02 Beta"]);
    const body = buildBody(post, { dryRun: true });
    expect(body).toMatchObject({ kind: "weekly", slug: "2026-W49", week: "2026-W49", notify_in_app: true, send_email: true, dry_run: true });
    expect(body.content.fr).toMatchObject({ subject: "Subject fr", preview: "Preview fr", notice: "Notice fr", intro: "Intro fr", signoff: "Signoff fr" });
    expect(body.content.en.entries[0]).toEqual({
      id: "2026-12-01-alpha",
      audience: ["athlete"],
      surface: ["web", "iphone"],
      weight: "headline",
      title: "Title 2026-12-01 Alpha",
      body: "Body EN 2026-12-01 Alpha.",
    });
    expect(body.content.fr.entries[1].title).toBe("Titre 2026-12-02 Beta");
  });
  test("a cta needs a label per locale; the server's dry run checks its screen", () => {
    const { vault, postPath } = vaultFixture();
    const entry = join(vault, "What's New", "Entries", "2026-12", "2026-12-02 Beta.md");
    writeFileSync(entry, setKeys(readFileSync(entry, "utf8"), { cta_screen: "plan", cta_label_fr: '"Voir"', cta_label_en: '"See"' }));
    const body = buildBody(loadPost(postPath, vault), { dryRun: true });
    expect(body.content.en.entries[1].cta).toEqual({ label: "See", screen: "plan" });
    writeFileSync(entry, setKeys(readFileSync(entry, "utf8"), { cta_label_en: '""' }));
    expect(() => buildBody(loadPost(postPath, vault), { dryRun: true })).toThrow(/no cta_label_en/);
  });
  test("slugify", () => {
    expect(slugify("2026-12-06 Launch Routines é")).toBe("2026-12-06-launch-routines-e");
  });
});

describe("refusals", () => {
  test("empty approved_by", () => {
    const { vault, postPath } = vaultFixture({ approved: '""' });
    expect(() => loadPost(postPath, vault)).toThrow(/approved_by is empty/);
  });
  test("a held entry", () => {
    const { vault, postPath } = vaultFixture({ entryStatus: "held" });
    expect(() => loadPost(postPath, vault)).toThrow(/is held/);
  });
  test("an entry that is not ready", () => {
    const { vault, postPath } = vaultFixture({ entryStatus: "draft" });
    expect(() => loadPost(postPath, vault)).toThrow(/status: draft, not ready/);
  });
  test("a missing entry", () => {
    const { vault, postPath } = vaultFixture();
    writeFileSync(postPath, readFileSync(postPath, "utf8").replace("[[2026-12-02 Beta|beta]]", "[[Nope]]"));
    expect(() => loadPost(postPath, vault)).toThrow(/\[\[Nope\]\] not found/);
  });
});

describe("HTTP call and write-back", () => {
  const auth = { server: "https://example.test/", token: "secret-token" };
  const reply = (status: number, body: unknown) => (async () => new Response(JSON.stringify(body), { status })) as unknown as typeof fetch;

  test("posts JSON with a bearer to /admin/whats-new/posts", async () => {
    const seen: { url: string; init: RequestInit }[] = [];
    const f = (async (url: string, init: RequestInit) => {
      seen.push({ url, init });
      return new Response(JSON.stringify({ post_id: null, notified: 0, skipped: 0, email: null }));
    }) as unknown as typeof fetch;
    const { vault, postPath } = vaultFixture();
    const out = await callServer(auth, buildBody(loadPost(postPath, vault), { dryRun: true }), f);
    expect(out.post_id).toBeNull();
    expect(seen[0].url).toBe("https://example.test/admin/whats-new/posts");
    expect((seen[0].init.headers as Record<string, string>).authorization).toBe("Bearer secret-token");
    expect(JSON.parse(seen[0].init.body as string).dry_run).toBe(true);
  });
  test("a 409 names the taken slug and never prints the token", async () => {
    const err = await callServer(auth, {} as never, reply(409, { message: "already exists" })).catch((e: Error) => e);
    expect((err as Error).message).toMatch(/409.*already published.*already exists/);
    expect((err as Error).message).not.toContain("secret-token");
  });
  test("dry run without --yes publishes nothing and rewrites nothing", async () => {
    const { vault, postPath } = vaultFixture();
    const before = readFileSync(postPath, "utf8");
    const calls: boolean[] = [];
    const f = (async (_u: string, init: RequestInit) => {
      calls.push(JSON.parse(init.body as string).dry_run);
      return new Response(JSON.stringify({ post_id: null, notified: 0, skipped: 0, email: null }));
    }) as unknown as typeof fetch;
    await run({ postPath, vault, yes: false }, { fetchImpl: f, auth, log: () => {} });
    expect(calls).toEqual([true]);
    expect(readFileSync(postPath, "utf8")).toBe(before);
  });
  test("--yes publishes then rewrites the post and entries, preserving other lines", async () => {
    const { vault, postPath } = vaultFixture();
    const entryPath = join(vault, "What's New", "Entries", "2026-12", "2026-12-01 Alpha.md");
    const before = readFileSync(postPath, "utf8");
    const calls: boolean[] = [];
    const f = (async (_u: string, init: RequestInit) => {
      const dry = JSON.parse(init.body as string).dry_run;
      calls.push(dry);
      return new Response(JSON.stringify({ post_id: dry ? null : "11111111-1111-1111-1111-111111111111", notified: 0, skipped: 0, email: null }));
    }) as unknown as typeof fetch;
    const lines: string[] = [];
    await run({ postPath, vault, yes: true }, { fetchImpl: f, auth, now: () => new Date("2026-12-04T15:00:00Z"), log: (s) => lines.push(s) });
    expect(calls).toEqual([true, false]);
    expect(readFileSync(postPath, "utf8")).toBe(
      before.replace("status: approved", "status: sent").replace('sent_at: ""', 'sent_at: "2026-12-04T15:00:00.000Z"').replace("---\n\n## FR", 'post_id: "11111111-1111-1111-1111-111111111111"\n---\n\n## FR'),
    );
    const entry = parseNote(readFileSync(entryPath, "utf8")).data;
    expect(entry.status).toBe("published");
    expect(entry.post).toBe("[[2026-W49]]");
    expect(entry.updated).toBe("2026-12-06");
    expect(lines.join("\n")).toContain("vault-sync.sh\" push");
    // The command runs this checkout's vault-sync.sh, aimed at the vault the notes are in.
    const command = lines.find((l) => l.includes("vault-sync.sh")) ?? "";
    expect(command).toContain(`VAULT_DIR=${JSON.stringify(vault)} `);
    expect(command).not.toContain(`${vault}/.claude`);
  });
  test("the post's channels decide the in-app notice and the email", () => {
    const { vault, postPath } = vaultFixture();
    const set = (channels: string) => writeFileSync(postPath, setKeys(readFileSync(postPath, "utf8"), { channels }));
    set("[in-app]");
    expect(buildBody(loadPost(postPath, vault), { dryRun: true })).toMatchObject({ notify_in_app: true, send_email: false });
    set("[email]");
    expect(buildBody(loadPost(postPath, vault), { dryRun: true })).toMatchObject({ notify_in_app: false, send_email: true });
    set("[email, telegram]");
    expect(() => buildBody(loadPost(postPath, vault), { dryRun: true })).toThrow(/telegram is not one of/);
    set("[]");
    expect(() => buildBody(loadPost(postPath, vault), { dryRun: true })).toThrow(/channels: is empty/);
  });
  test("a sent email writes its broadcast ids into the post; a dry run's null ids write nothing", async () => {
    expect(broadcastIds(null)).toBeNull();
    expect(broadcastIds({ broadcasts: [{ segment: "weekly-fr", id: null }] })).toBeNull();
    const { vault, postPath } = vaultFixture();
    const f = (async (_u: string, init: RequestInit) => {
      const dry = JSON.parse(init.body as string).dry_run;
      const broadcasts = ["weekly-fr", "weekly-en"].map((segment) => ({ segment, id: dry ? null : `b-${segment}` }));
      return new Response(JSON.stringify({ post_id: dry ? null : "p1", notified: 2, skipped: 0, email: { broadcasts } }));
    }) as unknown as typeof fetch;
    const lines: string[] = [];
    await run({ postPath, vault, yes: true }, { fetchImpl: f, auth, log: (s) => lines.push(s) });
    expect(readFileSync(postPath, "utf8")).toContain('broadcast_ids: {weekly-fr: "b-weekly-fr", weekly-en: "b-weekly-en"}');
    expect(lines.join("\n")).toContain("email would go to weekly-fr, weekly-en");
  });
  test("writeBack alone reports every path it wrote", () => {
    const { vault, postPath } = vaultFixture();
    expect(writeBack(loadPost(postPath, vault), "id", "t")).toHaveLength(3);
  });
});

describe("auth", () => {
  const home = () => {
    const h = mkdtempSync(join(dir, "home-"));
    mkdirSync(join(h, ".pierre"));
    return h;
  };
  test("an env token wins and takes the env server", () => {
    expect(resolveAuth({ PIERRE_ADMIN_TOKEN: "t", PIERRE_SERVER_URL: "https://s" }, home())).toEqual({ server: "https://s", token: "t" });
  });
  test("an env token with no server anywhere is refused, never guessed", () => {
    expect(() => resolveAuth({ PIERRE_ADMIN_TOKEN: "t" }, home())).toThrow(/never guesses a server/);
  });
  test("the cached login is used, and only for its own server", () => {
    const h = home();
    writeFileSync(join(h, ".pierre", "credentials.json"), JSON.stringify({ server: "https://a", access_token: "c" }));
    expect(resolveAuth({}, h)).toEqual({ server: "https://a", token: "c" });
    expect(() => resolveAuth({ PIERRE_SERVER_URL: "https://b" }, h)).toThrow(/cached login is for/);
  });
  test("an expired or missing login is refused", () => {
    const h = home();
    expect(() => resolveAuth({}, h)).toThrow(/not logged in/);
    writeFileSync(join(h, ".pierre", "credentials.json"), JSON.stringify({ server: "https://a", access_token: "c", expires_at: 5 }));
    expect(() => resolveAuth({}, h, 10)).toThrow(/expired/);
  });
});
