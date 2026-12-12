#!/usr/bin/env bash
# ABOUTME: Fixture test for scripts/ci/apt-drop-unused-sources.sh — drops a Microsoft .list and .sources,
# ABOUTME: keeps the Ubuntu archive and unrelated files, and is a no-op on an empty or missing directory.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DROP="${UNDER_TEST:-$SCRIPT_DIR/apt-drop-unused-sources.sh}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

failures=0
pass() { echo "  ✅ $1"; }
fail() {
    echo "  ❌ $1"
    failures=$((failures + 1))
}
# expect <description> <command...>: passes when the command succeeds.
expect() {
    local what="$1"
    shift
    if "$@"; then pass "$what"; else fail "$what"; fi
}
absent() { [ ! -e "$1" ]; }
present() { [ -e "$1" ]; }
drop_quietly() { bash "$DROP" "$1" >/dev/null 2>&1; }

src="$WORK/sources.list.d"
mkdir -p "$src"
echo 'deb [arch=amd64] https://packages.microsoft.com/ubuntu/24.04/prod noble main' > "$src/microsoft-prod.list"
printf 'Types: deb\nURIs: https://packages.microsoft.com/repos/azure-cli/\nSuites: noble\n' > "$src/azure-cli.sources"
printf 'Types: deb\nURIs: http://archive.ubuntu.com/ubuntu/\nSuites: noble noble-updates\n' > "$src/ubuntu.sources"
echo 'deb http://ppa.launchpadcontent.net/git-core/ppa/ubuntu noble main' > "$src/git-core.list"
echo 'packages.microsoft.com' > "$src/notes.txt"

if ! out="$(bash "$DROP" "$src" 2>&1)"; then
    fail "exits 0 on a directory holding Microsoft sources: $out"
fi
expect "drops a Microsoft .list" absent "$src/microsoft-prod.list"
expect "drops a Microsoft deb822 .sources" absent "$src/azure-cli.sources"
expect "keeps the Ubuntu archive" present "$src/ubuntu.sources"
expect "keeps an unrelated .list" present "$src/git-core.list"
expect "leaves a file apt never reads" present "$src/notes.txt"
case "$out" in
    *microsoft-prod.list*azure-cli.sources* | *azure-cli.sources*microsoft-prod.list*) pass "names each file it drops" ;;
    *) fail "did not name the dropped files: $out" ;;
esac

# A runner's sources directory is root-owned, so CI always takes the sudo
# branch. A stand-in sudo on PATH records the call and lifts the directory's
# write bit for the one command it runs, the way root's privilege would.
locked="$WORK/locked"
mkdir -p "$locked" "$WORK/bin"
echo 'deb https://packages.microsoft.com/ubuntu/24.04/prod noble main' > "$locked/microsoft-prod.list"
cat > "$WORK/bin/sudo" <<EOF
#!/usr/bin/env bash
echo "\$*" >> "$WORK/sudo.log"
chmod u+w "$locked"
"\$@"
status=\$?
chmod u-w "$locked"
exit \$status
EOF
chmod +x "$WORK/bin/sudo"
chmod u-w "$locked"
# Root can write anywhere, so the script needs sudo only when this user cannot.
needs_sudo=false
[ -w "$locked" ] || needs_sudo=true
if ! out="$(PATH="$WORK/bin:$PATH" bash "$DROP" "$locked" 2>&1)"; then
    fail "exits 0 on a directory it cannot write: $out"
fi
chmod u+w "$locked"
expect "drops a Microsoft .list from a directory it cannot write" absent "$locked/microsoft-prod.list"
if [ "$needs_sudo" = true ]; then
    case "$(cat "$WORK/sudo.log" 2>/dev/null)" in
        "rm -f -- $locked/microsoft-prod.list") pass "deletes through sudo when the directory is not writable" ;;
        *) fail "did not delete through sudo: $(cat "$WORK/sudo.log" 2>/dev/null)" ;;
    esac
else
    expect "deletes without sudo when the directory is writable" absent "$WORK/sudo.log"
fi

empty="$WORK/empty"
mkdir -p "$empty"
expect "no-op on an empty directory" drop_quietly "$empty"
expect "no-op on a missing directory" drop_quietly "$WORK/missing"

if [ "$failures" -eq 0 ]; then
    echo "✅ apt-drop-unused-sources.test.sh: every case passed"
else
    echo "❌ apt-drop-unused-sources.test.sh: $failures case(s) failed"
    exit 1
fi
