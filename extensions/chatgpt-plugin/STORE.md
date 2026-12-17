<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) 2026 dravr.ai -->
<!-- ABOUTME: The ChatGPT plugin package OpenAI's plugin directory takes as a ZIP, and what goes in its portal instead -->
<!-- ABOUTME: Kept beside the package so the listing and review cases never claim what mcp.dravr.ai does not do -->

# Store listing: Dravr ChatGPT plugin

OpenAI now calls ChatGPT apps "plugins" and takes a ZIP we build. This directory is that package, in
the Agent Plugins format: the listing, the review test cases, the MCP server and its OAuth settings,
an onboarding skill and the icons. Spec: OpenAI's "Deploy → Submission" page (ZIP layout,
`plugin.json` fields and limits, the `mcp.json` auth block, `test_cases`).

**Keep this file true.** A reviewer runs the test cases against the live server. Change the package
in the same commit as any change to a tool name in `tools_triggered`, to what an external caller can
read, or to the OAuth endpoints.

## Layout

| Path | Ships | What it is |
|---|---|---|
| `plugin.json` | yes, ZIP root | Package identity and `extensions["com.openai"]`: listing (`interface`), `review.test_cases` (5 positive, 3 negative) and `review.demo_recording_url` |
| `mcp.json` | yes | The one remote server `dravr`, `https://mcp.dravr.ai/mcp`, OAuth with `client.mode: "cimd"` |
| `skills/get-started/SKILL.md` | yes | Onboarding guide for the host model, worded as the server's own MCP instructions (dravr-contremaitre `prompts/system/mcp_server_instructions.md`) |
| `assets/` | yes | `logo.png` (`frontend/public/pwa-512.png`), `composerIcon.png` (`brand/mark-ink-512.png`), dark variants from `brand/mark-mint-512.png`, the pairing `DravrLogo.tsx` uses |
| `STORE.md`, `build.sh` | no | These notes and the build |

## Build

```bash
extensions/chatgpt-plugin/build.sh [out-dir]    # default: a new temp dir
zip -sf <printed zip path>                      # list what ships
```

`build.sh` validates both JSON files with `jq`, enforces the documented limits (name pattern,
displayName/shortDescription ≤ 30, longDescription ≤ 4000, ≤ 25 keywords, ≤ 20 capabilities of
≤ 120, ≤ 3 prompts of ≤ 128, HTTPS listing URLs, `#RRGGBB` colours, square 48–4096 px icons ≤ 5 MiB),
requires exactly 5 positive and 3 negative cases, checks every `tools_triggered` name against the
public MCP surface fixture (`crates/pierre-server/tests/fixtures/mcp_surface/tools_list_public_names.json`),
rejects `test_credentials`, `reviewer_instructions` and server `headers`, requires an HTTPS
`review.demo_recording_url`, requires `publication.countries` to list individual ISO 3166-1 two-letter
country codes (no `[]`, no duplicates, no region code such as `EU`, `GB` rather than `UK`, `GR` rather
than `EL`), then writes `dravr-chatgpt-plugin-<version>.zip` with `plugin.json` at its
root. Bump `version` for every new upload.

## Listing decisions

