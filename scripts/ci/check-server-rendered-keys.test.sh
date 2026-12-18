#!/usr/bin/env bash
# ABOUTME: Pins check-server-rendered-keys.sh — each way client code can name a key, the keep-list both ways, fail-closed
# ABOUTME: Builds a throwaway list, keep-list and source tree, so it runs in about a second with no deps
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

set -uo pipefail

CHECK="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-server-rendered-keys.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILURES=0

pass() { echo "  ok   — $1"; }
fail() { echo "  FAIL — $1"; FAILURES=$((FAILURES + 1)); }

# A list of six server-rendered keys and an empty keep-list; each case writes
# the one source file, or keep entry, it is about.
scaffold() {
    rm -rf "$WORK/probe"
    mkdir -p "$WORK/probe/src"
    cat > "$WORK/probe/listed.txt" <<'LIST'
# a comment, as the real list carries
messaging.link.done
messaging.reason.fatigue
messaging.reason.illness
routines.card.gone
routines.card.days_one
routines.card.days_other
LIST
    : > "$WORK/probe/keep.txt"
    # Client code that names only a client key: every scan needs a source file.
    printf 'export const TITLE = %s;\n' "'app.title'" > "$WORK/probe/src/Clean.tsx"
}

run_check() {
    ( cd "$WORK/probe" && SERVER_RENDERED_KEYS="listed.txt" SERVER_RENDERED_KEEP="keep.txt" \
        NATIVE_ONLY_KEYS="${PROBE_NATIVE-}" I18N_LOCALES_DIR="locales" "$CHECK" src 2>&1 )
}

# expect_fail <what> <needle>... — the check failed and its output holds every needle
expect_fail() {
    local what="$1" needle; shift
    OUT="$(run_check)"; STATUS=$?
    if [ "$STATUS" -eq 0 ]; then
        fail "$what: bug: the check passed (status 0): $OUT"
        return
    fi
    for needle in "$@"; do
        if ! echo "$OUT" | grep -qF -- "$needle"; then
            fail "$what: bug: the output does not say '$needle': $OUT"
            return
        fi
    done
    pass "$what"
}
expect_pass() {
    OUT="$(run_check)"; STATUS=$?
    if [ "$STATUS" -eq 0 ] && echo "$OUT" | grep -qF "No client references a server-rendered key"; then
        pass "$1"
    else
        fail "$1: bug: the check failed (status $STATUS): $OUT"
    fi
}

echo "check-server-rendered-keys.sh"

# 1. Clean: client code names no listed key.
scaffold
expect_pass "passes when no client names a server-rendered key"

# 2. A direct key: t('…') with the listed key, named with its file and line.
scaffold
printf '\nexport const H = () => <p>{t(%s)}</p>;\n' "'messaging.link.done'" > "$WORK/probe/src/Direct.tsx"
expect_fail "fails on a listed key passed to t(), naming key and file" \
    "ON THE CLIENT messaging.link.done src/Direct.tsx:2 (literal)"

# 3. A table-built key: the key sits in a lookup table, far from any t().
scaffold
printf 'export const CARD_KEYS = {\n  gone: %s,\n};\nexport const g = (t) => t(CARD_KEYS.gone);\n' \
    "'routines.card.gone'" > "$WORK/probe/src/table.ts"
expect_fail "fails on a listed key held in a table" \
    "ON THE CLIENT routines.card.gone src/table.ts:2 (literal)"

# 4. A prefix-built key, three ways: a template, a concatenation, a namespace handed on.
scaffold
printf 'export const r = (t, reason) => t(\x60messaging.reason.${reason}\x60);\n' > "$WORK/probe/src/template.ts"
expect_fail "fails on every listed key a template can spell" \
    "ON THE CLIENT messaging.reason.fatigue src/template.ts:1" \
    "ON THE CLIENT messaging.reason.illness src/template.ts:1"
