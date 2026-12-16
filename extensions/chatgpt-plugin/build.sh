#!/usr/bin/env bash
# ABOUTME: Validates the ChatGPT plugin package against OpenAI's documented submission limits, then zips it
# ABOUTME: plugin.json sits at the ZIP root; STORE.md and this script never ship
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: extensions/chatgpt-plugin/build.sh [out-dir]   (default: a new temp dir)
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
out="${1:-$(mktemp -d)}"
command -v jq >/dev/null || { echo "jq is required" >&2; exit 1; }
command -v zip >/dev/null || { echo "zip is required" >&2; exit 1; }

cd "$here"
errors=0
fail() { echo "FAIL: $*" >&2; errors=$((errors + 1)); }

for file in plugin.json mcp.json; do
  jq empty "$file" 2>/dev/null || { echo "FAIL: $file is not valid JSON" >&2; exit 1; }
done

# check <jq filter yielding true when the rule holds> <message>
check() { [ "$(jq -r "$1" plugin.json)" = "true" ] || fail "$2"; }
# check_mcp: the same over mcp.json
check_mcp() { [ "$(jq -r "$1" mcp.json)" = "true" ] || fail "mcp.json: $2"; }

oa='.extensions["com.openai"]'
ui="$oa.interface"

# Package identity
check '."$schema" == "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"' '$schema is not the Agent Plugins 1.0.0 schema'
check '(.name | type == "string") and (.name | length <= 64) and (.name | test("^[a-z0-9]+(-[a-z0-9]+)*$"))' 'name must be lowercase letters, digits and single hyphens, at most 64 characters'
check '.version | type == "string" and test("^[0-9]+\\.[0-9]+\\.[0-9]+$")' 'version must be a semantic version'
check '(.description // "") | length <= 4000' 'description exceeds 4000 characters'
check '(.author.name | length) <= 120 and ((.author.url // "") | length) <= 2048' 'author name or url too long'
check '((.keywords // []) | length) <= 25' 'more than 25 keywords'

# Listing metadata (public submission limits)
check "($ui.displayName | type == \"string\") and ($ui.displayName | length) >= 1 and ($ui.displayName | length) <= 30" 'displayName must be 1-30 characters'
check "($ui.shortDescription | type == \"string\") and ($ui.shortDescription | length) >= 1 and ($ui.shortDescription | length) <= 30" 'shortDescription must be 1-30 characters'
check "($ui.longDescription | type == \"string\") and ($ui.longDescription | length) >= 1 and ($ui.longDescription | length) <= 4000" 'longDescription must be 1-4000 characters'
check "($ui.developerName | type == \"string\") and ($ui.developerName | length) >= 1 and ($ui.developerName | length) <= 80" 'developerName must be 1-80 characters'
# The portal refuses any other value (plugin_category_unknown, developers.openai.com/plugins/deploy/submission-errors).
check "$ui.category | IN(\"Productivity\", \"Creativity\", \"Developer Tools\", \"Business & Operations\", \"Data & Analytics\", \"Communication\", \"Education & Research\", \"Security\", \"Finance\", \"Healthcare\", \"Travel\", \"Entertainment\", \"Other\")" 'category must be one of the 13 the portal accepts'
check "(($ui.capabilities // []) | length) <= 20 and all(($ui.capabilities // [])[]; length <= 120)" 'at most 20 capabilities of at most 120 characters'
check "(($ui.defaultPrompt // []) | if type == \"string\" then [.] else . end) as \$p | (\$p | length) <= 3 and all(\$p[]; length <= 128) and (\$p | unique | length) == (\$p | length)" 'at most 3 unique defaultPrompt entries of at most 128 characters'
for url in websiteURL supportURL privacyPolicyURL termsOfServiceURL; do
  check "($ui.$url | type == \"string\") and ($ui.$url | test(\"^https://[^@]+$\")) and ($ui.$url | length) <= 1024" "$url must be an HTTPS URL without credentials, at most 1024 characters"
done
for color in brandColor brandColorDark; do
  check "($ui.$color == null) or ($ui.$color | test(\"^#[0-9A-Fa-f]{6}$\"))" "$color must be #RRGGBB"
done
# Forbidden promotional wording in the listing text
check "[$ui.shortDescription, $ui.longDescription] | all(test(\"(?i)\\\\b(free trial|subscribe|subscription|pricing|price|upgrade|checkout|discount|buy now|best|#1)\\\\b\") | not)" 'listing text carries pricing, upsell or promotional wording'