| Field | Value | Why |
|---|---|---|
| `category` | `Healthcare` | The portal accepts 13 values only ([submission errors](https://developers.openai.com/plugins/deploy/submission-errors), `plugin_category_unknown`), and there is no fitness one. Healthcare names the data Dravr reads (heart rate, sleep, recovery); the long description says it does not diagnose or treat. `Other` is the fallback if review objects. `build.sh` refuses any value outside the 13 |
| `brandColor` | `#255F4D` | Boreal `primary` light (`frontend/DESIGN.md`): **7.44:1** against white (needs ≥ 2:1) |
| `brandColorDark` | `#A3D0BE` | Boreal `primary` dark: **9.45:1** against `#212121` (needs ≥ 2:1) |
| `supportURL` | `https://dravr.ai/support` | Live since 2026-12-12 (dravr-ai/dravr-website#51) |
| `publication.countries` | `CA`, `US` and the 27 EU member states | JF, 2026-12-15: "America\|EU as a start", read as Canada and the United States plus the EU. OpenAI takes only individual uppercase country codes (no region value), and `[]` would lift every restriction. In October 2025 ChatGPT apps were not offered to users in the EEA, Switzerland or the UK, and no OpenAI page since says that changed: whether the portal accepts the EU codes today is unverified, so check it at the first upload. An MCP plugin must be submitted from an OpenAI project with **global** data residency, never an EU-resident one |
| Data sources in `longDescription` | intervals.icu, Wahoo, uploads | Provider terms keep Strava, Garmin, WHOOP and COROS data first-party (`pierre_core::ai_policy::first_party_only`), including items relayed through another service |
| `logoDark` / `composerIconDark` | mint mark on transparent | Reads only on a dark ground: check the portal preview |

Left out on purpose: `onboardingSkill` (the skill ships and is discovered from `skills/`; pointing
`onboardingSkill` at it would run it as an install-time setup flow, which is a product call),
`review.commerce` (Dravr sells nothing inside ChatGPT; declare it if the portal asks),
`publication.release_notes` and `translations`.

## OAuth endpoints

Taken verbatim from the live discovery document on 2026-12-11:
`curl https://mcp.dravr.ai/.well-known/oauth-authorization-server` publishes issuer
`https://app.dravr.ai`, `authorization_endpoint` `https://app.dravr.ai/oauth2/authorize`,
`token_endpoint` `https://app.dravr.ai/oauth2/token` and `client_id_metadata_document_supported: true`.
The protected-resource metadata (`/.well-known/oauth-protected-resource/mcp`) names resource
`https://mcp.dravr.ai/mcp` and authorization server `https://app.dravr.ai`. The issuer is the app
host, not `mcp.dravr.ai`. **Re-run that curl before every upload** and update `mcp.json` if it moved.

## Entered in the portal, never in the ZIP

- **Reviewer test credentials**: a dedicated Dravr account (email + password, login URL
  `https://app.dravr.ai`) that signs in with no MFA, email or SMS code, magic link or private
  network. JF, 2026-12-15: the account Anthropic's review used, `REVIEWER_TEST_EMAIL` /
  `REVIEWER_TEST_PASSWORD` in `.envrc`. It has no provider connected; its data is a synthetic
  12-week Apple Health export imported through the product, the athlete's own copy, so it is
  readable over MCP. The history must end the day before submission: delete and re-import it that
  day. CTL must still be above 20 on the day the reviewer runs case 3 (at or below that it reports
  too little history to judge form), and it falls about 2.4 % a day once the history ends: 40 at
  submission lasts about four weeks, 21 about two days. Re-import again if the review outlasts it.
  Keep the account and its data alive for later reviews.
- **The reviewer account is a plain athlete**: no group membership and no coach or admin role, and
  the same holds for the account that connects the server for the portal's MCP scan. The tool list
  widens by role (`get_group_member_*`, `get_roster_overview` for group members; coach tools
  beyond), which would contradict "only reads the signed-in athlete's data" and negative case 2.
- **Domain verification**: the portal issues a challenge token, served as plain text at
  `https://mcp.dravr.ai/.well-known/openai-apps-challenge` from the env var
  `OPENAI_APPS_CHALLENGE_TOKEN`.
- **Verified developer identity**: the listing's directory name comes from the verified identity
  selected in the dashboard, not from `developerName`.
- **Policy attestations**: confirmed in the Submit for review dialog.

## Test cases and demo video

`review.demo_recording_url` shows all eight cases, each in a new ChatGPT chat on the web with the
plugin and the reviewer account. The file is `public/video-files/chatgpt-plugin-demo.mp4`
in dravr-website: replace it there, under the same name, when the replies or the plugin change.
`build.sh` checks only the form of the URL: before every upload, run
`curl -fsSI https://dravr.ai/videos/chatgpt-plugin-demo.mp4` and expect 200 with
`content-type: video/mp4`.

OpenAI requires every case to be run on the reviewer account before submitting: all eight were run on
2026-12-16. Run a case again when a server change touches its tools. In case 2 the server's
instructions ask for `verify_claim`, but ChatGPT decides whether to call it.

To run or record them: chatgpt.com/plugins → custom MCP server → **Create as a plugin** → install →
`@Dravr` in a new chat. A Free account can do this on the web, although OpenAI's help center names
only Business and Enterprise/Edu. What cost time on 2026-12-15 and 16:

- After a server deploy, wait until Cloud Run sends 100 % of traffic to the new revision, then press
  **Refresh tools** on the plugin page: ChatGPT keeps the old tool list until then.
- A rule ChatGPT must follow goes in the first 512 characters of the server instructions, where
  OpenAI's plugin docs ask for the most important details: placed later, it was not followed.
- ChatGPT on the web was not seen reading the skill, so a rule that must hold belongs in the server
  instructions or in the tool result.
- Turn ChatGPT memory off while recording, or a value given in one case reaches the next. That also
  turns **Library search** off: turn both back on.
- A Free account ran out of plugin chats after about ten and was refused for five hours.

## Blockers before submitting

They run in this order, because each step needs the one before it:

1. **Organization verification** (Individual or Business) at
   platform.openai.com/settings/organization/general. On 2026-12-17 the portal asked for a default
   payment method before it would start.
2. **Upload** the ZIP at platform.openai.com/plugins under the verified developer identity. The
   ChatGPT-side plugin at chatgpt.com/plugins is the test install only: it has no domain step.
3. **Domain challenge**: the portal shows the token in the MCP **Connect** step of the uploaded draft.
   The route is deployed, but `/.well-known/openai-apps-challenge` answers 404 on `mcp.dravr.ai`
   until `OPENAI_APPS_CHALLENGE_TOKEN` is set, in the deploy, to that token.

Decided: ChatGPT sees every athlete tool the server publishes, writes included (JF, 2026-12-17).
Planned submission: 2026-12-18. Regenerate the reviewer's data the day before (`imports` replaced on
2026-12-17: 73 workouts, the latest the day before).