if echo "$OUT" | grep -qF "messaging.link.done"; then
    fail "template: bug: a key outside the template's prefix was reported: $OUT"
else
    pass "a template reports nothing outside its prefix"
fi

scaffold
printf 'export const r = (t, reason) => t(%s + reason);\n' "'messaging.reason.'" > "$WORK/probe/src/concat.ts"
expect_fail "fails on a listed key under a concatenated prefix" \
    "ON THE CLIENT messaging.reason.fatigue src/concat.ts:1 (prefix 'messaging.reason.')"

scaffold
printf 'const NS = %s;\nexport const r = (t, reason) => t(\x60${NS}.${reason}\x60);\n' "'messaging.reason'" > "$WORK/probe/src/namespace.ts"
expect_fail "fails on a listed key under a namespace handed on" \
    "ON THE CLIENT messaging.reason.illness src/namespace.ts"

# 5. A leading interpolation resolves through its assignment in the same file,
#    so `${key}.gone` under routines.card.* does not claim every *.done or *.gone.
scaffold
printf 'const key = \x60routines.${kind}\x60;\nexport const KEYS = { gone: \x60${key}.gone\x60 };\n' > "$WORK/probe/src/resolved.ts"
expect_fail "resolves a leading interpolation through its assignment" \
    "ON THE CLIENT routines.card.gone src/resolved.ts"

scaffold
printf 'const key = \x60imports.${kind}\x60;\nexport const KEYS = { gone: \x60${key}.gone\x60 };\n' > "$WORK/probe/src/elsewhere.ts"
expect_pass "a resolved template that spells no listed key passes"

# 6. A plural stem: the client names the stem, the list carries the forms.
scaffold
printf 'export const d = (t, n) => t(%s, { count: n });\n' "'routines.card.days'" > "$WORK/probe/src/plural.ts"
expect_fail "fails on the plural stem of listed forms" \
    "ON THE CLIENT routines.card.days_one src/plural.ts:1" \
    "ON THE CLIENT routines.card.days_other src/plural.ts:1"

# 7. Not client code: a test file, a __tests__ directory, a comment line.
scaffold
printf 'expect(t(%s)).toBe(%s);\n' "'messaging.link.done'" "'messaging.link.done'" > "$WORK/probe/src/Link.test.tsx"
mkdir -p "$WORK/probe/src/__tests__"
printf 'const k = %s;\n' "'routines.card.gone'" > "$WORK/probe/src/__tests__/card.ts"
printf '// the server words %s itself\n/**\n * and %s too\n */\nexport const x = 1;\n' \
    "'messaging.link.done'" "'routines.card.gone'" > "$WORK/probe/src/prose.ts"
expect_pass "ignores test files, __tests__ and comment lines"

# 8. The keep-list clears a reference, exactly or as a family.
scaffold
printf 'export const H = () => <p>{t(%s)}</p>;\n' "'messaging.link.done'" > "$WORK/probe/src/Direct.tsx"
printf '# why\nmessaging.link.done\n' > "$WORK/probe/keep.txt"
expect_pass "a kept key may be referenced"

scaffold
printf 'export const r = (t, reason) => t(\x60messaging.reason.${reason}\x60);\n' > "$WORK/probe/src/template.ts"
printf 'messaging.reason.*\n' > "$WORK/probe/keep.txt"
expect_pass "a kept family may be built by name"

# 9. The keep-list never outgrows its evidence.
scaffold
printf 'messaging.link.done\n' > "$WORK/probe/keep.txt"
expect_fail "fails on a kept key no client references" \
    "KEEP-LIST messaging.link.done is referenced by no client code"

scaffold
printf 'export const TITLE2 = %s;\n' "'app.other'" > "$WORK/probe/src/Other.tsx"
printf 'app.other\n' > "$WORK/probe/keep.txt"
expect_fail "fails on a kept key that is not server-rendered" \
    "KEEP-LIST app.other is not a server-rendered key"

