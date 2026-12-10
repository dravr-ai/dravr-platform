#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Fails when a text sends someone to a new chat, topic or thread, « + », /reset or "start over" to get something back,
# ABOUTME: or to their own conversation or another thread to ask again; reads five crates' Rust literals and contremaitre's prompts and tools

# WHY THIS EXISTS
# ---------------
# carnet#2041: no text sends anyone elsewhere to get something back. A refusal
# that told the coach to "start a new topic" sent them away from the
# conversation where they had asked, and the model repeats what its tools and
# prompts say. A held write is now composed apart, in the thread where it was
# asked, and the hold ends when the read leaves the replay window, so no text
# has a reason to send anyone away. This gate keeps that wording from coming
# back.
#
# GROUP A, in the five locales the platform ships (fr, en, es, de, pt —
# pierre_core's SUPPORTED_LOCALES):
#   - a new topic, a new chat, a new conversation or a new thread;
#   - « + », a quoted "+", press / tap / click + and the + button;
#   - /reset, used as advice;
#   - start over.
#
# GROUP B (carnet#2048), in the same five locales, noun-first forms included:
#   - "own conversation" and "own thread";
#   - "another thread".
# A question a room or a coach's thread cannot answer is answered privately
# (answer_privately), so no text sends anyone to ask again in their own
# conversation. "own words" and "Dravr's own app" name no place and pass.
#
# WHAT IT READS
#   (a) every Rust string literal under crates/pierre-tool-runtime/src,
#       crates/pierre-chat-pipeline/src and crates/pierre-server/src, for both
#       groups, and under crates/pierre-core/src and crates/pierre-commands/src
#       for Group B (the command handlers name their own commands): tool
#       results, refusals, the prompt sections the agent reads and the errors
#       the routes answer with. A `\` line continuation is joined first, as
#       rustc joins it, so "Start a new \<newline>   topic" reads as the model
#       reads it: "Start a new topic".
#   (b) dravr-contremaitre's prompts (every .md and .yaml under prompts/) and
#       its tool overlays (tools/*.yaml), in the pinned
#       tree contremaitre-root.sh resolves, as check-contremaitre-sync.sh
#       does. When it cannot be resolved (offline, before a fetch) that half is
#       skipped with a warning and the Rust half is still judged.
#
# WHAT IT LEAVES OUT, by principle rather than by a list of blessed strings:
#   - comments, doc comments included: they describe code and reach no one;
#   - #[cfg(test)] items, a trailing `mod tests` among them: never built into
#     the server;
#   - the arguments of log, tracing, assert and panic macros (info!, warn!,
#     error!, debug!, trace!, event!, *_span!, assert*!, debug_assert*!,
#     panic!, unreachable!, todo!, unimplemented!) and of `.expect(`: an
#     operator reads those, never the agent or a user;
#   - a literal holding no whitespace: an identifier, such as the "/reset"
#     command name or a "+" token, is never a sentence that gives advice;
#   - the string catalogue: its feature keys name the real controls ("New
#     conversation", commands.reset.*, chat.new*), and none of them is a
#     literal in the scanned crates.
#
# Known blind spot: a phrase built at runtime — split across two literals, put
# together by concat!, or handed to format! as an argument — is invisible to a
# literal scan.
#
# --contremaitre-root DIR reads that contremaitre tree instead of the pinned
# one. --contremaitre-only reads the corpus alone: check-contremaitre-sync.sh
# Check 4 runs it that way, so dravr-contremaitre's own pre-push and the
# contremaitre bump lane refuse a prompt that adds a redirect, and this script
# keeps the one walker and the one phrase list.
#
# Exit status: 0 clean, 1 a Group A or Group B phrase (each printed as
# file:line, the phrase, its group, locale and kind), 2 a scan that verified
# nothing or bad usage.

set -euo pipefail

RED='\033[0;31m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

SCRIPT_DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" && pwd )"
PROJECT_ROOT="$( cd "$SCRIPT_DIR/../.." && pwd )"

