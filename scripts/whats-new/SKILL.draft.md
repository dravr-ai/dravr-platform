---
name: whats-new
description: Draft What's New entries from the week's user-facing commits and assemble the Friday post in the team vault. Use when asked to collect what shipped, write product-update entries, draft or send the weekly What's New post, or when carnet#2018 comes up. Never publishes without a founder's approval.
---

# What's New

Turns what shipped on `origin/main` into entry notes in the vault (`What's New/`), then into one
weekly post. The vault contract is `../dravr-vault/What's New/README.md`: read it first, and
`vault-sync.sh pull` before reading or writing the vault.

## 1. Collect candidates

```bash
bun scripts/whats-new/candidates.ts            # since the watermark (~/.local/state/dravr/whats-new/watermark)
bun scripts/whats-new/candidates.ts --since <sha>
```

It prints `{since, commits:[{sha, subject, body, files, held_hint?}]}`, newest first, after
dropping ci/chore/test/docs/build/style/refactor and dependency bumps. A `held_hint` names the
`feature-phases.yaml` entry whose `surface:` the commit touches: treat that change as `held`
unless the entry's flag is on in prod.

Run `git fetch origin` first. Add `--advance` only after every candidate has an entry, a `dropped`
decision, or a `held` note. The watermark never moves by itself.

## 2. Write one entry per user-facing change

Read the commit body and the diff; group commits that make one change a user can notice. Skip
what no user can see (internals, admin-only tooling, test harnesses): no entry at all.

File: `What's New/Entries/YYYY-MM/YYYY-MM-DD <short title>.md`, dated by when it shipped.
Frontmatter exactly as the README gives it (`type: whats-new-entry`, `status`, `audience`,
`surface`, `weight`, `shipped`, `commits`, `flag`, `carnet`, `updated`). Optional call to action:
`cta_screen: plan` plus `cta_label_fr` and `cta_label_en`; the screen is one of home, plan, chat,
discover, profile, physiology, connections, gear, coaching, messaging, notifications, memory,
privacy, about, account.

Body: `## FR` first, then `## EN`. Each is a title line, a blank line, then one or two sentences
as the row will read in the email.

- **French register:** *tu*, never *vous*. Write the French first, then the English; do not
  translate word for word.
- **Vocabulary (ADR-026):** "agent" is the AI (FR: « agent IA », then « agent »); "coach" is
  always a person (FR: « entraîneur »). Never call the AI a coach.
- **Framing (`Methodology/`):** load ratios such as ACWR are descriptive magnitudes, never
  injury risk. Form is a share of the athlete's own CTL, never absolute TSB.
- **Write only what ships.** Say what the user can do today on every surface listed. No roadmap
  promises, no commit hashes or internal names in the text.
- **Status:** start at `draft`. Move to `ready` only after checking it is live in production for
  the whole `audience` and `surface`, and its `flag:` (if any) is on in prod in
  `feature-phases.yaml`. A change behind an off flag is `held` and is never announced. `dropped`
  if not worth telling.
- Weight: at most one `headline` per post; fixes are `fix`.

## 3. Friday: assemble the weekly post

1. Collect the week's `ready` entries (`Entries/` where `status: ready` and `post` is empty).
2. **Fewer than 2 ready entries: send nothing.** Write the week's post note with
   `status: skipped` and stop. If a launch post already covers the week, skip the weekly.
3. Otherwise create `What's New/Posts/YYYY/YYYY-Www.md` with the layout in the README's post
   section: frontmatter (`type: whats-new-post`, `kind: weekly`, `week`, `status: draft`,
   `entries:` as `"[[entry basename]]"` wikilinks in reading order, headline first,
   `approved_by: ""`), then per locale `## FR` / `## EN` holding `### Subject`, `### Preview`,
   `### Notice`, `### Intro` (the two-line founders' opener) and `### Signoff`. Same *tu*
   register, vocabulary and framing rules as the entries.
4. Hand the post to a founder. Do not fill `approved_by`; only a founder does, and only after
   reading it. Set `status: approved` only with them.

## 4. Publish (only once `approved_by` is set)

```bash
bun scripts/whats-new/publish.ts "<vault>/What's New/Posts/2026/2026-W50.md"        # dry run
bun scripts/whats-new/publish.ts "<vault>/What's New/Posts/2026/2026-W50.md" --yes  # real
```

The script refuses without `approved_by`, on a `held` entry, or on any entry not `ready`. Auth is
the cached `pierre-cli auth login` (`~/.pierre/credentials.json`), or `PIERRE_ADMIN_TOKEN` with
`PIERRE_SERVER_URL`. The post's `channels:` decides what goes out: `in-app` sends the notice,
`email` the Resend broadcasts (one per segment). The dry run already checks the email: it renders
both locales and answers 400 naming any email setting the server lacks. After `--yes`
it rewrites the post (`status: sent`, `sent_at`, `post_id`, and `broadcast_ids` when email went out)
and its entries (`status: published`, `post:`) and prints the `vault-sync.sh push` command: run it. Never print or log the token.

## 5. Repair the email contacts

```bash
bun scripts/whats-new/sync-contacts.ts
```

Re-syncs every reader's Resend contact with their stored choice (same auth as publish). Run it
once after the email configuration is first set, and whenever the server logged a contact that
was not synced. It prints the counts and exits 1 when any sync failed.

## Never

- Publish, or set `approved_by`, without a founder saying so in this session.
- Announce a `held` entry, or write one in French *vous* or English-only.
- Move the watermark before the candidates are all dealt with.