scaffold
printf 'export const H = () => <p>{t(%s)}</p>;\n' "'messaging.reason.fatigue'" > "$WORK/probe/src/One.tsx"
printf 'messaging.reason.*\n' > "$WORK/probe/keep.txt"
expect_fail "fails on a family wider than what the client references" \
    "KEEP-LIST messaging.reason.* keeps messaging.reason.illness, which no client code references"

# 10. The native-only families: their keys are stripped like listed ones.
native_scaffold() {
    scaffold
    printf 'companion.*\n' > "$WORK/probe/native.txt"
    for locale in en fr; do
        mkdir -p "$WORK/probe/locales/$locale"
        printf '{"companion":{"today":{"tab":"Today"},"sources":{"reconnect":"Reconnect"}},"app":{"title":"Dravr"}}\n' \
            > "$WORK/probe/locales/$locale/translation.json"
    done
}
native_scaffold
printf 'export const R = () => <p>{t(%s)}</p>;\n' "'companion.sources.reconnect'" > "$WORK/probe/src/Reconnect.tsx"
PROBE_NATIVE=native.txt expect_fail "fails on a native-only key the client renders" \
    "ON THE CLIENT companion.sources.reconnect"

native_scaffold
printf 'export const R = () => <p>{t(%s)}</p>;\n' "'companion.sources.reconnect'" > "$WORK/probe/src/Reconnect.tsx"
printf 'companion.sources.reconnect\n' > "$WORK/probe/keep.txt"
PROBE_NATIVE=native.txt expect_pass "a native-only key the client renders may be kept"

native_scaffold
printf 'coach.*\n' > "$WORK/probe/native.txt"
PROBE_NATIVE=native.txt expect_fail "fails on a native-only family no catalogue carries" \
    "NATIVE-ONLY coach.* covers no key every catalogue carries"

native_scaffold
printf 'companion.today.tab\n' > "$WORK/probe/native.txt"
PROBE_NATIVE=native.txt expect_fail "fails on a native-only entry that is not a family" \
    "NATIVE-ONLY companion.today.tab is not a family"

# A key one locale lacks is not stripped, so the client may name it.
native_scaffold
printf '{"companion":{"today":{"tab":"Today"},"sources":{"reconnect":"Reconnect"},"draft":{"x":"X"}}}\n' \
    > "$WORK/probe/locales/en/translation.json"
printf 'export const D = () => <p>{t(%s)}</p>;\n' "'companion.draft.x'" > "$WORK/probe/src/Draft.tsx"
PROBE_NATIVE=native.txt expect_pass "a native-only key one catalogue lacks stays on the client"

native_scaffold
rm "$WORK/probe/native.txt"
PROBE_NATIVE=native.txt expect_fail "fails when the native-only list is missing" "Not found: native.txt"

# 11. Fail closed: no list, an empty list, no source files.
scaffold
rm "$WORK/probe/listed.txt"
expect_fail "fails when the list is missing" "Not found: listed.txt"

scaffold
printf '# nothing listed\n' > "$WORK/probe/listed.txt"
expect_fail "fails on a list that names no key" "Scan verified nothing"

scaffold
rm "$WORK/probe/src/Clean.tsx"
expect_fail "fails when there is no source to scan" "Scan verified nothing"

scaffold
OUT="$( cd "$WORK/probe" && SERVER_RENDERED_KEYS="listed.txt" SERVER_RENDERED_KEEP="keep.txt" NATIVE_ONLY_KEYS="" "$CHECK" src gone 2>&1 )"; STATUS=$?
if [ "$STATUS" -ne 0 ] && echo "$OUT" | grep -qF "Scan verified nothing"; then
    pass "fails when one scan root does not exist"
else
    fail "missing root: bug: the check passed over a directory it never read (status $STATUS): $OUT"
fi

echo
if [ "$FAILURES" -eq 0 ]; then
    echo "all cases passed"
else
    echo "$FAILURES case(s) failed"
fi
exit "$FAILURES"