CM_OVERRIDE=""
MODE="all"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --contremaitre-root)
            if [[ -z "${2:-}" ]] || [[ ! -d "$2" ]]; then
                echo -e "${RED}❌ --contremaitre-root needs a dravr-contremaitre tree, got '${2:-}'.${NC}"
                exit 2
            fi
            CM_OVERRIDE="$( cd "$2" && pwd )/"
            shift 2
            ;;
        --contremaitre-only)
            MODE="contremaitre"
            shift
            ;;
        *)
            echo -e "${RED}❌ unknown argument: $1 (usage: $0 [--contremaitre-root DIR] [--contremaitre-only])${NC}"
            exit 2
            ;;
    esac
done

cd "$PROJECT_ROOT"

echo -e "${BLUE}==== Recovery redirects (carnet#2041 Group A, carnet#2048 Group B) ====${NC}"

CM_ROOT=""
if [[ -n "$CM_OVERRIDE" ]]; then
    CM_ROOT="$CM_OVERRIDE"
else
    # shellcheck source=scripts/ci/contremaitre-root.sh
    . "$SCRIPT_DIR/contremaitre-root.sh"
    CM_ROOT="$(resolve_contremaitre_root)"
fi
if [[ -z "$CM_ROOT" ]]; then
    if [[ "$MODE" == "contremaitre" ]]; then
        echo -e "${RED}❌ --contremaitre-only, and no contremaitre corpus could be resolved: nothing would be judged.${NC}"
        exit 2
    fi
    echo -e "${YELLOW}⚠️  contremaitre corpus could not be resolved (offline?) — skipping its prompts; the Rust texts are still judged.${NC}"
fi

# The Python below holds no single quote at all (Q spells the one it needs):
# stock macOS bash (3.2), which runs this script through its shebang, reads an
# unpaired one in a heredoc as an open quote in some contexts and rejects the
# rest of the file, as check-contremaitre-sync.sh's Check 4 explains.
STATUS=0
python3 - "$MODE" "$PROJECT_ROOT" "$CM_ROOT" <<'PYREDIRECTS' || STATUS=$?
import bisect, pathlib, re, sys

MODE, PROJECT_ROOT, CM_ROOT = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3]