# Icons: every referenced ./ path exists, is a square raster of 48-4096 px, at most 5 MiB
for key in logo logoDark composerIcon composerIconDark; do
  path="$(jq -r "$ui.$key // empty" plugin.json)"
  [ -n "$path" ] || { case "$key" in logo|composerIcon) fail "$key is required" ;; esac; continue; }
  case "$path" in ./*) ;; *) fail "$key path must start with ./"; continue ;; esac
  [ -f "$path" ] || { fail "$key file $path is missing"; continue; }
  [ "$(wc -c <"$path")" -le 5242880 ] || fail "$key file $path exceeds 5 MiB"
  if command -v sips >/dev/null; then
    w="$(sips -g pixelWidth "$path" | awk '/pixelWidth/{print $2}')"
    h="$(sips -g pixelHeight "$path" | awk '/pixelHeight/{print $2}')"
  elif command -v identify >/dev/null; then
    read -r w h < <(identify -format '%w %h' "$path")
  else
    fail "neither sips nor identify is available to measure $path"; continue
  fi
  [ "$w" = "$h" ] || fail "$key $path is not square (${w}x${h})"
  [ "$w" -ge 48 ] && [ "$w" -le 4096 ] || fail "$key $path must be 48-4096 px (is $w)"
done

# Review: exactly 5 positive and 3 negative cases, all fields filled
check "($oa.review.test_cases.positive | length) == 5" 'review.test_cases.positive must hold exactly 5 cases'
check "($oa.review.test_cases.negative | length) == 3" 'review.test_cases.negative must hold exactly 3 cases'
check "all($oa.review.test_cases.positive[]; (.description | length) >= 1 and (.description | length) <= 4000 and (.prompt | length) >= 1 and (.tools_triggered | length) >= 1 and (.expected_behavior | length) >= 1)" 'every positive case needs description (<=4000), prompt, tools_triggered and expected_behavior'
check "all($oa.review.test_cases.negative[]; (.description | length) >= 1 and (.prompt | length) >= 1)" 'every negative case needs description and prompt'
# Credentials stay in the portal, never in the package; the demo video must be a link a reviewer can open
check "($oa | [paths | map(tostring) | last] | any(. == \"test_credentials\" or . == \"reviewer_instructions\")) | not" 'test_credentials and reviewer_instructions are rejected in the ZIP'
check "($oa.review.demo_recording_url | type == \"string\") and ($oa.review.demo_recording_url | test(\"^https://[^@[:space:]]+$\"))" 'review.demo_recording_url must be the HTTPS URL of the demo video, without credentials'
# Countries: OpenAI takes only individual uppercase country codes (no region such as EU), and [] would lift every restriction.
# UK and EL are the EU's own labels for the United Kingdom and Greece; the ISO 3166-1 codes are GB and GR.
check "($oa.publication.countries | type) == \"array\" and ($oa.publication.countries | length) >= 1" 'publication.countries must list at least one country ([] publishes everywhere)'
check "all($oa.publication.countries[]; test(\"^[A-Z]{2}$\"))" 'publication.countries must hold two-letter uppercase country codes only'
check "($oa.publication.countries | length) == ($oa.publication.countries | unique | length)" 'publication.countries lists a country twice'
check "any($oa.publication.countries[]; IN(\"EU\", \"EZ\", \"UN\", \"UK\", \"EL\")) | not" 'publication.countries holds a code that is not an ISO 3166-1 country: list member countries for EU, EZ or UN, and write GB for UK, GR for EL'

# Every positive case names only tools the MCP surface publishes to a non-coach, non-admin caller
surface="$here/../../crates/pierre-server/tests/fixtures/mcp_surface/tools_list_public_names.json"
# Fails closed: a missing fixture or a listing that names no tool is a scan that verified nothing.
if [ ! -f "$surface" ]; then
  fail "$surface not found; tools_triggered cannot be checked"
elif ! triggered="$(jq -r "$oa.review.test_cases.positive[].tools_triggered | split(\",\")[] | gsub(\"^\\\\s+|\\\\s+$\"; \"\")" plugin.json)"; then
  fail "tools_triggered could not be read from plugin.json"
elif [ -z "$triggered" ]; then
  fail "no tools_triggered name found to check"
else
  while IFS= read -r tool; do
    jq -e --arg t "$tool" 'index($t) != null' "$surface" >/dev/null || fail "tools_triggered names $tool, which the public MCP surface does not publish"
  done < <(sort -u <<<"$triggered")
fi

# mcp.json: one remote server with OAuth, no headers, no secrets
check_mcp '."$schema" == "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json"' '$schema is not the Agent Plugins 1.0.0 MCP schema'
check_mcp '(.mcpServers | keys) == ["dravr"]' 'exactly one server, named dravr'
check_mcp '.mcpServers.dravr.type == "streamable-http" and (.mcpServers.dravr.url | startswith("https://"))' 'server must be streamable-http over HTTPS'
check_mcp '(.mcpServers.dravr.headers // {}) == {}' 'public submissions take no server headers'
check_mcp '.mcpServers.dravr.extensions["com.openai"].auth as $a | $a.type == "oauth" and ($a.authorizationUrl | startswith("https://")) and ($a.tokenUrl | startswith("https://")) and $a.client == {"mode": "cimd"}' 'auth must be oauth with HTTPS endpoints and client {"mode": "cimd"} alone'
check_mcp '[.. | objects | keys[]] | any(test("(?i)secret|password|private_?key|api_?key|bearer")) | not' 'carries a secret-shaped key'

# Skill frontmatter: YAML header with name and description
skill="skills/get-started/SKILL.md"
[ -f "$skill" ] || fail "$skill is missing"
if [ -f "$skill" ]; then
  [ "$(head -n1 "$skill")" = "---" ] || fail "$skill must open with YAML frontmatter on line 1"
  front="$(awk 'NR==1{next} /^---$/{exit} {print}' "$skill")"
  grep -Eq '^name: [a-z0-9-]+$' <<<"$front" || fail "$skill frontmatter has no valid name"
  grep -Eq '^description: .+' <<<"$front" || fail "$skill frontmatter has no description"
fi

if [ "$errors" -gt 0 ]; then
  echo "$errors check(s) failed; no ZIP written" >&2
  exit 1
fi
echo "all checks passed"

version="$(jq -r .version plugin.json)"
mkdir -p "$out"
zip_path="$(cd "$out" && pwd)/dravr-chatgpt-plugin-$version.zip"
rm -f "$zip_path"
# Hidden files (a Finder .DS_Store) never ship; neither do the store notes or this script.
zip -qrX "$zip_path" plugin.json mcp.json skills assets -x '.*' '*/.*'
echo "$zip_path"