# ---------------------------------------------------------------------------
# Group A, per locale. Every pattern is matched case-insensitively against the
# text as it reaches its reader, with any run of whitespace standing for one.
# ---------------------------------------------------------------------------
QUOTE = r"[«„\"“‘\x27]?\s*"  # a quote the + may stand in
PLUS = r"\+(?!\s*\d)"  # the + itself, never the sign of a number ("+5 W")
GROUP_A = (
    # The glyph and the command are the same in every locale.
    ("all", "« + »", r"«\s*\+\s*»"),
    ("all", "a quoted +", r"[\"“‘\x27]\+[\"”’\x27]"),
    ("all", "/reset as advice", r"(?<![\w/])/reset(?![\w-])"),
    ("en", "new topic/chat/conversation/thread", r"\b(?:new|fresh)\s+(?:topic|chat|conversation|thread)s?\b"),
    ("en", "press/tap +", r"\b(?:press|tap|hit|click|touch|select)(?:es|s|ed|ing)?\s+(?:on\s+)?(?:the\s+)?" + QUOTE + PLUS),
    ("en", "the + button", r"\+[\"”’\x27»]?\s*(?:button|icon)\b|\bplus\s+(?:button|icon)\b"),
    ("en", "start over", r"\bstart(?:s|ed|ing)?\s+(?:all\s+)?over\b|\bstart(?:s|ed|ing)?\s+(?:afresh|from\s+scratch)\b"),
    ("fr", "nouveau sujet/fil/nouvelle conversation", r"\bnouv(?:eaux?|el|elles?)\s+(?:sujet|discussion|conversation|chat|fil|thread)s?\b"),
    ("fr", "appuie sur +", r"\b(?:appuie|appuyez|appuyer|tape|tapez|taper|touche|touchez|toucher|clique|cliquez|cliquer|s[ée]lectionne|s[ée]lectionnez)\s+(?:sur\s+)?(?:le\s+)?(?:bouton\s+)?" + QUOTE + PLUS),
    ("fr", "le bouton +", r"\bbouton\s+" + QUOTE + PLUS),
    ("fr", "recommencer", r"\b(?:tout\s+)?(?:recommen[cç]|reprend|repart)\w*\s+(?:[àa]|de)\s+z[ée]ro\b|\btout\s+recommencer\b|\b(?:recommen[cç]|reprend)\w*\s+(?:depuis\s+le|du)\s+d[ée]but\b|\brepart\w*\s+[àa]\s+neuf\b"),
    ("es", "nuevo tema/chat/hilo/conversación", r"\bnuev[oa]s?\s+(?:temas?|chats?|hilos?|threads?|conversaci(?:[óo]n|ones))\b|\b(?:temas?|chats?|hilos?|threads?|conversaci(?:[óo]n|ones))\s+nuev[oa]s?\b"),
    ("es", "pulsa +", r"\b(?:pulsa|pulse|pulsar|toca|toque|tocar|presiona|presione|presionar|haz\s+clic|haga\s+clic|clic)\s+(?:en\s+|sobre\s+)?(?:el\s+)?(?:bot[óo]n\s+)?" + QUOTE + PLUS),
    ("es", "el botón +", r"\bbot[óo]n\s+" + QUOTE + PLUS),
    ("es", "empezar de nuevo", r"\b(?:empez|empiez|empec|comenz|comienz|comenc)\w*\s+(?:de\s+(?:nuevo|cero)|desde\s+cero)\b|\b(?:volver|vuelve|vuelva|vuelvo)\s+a\s+empezar\b"),
    ("de", "neues Thema/neuer Chat/Thread", r"\bneue[nmrs]?\s+(?:thema|themen|chats?|threads?|f[äa]den|unterhaltung(?:en)?|gespr[äa]ch(?:e)?|konversation(?:en)?)\b"),
    ("de", "tippe auf +", r"\b(?:tippe|tippen|tipp|dr[üu]cke|dr[üu]cken|dr[üu]ck|klicke|klicken|klick|w[äa]hle|w[äa]hlen)\s+(?:auf\s+)?(?:das\s+|den\s+|die\s+)?(?:symbol\s+|schaltfl[äa]che\s+|button\s+|taste\s+)?" + QUOTE + PLUS),
    ("de", "die +-Taste", r"\b(?:schaltfl[äa]che|button|symbol|taste)\s+" + QUOTE + PLUS + r"|\+[\"“”»]?\s*-\s*(?:taste|button|symbol|schaltfl[äa]che)\b|\bplus-?\s*(?:taste|button|symbol|schaltfl[äa]che)\b"),
    ("de", "von vorne anfangen", r"\b(?:fang|f[äa]ng|beginn|start)\w*\s+(?:(?:noch\s+)?(?:einmal|mal)\s+)?(?:von\s+vorne?|von\s+neuem|(?:neu|frisch)\s+an)\b|\b(?:von\s+vorne?|von\s+neuem|neu|frisch)\s+(?:anfangen|beginnen)\b|\bvon\s+vorne?\s+(?:an)?starten\b"),
    ("pt", "novo tópico/fio/nova conversa", r"\bnov[oa]s?\s+(?:t[óo]picos?|assuntos?|temas?|chats?|threads?|fios?|conversas?)\b|\b(?:t[óo]picos?|assuntos?|temas?|chats?|threads?|fios?|conversas?)\s+nov[oa]s?\b"),
    ("pt", "toca em +", r"\b(?:toca|toque|tocar|carrega|carregue|carregar|clica|clique|clicar|prime|prima|premir|pressiona|pressione|pressionar|seleciona|selecione)\s+(?:em\s+|no\s+|sobre\s+)?(?:o\s+)?(?:bot[ãa]o\s+)?" + QUOTE + PLUS),
    ("pt", "o botão +", r"\bbot[ãa]o\s+" + QUOTE + PLUS),
    ("pt", "começar de novo", r"\b(?:come[çc]|recome[çc])\w*\s+(?:de\s+novo|do\s+zero|do\s+in[íi]cio|tudo\s+de\s+novo)\b|\bvolt\w*\s+a\s+come[çc]ar\b"),
)
# ---------------------------------------------------------------------------
# Group B, per locale (carnet#2048): a conversation or thread of their own, or another thread,
# to ask again in. Noun-first forms are the ones a locale writes ("la
# conversación propia", "a conversa do próprio treinador").
# ---------------------------------------------------------------------------
GROUP_B = (
    ("en", "own conversation/thread", r"\bown\s+(?:conversation|thread)s?\b"),
    ("en", "another thread", r"\banother\s+thread\b"),
    ("fr", "propre conversation/fil", r"\bpropres?\s+(?:conversations?|discussions?|fils?|threads?)\b|\b(?:conversations?|discussions?|fils?)\s+(?:[àa]\s+(?:toi|lui|elle|vous|eux)|propres?)\b"),
    ("fr", "un autre fil", r"\bautres?\s+(?:fils?|threads?)\b"),
    ("es", "propia conversación/propio hilo", r"\bpropi[oa]s?\s+(?:conversaci(?:[óo]n|ones)|hilos?|threads?)\b|\b(?:conversaci(?:[óo]n|ones)|hilos?)\s+propi[oa]s?\b"),
    ("es", "otro hilo", r"\botros?\s+(?:hilos?|threads?)\b"),
    ("de", "eigene Unterhaltung/eigener Verlauf", r"\beigene[nmrs]?\s+(?:unterhaltung(?:en)?|gespr[äa]ch(?:e|en)?|konversation(?:en)?|verlauf|verl[äa]ufe|threads?|f[äa]den)\b"),
    ("de", "ein anderer Thread", r"\bandere[nmrs]?\s+(?:threads?|verlauf|verl[äa]ufe|f[äa]den)\b"),
    ("pt", "própria conversa/próprio tópico", r"\bpr[óo]pri[oa]s?\s+(?:conversas?|t[óo]picos?|fios?|threads?)\b|\b(?:conversas?|t[óo]picos?|fios?)\s+(?:d[oa]s?\s+)?pr[óo]pri[oa]s?\b"),
    ("pt", "outro tópico/fio", r"\boutr[oa]s?\s+(?:t[óo]picos?|fios?|threads?)\b"),
)
COMPILED = [("A", locale, kind, re.compile(pattern, re.IGNORECASE)) for locale, kind, pattern in GROUP_A] + [
    ("B", locale, kind, re.compile(pattern, re.IGNORECASE)) for locale, kind, pattern in GROUP_B
]
WHITESPACE = re.compile(r"\s")

hits = []


def judge(label, text, line_of, groups=("A", "B")):
    for group, locale, kind, rx in COMPILED:
        if group not in groups:
            continue
        for m in rx.finditer(text):
            phrase = " ".join(m.group().split())
            hits.append((label, line_of(m.start()), phrase, locale, kind if group == "A" else "Group B: " + kind))


def line_starts(src):
    return [0] + [m.end() for m in re.finditer("\n", src)]


def incomplete(why):
    print(f"SCAN-INCOMPLETE: {why}")
    sys.exit(2)


# ---------------------------------------------------------------------------
# (a) Rust string literals. A small lexer, because a regex over the source
# cannot tell a literal from a comment, a char literal holding a double quote
# from the start of a string, or an assert! argument from a tool result.
# ---------------------------------------------------------------------------
Q = chr(39)  # the single quote, spelled so this heredoc holds none
EXCLUDED_MACROS = {
    "info", "warn", "error", "debug", "trace", "event", "span",
    "info_span", "warn_span", "error_span", "debug_span", "trace_span",
    "assert", "assert_eq", "assert_ne", "assert_matches",
    "debug_assert", "debug_assert_eq", "debug_assert_ne", "debug_assert_matches",
    "panic", "unreachable", "todo", "unimplemented",
}
INTERESTING = re.compile(r"[\"/#{}()\[\];,A-Za-z_\x27]")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
CFG_TEST = re.compile(r"#!?\[\s*cfg\s*\(\s*test\s*\)\s*\]")
CHAR_LITERAL = re.compile(r"\x27(?:[^\x27\\\n]|\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]{1,6}\}|.))\x27")
RAW_OPEN = re.compile(r"(#*)\"")
BLOCK_COMMENT = re.compile(r"/\*|\*/")
SPACES = re.compile(r"\s*")
UNICODE_ESCAPE = re.compile(r"u\{([0-9a-fA-F_]{1,6})\}")
SIMPLE_ESCAPES = {"n": "\n", "r": "\r", "t": "\t", "0": "\0"}


def read_escaped(src, i, sink):
    """Reads a string body from i, just past its opening quote, into sink as
    (text, source offset of each char); returns the offset past the closing quote."""
    text, offsets = [], []
    n = len(src)
    while i < n:
        c = src[i]
        if c == "\"":
            sink.append(("".join(text), offsets))
            return i + 1
        if c == "\\" and i + 1 < n:
            e = src[i + 1]
            if e == "\n" or (e == "\r" and src.startswith("\n", i + 2)):
                # A line continuation: rustc drops the newline and every
                # whitespace character that follows it.
                i = SPACES.match(src, i + 1).end()
                continue
            if e in SIMPLE_ESCAPES:
                text.append(SIMPLE_ESCAPES[e]); offsets.append(i); i += 2
                continue
            if e == "x":
                text.append(chr(int(src[i + 2:i + 4], 16))); offsets.append(i); i += 4
                continue
            u = UNICODE_ESCAPE.match(src, i + 1)
            if u:
                text.append(chr(int(u.group(1).replace("_", ""), 16))); offsets.append(i); i = u.end()
                continue
            text.append(e); offsets.append(i); i += 2
            continue
        text.append(c); offsets.append(i); i += 1
    raise ValueError(f"unterminated string literal from offset {i}")


def rust_literals(src):
    """Every string literal a reader of the running server can receive."""
    kept, dropped = [], []
    stack = []  # one entry per open delimiter: whether it opens an excluded region
    excluded = 0  # how many entries of stack are True
    pending_test = None  # stack depth of a cfg(test) attribute whose item has not ended
    pending_call = False  # the next opening delimiter is an excluded macro or .expect( call
    i, n = 0, len(src)
    while True:
        m = INTERESTING.search(src, i)
        if not m:
            return kept
        i = m.start()
        c = src[i]
        sink = dropped if excluded or pending_test is not None else kept
        if c == "/":
            if src.startswith("//", i):
                end = src.find("\n", i)
                i = n if end < 0 else end
            elif src.startswith("/*", i):
                depth, i = 1, i + 2
                while depth:
                    b = BLOCK_COMMENT.search(src, i)
                    if not b:
                        raise ValueError("unterminated block comment")
                    depth += 1 if b.group() == "/*" else -1
                    i = b.end()
            else:
                i += 1
            continue
        if c == "#":
            attribute = CFG_TEST.match(src, i)
            if attribute:
                pending_test = len(stack)
                i = attribute.end()
            else:
                i += 1
            continue
        if c == "\"":
            i = read_escaped(src, i + 1, sink)
            continue
        if c == Q:
            char = CHAR_LITERAL.match(src, i)
            i = char.end() if char else i + 1
            continue
        if c in "([{":
            opens = pending_call
            if c == "{" and pending_test == len(stack):
                opens, pending_test = True, None
            pending_call = False
            stack.append(opens)
            excluded += opens
            i += 1
            continue
        if c in ")]}":
            if stack:
                excluded -= stack.pop()
            if pending_test is not None and pending_test > len(stack):
                pending_test = None
            i += 1
            continue
        if c in ";,":
            if pending_test == len(stack):
                pending_test = None
            i += 1
            continue
        word = IDENT.match(src, i)
        after = word.end()
        name = word.group()
        if name in ("b", "c") and src.startswith("\"", after):
            i = read_escaped(src, after + 1, sink)
            continue
        if name in ("r", "br", "cr"):
            raw = RAW_OPEN.match(src, after)
            if raw:
                close = "\"" + raw.group(1)
                end = src.find(close, raw.end())
                if end < 0:
                    raise ValueError("unterminated raw string literal")
                sink.append((src[raw.end():end], list(range(raw.end(), end))))
                i = end + len(close)
                continue
        k = SPACES.match(src, after).end()
        if name in EXCLUDED_MACROS and src.startswith("!", k) and not src.startswith("!=", k):
            opening = SPACES.match(src, k + 1).end()
            if src[opening:opening + 1] in ("(", "[", "{"):
                pending_call = True
        elif name == "expect" and src.startswith("(", k):
            b = i - 1
            while b >= 0 and src[b].isspace():
                b -= 1
            if b >= 0 and src[b] == ".":
                pending_call = True
        i = after


# Each root with the groups judged there. pierre-core and pierre-commands
# carry the commands themselves (the /reset handler names /reset), so Group A
# keeps its three crates and Group B, which no command text needs, reads all five.
RUST_ROOTS = (
    ("crates/pierre-tool-runtime/src", ("A", "B")),
    ("crates/pierre-chat-pipeline/src", ("A", "B")),
    ("crates/pierre-server/src", ("A", "B")),
    ("crates/pierre-core/src", ("B",)),
    ("crates/pierre-commands/src", ("B",)),
)
literal_count = 0
rust_files = 0
if MODE == "all":
    for root, groups in RUST_ROOTS:
        files = sorted((PROJECT_ROOT / root).rglob("*.rs"))
        if not files:
            incomplete(f"no .rs file under {root}")
        for f in files:
            rel = f.relative_to(PROJECT_ROOT).as_posix()
            try:
                src = f.read_text(encoding="utf-8")
                literals = rust_literals(src)
            except (UnicodeDecodeError, ValueError) as err:
                incomplete(f"{rel}: {err}")
            rust_files += 1
            starts = line_starts(src)
            for text, offsets in literals:
                literal_count += 1
                if not WHITESPACE.search(text):
                    continue
                judge(rel, text, lambda k, o=offsets: bisect.bisect_right(starts, o[k]), groups)
    if literal_count == 0:
        incomplete("no string literal read from " + " or ".join(root for root, _ in RUST_ROOTS))

# ---------------------------------------------------------------------------
# (b) Contremaitre prompts and tool overlays, as whole files: a phrase a line
# wrap splits is still one phrase to the model.
# ---------------------------------------------------------------------------
prompt_count = 0
if CM_ROOT:
    def prompts_under(d):
        return sorted(f for f in d.rglob("*") if f.suffix in (".md", ".yaml", ".yml")) if d.is_dir() else []

    # The system and agent prompts must both be there: a corpus missing either
    # would pass while judging only half of what the model reads.
    for sub in ("prompts/system", "prompts/agents"):
        if not prompts_under(pathlib.Path(CM_ROOT) / sub):
            incomplete(f"no prompt (.md, .yaml) under {pathlib.Path(CM_ROOT) / sub}")
    files = prompts_under(pathlib.Path(CM_ROOT) / "prompts")
    tools = pathlib.Path(CM_ROOT) / "tools"
    if tools.is_dir():
        overlays = sorted(tools.glob("*.yaml"))
        if not overlays:
            incomplete(f"no tool overlay (.yaml) under {tools}")
        files += overlays
    for f in files:
        src = f.read_text(encoding="utf-8")
        prompt_count += 1
        starts = line_starts(src)
        judge(str(f), src, lambda k: bisect.bisect_right(starts, k))

if hits:
    print("❌ Recovery redirects:")
    for label, line, phrase, locale, kind in sorted(set(hits)):
        print(f"   {label}:{line}: \"{phrase}\" [{locale}: {kind}]")
    sys.exit(1)

read = []
if MODE == "all":
    read.append(f"{literal_count} Rust literals in {rust_files} files")
if CM_ROOT:
    read.append(f"{prompt_count} contremaitre prompts")
judged = " and ".join(read)
print(f"✅ Recovery redirects: no Group A or Group B phrase in {judged}.")
PYREDIRECTS

case "$STATUS" in
    0) exit 0 ;;
    1)
        echo -e "${YELLOW}   Say what happened and what can be done where the question was asked; never send${NC}"
        echo -e "${YELLOW}   anyone to a new chat, topic or thread, « + », /reset or \"start over\" to get it back (carnet#2041),${NC}"
        echo -e "${YELLOW}   nor to their own conversation or another thread to ask again: answer_privately answers it (carnet#2048).${NC}"
        exit 1
        ;;
    *)
        echo -e "${RED}❌ The recovery-redirect scan judged nothing (exit $STATUS): a scan that read nothing is not a pass.${NC}"
        exit 2
        ;;
esac
