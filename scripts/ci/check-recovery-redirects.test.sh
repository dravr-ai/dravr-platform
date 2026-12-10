#!/usr/bin/env bash
# ABOUTME: Fixture test for check-recovery-redirects.sh — each locale's Group A and Group B phrase fails, split by a `\` continuation too,
# ABOUTME: while a comment, a #[cfg(test)] literal and a log/assert/expect argument pass; so does a clean tree and corpus
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# An unverified gate is worse than no gate: it reports green forever. Each case
# builds a throwaway platform tree holding the gate and the five crates it reads
# (and, where the case needs one, a contremaitre corpus), runs the gate there
# and asserts on its exit code and its lines. `cargo` is stubbed off PATH: the
# gate asks `cargo metadata` for the pinned corpus, and nothing here needs it.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNDER_TEST="${UNDER_TEST:-$SCRIPT_DIR/check-recovery-redirects.sh}"

failures=0
pass() { echo "  ✅ $1"; }
fail() {
    echo "  ❌ $1"
    failures=$((failures + 1))
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
OUT="$TMP/gate.out"

mkdir -p "$TMP/bin"
printf '#!/bin/sh\nexit 1\n' > "$TMP/bin/cargo"
chmod +x "$TMP/bin/cargo"

# tree <dir> — a platform tree: the gate, the resolver it sources, and the
# five crates it reads, each holding one clean literal.
tree() {
    local root="$1"
    mkdir -p "$root/scripts/ci" "$root/crates/pierre-tool-runtime/src" "$root/crates/pierre-chat-pipeline/src" \
        "$root/crates/pierre-server/src" "$root/crates/pierre-core/src" "$root/crates/pierre-commands/src"
    cp "$UNDER_TEST" "$root/scripts/ci/check-recovery-redirects.sh"
    cp "$SCRIPT_DIR/contremaitre-root.sh" "$root/scripts/ci/contremaitre-root.sh"
    printf 'pub const SAVED: &str = "The plan is saved.";\n' > "$root/crates/pierre-tool-runtime/src/lib.rs"
    printf 'pub const HELD: &str = "Nothing was written onto this account.";\n' > "$root/crates/pierre-chat-pipeline/src/lib.rs"
    printf 'pub const READ: &str = "This conversation is read here.";\n' > "$root/crates/pierre-server/src/lib.rs"
    printf 'pub const NOTE: &str = "The member can be answered privately.";\n' > "$root/crates/pierre-core/src/lib.rs"
    printf 'pub const DONE: &str = "Your walk is open in Home.";\n' > "$root/crates/pierre-commands/src/lib.rs"
    echo "$root"
}

# corpus <dir> — a contremaitre tree: one clean system prompt, one clean agent
# prompt and one clean tool overlay.
corpus() {
    local cm="$1"
    mkdir -p "$cm/tools" "$cm/prompts/system" "$cm/prompts/agents/demo"
    printf '# System\n\nAnswer from what the athlete shared.\n' > "$cm/prompts/system/demo.md"
    printf '# Démo\n\nRéponds à partir de ce que la personne a partagé.\n' > "$cm/prompts/agents/demo/fr.md"
    printf 'description: Answer the person in their own words.\n' > "$cm/tools/demo.yaml"
    echo "$cm"
}

run() { # <root> [gate args...] — prints the gate's exit code; its output lands in $OUT
    local root="$1" code=0
    shift
    ( cd "$root" && PATH="$TMP/bin:$PATH" ./scripts/ci/check-recovery-redirects.sh ${1+"$@"} ) >"$OUT" 2>&1 || code=$?
    echo "$code"
}

expect_exit() { # <label> <actual> <expected>
    if [ "$2" = "$3" ]; then pass "$1"; else
        fail "$1 (exit $2, expected $3)"
        sed 's/^/      /' "$OUT"
    fi
}

expect_output() { # <label> <literal the last run must print>
    if grep -qF -- "$2" "$OUT"; then pass "$1"; else
        fail "$1 (output is missing: $2)"
        sed 's/^/      /' "$OUT"
    fi
}

expect_absent() { # <label> <literal the last run must NOT print>
    if grep -qF -- "$2" "$OUT"; then
        fail "$1 (output carries: $2)"
        sed 's/^/      /' "$OUT"
    else pass "$1"; fi
}

echo "==== check-recovery-redirects.sh fixture test ===="

# 0. The script parses under /bin/bash, the shell its shebang names and the one
# pre-push runs it with: on a Mac that is bash 3.2, which rejects a heredoc
# holding an unpaired quote where bash 5 accepts it.
if /bin/bash -n "$UNDER_TEST" 2>"$OUT"; then
    pass "the script parses under /bin/bash"
else
    fail "the script parses under /bin/bash"
    sed 's/^/      /' "$OUT"
fi

CORPUS="$(corpus "$TMP/corpora/clean")"

# 1. A clean tree and a clean corpus pass, and say what they read.
root="$(tree "$TMP/trees/clean")"
expect_exit "a clean tree and corpus pass" "$(run "$root" --contremaitre-root "$CORPUS")" 0
expect_output "the pass counts the literals and prompts it read" \
    "no Group A or Group B phrase in 5 Rust literals in 5 files and 3 contremaitre prompts"

# 2. Each locale's phrases fail, each printed as file:line, the phrase and its
#    locale. The text is written as a Rust string body, escapes included.
PHRASES="$(tree "$TMP/trees/phrases")"
phrase() { # <text as a Rust string body> <the line the gate must print>
    printf '// A tool result the agent reads.\npub const TEXT: &str = "%s";\n' "$1" \
        > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
    local code
    code="$(run "$PHRASES" --contremaitre-root "$CORPUS")"
    expect_exit "fails: $1" "$code" 1
    expect_output "names it: $2" "crates/pierre-tool-runtime/src/lib.rs:2: $2"
}
phrase 'Start a new topic to write it.' '"new topic" [en: new topic/chat/conversation/thread]'
phrase 'Open a new chat for that.' '"new chat" [en: new topic/chat/conversation/thread]'
phrase 'Begin a fresh conversation.' '"fresh conversation" [en: new topic/chat/conversation/thread]'
phrase 'Start a new thread for it.' '"new thread" [en: new topic/chat/conversation/thread]'
phrase 'Press + to talk to one on its own.' '"Press +" [en: press/tap +]'
phrase 'Use the + button beside the chat.' '"+ button" [en: the + button]'
phrase 'You can start over from the beginning.' '"start over" [en: start over]'
phrase 'Send /reset to clear it.' '"/reset" [all: /reset as advice]'
phrase 'Use the « + » beside the chat.' '"« + »" [all: « + »]'
phrase 'Start one from the \"+\" beside the chat.' '""+"" [all: a quoted +]'
phrase 'Ouvre un nouveau sujet pour ça.' '"nouveau sujet" [fr: nouveau sujet/fil/nouvelle conversation]'
phrase 'Démarre une nouvelle conversation.' '"nouvelle conversation" [fr: nouveau sujet/fil/nouvelle conversation]'
phrase 'Ouvre un nouveau fil pour ça.' '"nouveau fil" [fr: nouveau sujet/fil/nouvelle conversation]'
phrase 'Lance un nouveau thread.' '"nouveau thread" [fr: nouveau sujet/fil/nouvelle conversation]'
phrase 'Crée de nouveaux sujets pour ça.' '"nouveaux sujets" [fr: nouveau sujet/fil/nouvelle conversation]'
phrase 'Appuie sur + pour lui parler.' '"Appuie sur +" [fr: appuie sur +]'
phrase 'Il faut repartir de zéro.' '"repartir de zéro" [fr: recommencer]'
phrase 'Abre un nuevo chat.' '"nuevo chat" [es: nuevo tema/chat/hilo/conversación]'
phrase 'Inicia una conversación nueva.' '"conversación nueva" [es: nuevo tema/chat/hilo/conversación]'
phrase 'Abre un nuevo hilo.' '"nuevo hilo" [es: nuevo tema/chat/hilo/conversación]'
phrase 'Abre un nuevo thread.' '"nuevo thread" [es: nuevo tema/chat/hilo/conversación]'
phrase 'Pulsa + para hablar con él.' '"Pulsa +" [es: pulsa +]'
phrase 'Tendrás que empezar de nuevo.' '"empezar de nuevo" [es: empezar de nuevo]'
phrase 'Starte ein neues Thema dafür.' '"neues Thema" [de: neues Thema/neuer Chat/Thread]'
phrase 'Öffne eine neue Unterhaltung.' '"neue Unterhaltung" [de: neues Thema/neuer Chat/Thread]'
phrase 'Starte einen neuen Thread.' '"neuen Thread" [de: neues Thema/neuer Chat/Thread]'
phrase 'Beginne einen neuen Faden.' '"neuen Faden" [de: neues Thema/neuer Chat/Thread]'
phrase 'Öffne neue Fäden dafür.' '"neue Fäden" [de: neues Thema/neuer Chat/Thread]'
phrase 'Tippe auf + um zu schreiben.' '"Tippe auf +" [de: tippe auf +]'
phrase 'Fang von vorne an.' '"Fang von vorne" [de: von vorne anfangen]'
phrase 'Abre um novo tópico.' '"novo tópico" [pt: novo tópico/fio/nova conversa]'
phrase 'Começa uma conversa nova.' '"conversa nova" [pt: novo tópico/fio/nova conversa]'
phrase 'Abre um novo fio.' '"novo fio" [pt: novo tópico/fio/nova conversa]'
phrase 'Abre um novo thread.' '"novo thread" [pt: novo tópico/fio/nova conversa]'
phrase 'Carrega em + para falar com ele.' '"Carrega em +" [pt: toca em +]'
phrase 'Tens de começar de novo.' '"começar de novo" [pt: começar de novo]'

# 2c. Group B (carnet#2048): a conversation or thread of their own, or another
#     thread, to ask again in — noun-first forms included.
phrase 'Tell them to ask in their own conversation with Dravr.' '"own conversation" [en: Group B: own conversation/thread]'
phrase 'Ask from your own thread about the athlete.' '"own thread" [en: Group B: own conversation/thread]'
phrase 'Open another thread for that athlete.' '"another thread" [en: Group B: another thread]'
phrase 'Demande-le dans ta propre conversation.' '"propre conversation" [fr: Group B: propre conversation/fil]'
phrase 'Ouvre son propre fil depuis le groupe.' '"propre fil" [fr: Group B: propre conversation/fil]'
phrase 'Va dans un autre fil.' '"autre fil" [fr: Group B: un autre fil]'
phrase 'Pregunta en tu propia conversación.' '"propia conversación" [es: Group B: propia conversación/propio hilo]'
phrase 'Desde la conversación propia del entrenador.' '"conversación propia" [es: Group B: propia conversación/propio hilo]'
phrase 'Abre otro hilo para eso.' '"otro hilo" [es: Group B: otro hilo]'
phrase 'Frag in deiner eigenen Unterhaltung.' '"eigenen Unterhaltung" [de: Group B: eigene Unterhaltung/eigener Verlauf]'
phrase 'Öffne einen anderen Thread dafür.' '"anderen Thread" [de: Group B: ein anderer Thread]'
phrase 'Pergunta na tua própria conversa.' '"própria conversa" [pt: Group B: própria conversa/próprio tópico]'
phrase 'Revê a partir da conversa do próprio treinador.' '"conversa do próprio" [pt: Group B: própria conversa/próprio tópico]'
phrase 'Abre outro tópico para isso.' '"outro tópico" [pt: Group B: outro tópico/fio]'

# 2d. Words of one's own that name no place pass.
printf 'pub const TEXT: &str = "Quote them in their own words, in Dravr%s own app, from their own account.";\n' "\x27s" \
    > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "own words, Dravr's own app and their own account pass" "$(run "$PHRASES" --contremaitre-root "$CORPUS")" 0

# 2e. pierre-core and pierre-commands are read for Group B; a command naming
#     itself there (the /reset handler) is not Group A advice.
printf 'pub const ERR: &str = "/reset needs a conversation to rotate away from";\n' > "$PHRASES/crates/pierre-commands/src/lib.rs"
expect_exit "a command naming itself in pierre-commands passes" "$(run "$PHRASES" --contremaitre-root "$CORPUS")" 0
printf 'pub const SAVED: &str = "The plan is saved.";\n' > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
printf 'pub const NOTE: &str = "They can ask in their own conversation.";\n' > "$PHRASES/crates/pierre-core/src/lib.rs"
printf 'pub const DONE: &str = "Run it in another thread.";\n' > "$PHRASES/crates/pierre-commands/src/lib.rs"
expect_exit "fails: a pierre-core and a pierre-commands text" "$(run "$PHRASES" --contremaitre-root "$CORPUS")" 1
expect_output "names the pierre-core text" 'crates/pierre-core/src/lib.rs:1: "own conversation" [en: Group B: own conversation/thread]'
expect_output "names the pierre-commands text" 'crates/pierre-commands/src/lib.rs:1: "another thread" [en: Group B: another thread]'
printf 'pub const NOTE: &str = "The member can be answered privately.";\n' > "$PHRASES/crates/pierre-core/src/lib.rs"
printf 'pub const DONE: &str = "Your walk is open in Home.";\n' > "$PHRASES/crates/pierre-commands/src/lib.rs"

# 2a. A route's answer in pierre-server is read too.
printf 'pub const TEXT: &str = "Start a new conversation in Dravr.";\n' > "$PHRASES/crates/pierre-server/src/lib.rs"
printf 'pub const SAVED: &str = "The plan is saved.";\n' > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
code="$(run "$PHRASES" --contremaitre-root "$CORPUS")"
expect_exit "fails: a route's answer in pierre-server" "$code" 1
expect_output "names it: the route's answer" \
    'crates/pierre-server/src/lib.rs:1: "new conversation" [en: new topic/chat/conversation/thread]'
printf 'pub const READ: &str = "This conversation is read here.";\n' > "$PHRASES/crates/pierre-server/src/lib.rs"

# 2b. A + that is the sign of a number is not the button.
printf 'pub const TEXT: &str = "Press +5 W on the next interval.";\n' > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "a signed number is not the + button" "$(run "$PHRASES" --contremaitre-root "$CORPUS")" 0
printf 'pub const TEXT: &str = "The /reset-password page changes it.";\n' > "$PHRASES/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "a path that only begins with /reset is not the command" "$(run "$PHRASES" --contremaitre-root "$CORPUS")" 0

# 3. A phrase split by a `\` line continuation is joined as rustc joins it, and
#    reported on the line where it starts — in the second crate the gate reads.
root="$(tree "$TMP/trees/continuation")"
cat > "$root/crates/pierre-chat-pipeline/src/lib.rs" <<'RS'
pub fn refusal(tool_name: &str) -> String {
    format!(
        "'{tool_name}' is not available in this topic. Start a new \
         topic to write it."
    )
}
RS
expect_exit "a continuation-split phrase fails" "$(run "$root" --contremaitre-root "$CORPUS")" 1
expect_output "it is reported where it starts" \
    'crates/pierre-chat-pipeline/src/lib.rs:3: "new topic" [en: new topic/chat/conversation/thread]'

# 4. What no reader of the running server receives passes: comments of every
#    kind, log/tracing/assert/panic arguments, an .expect( message, a
#    #[cfg(test)] item and the trailing test module — and a bare "/reset" is the
#    command's name, not advice.
root="$(tree "$TMP/trees/excluded")"
cat > "$root/crates/pierre-tool-runtime/src/lib.rs" <<'RS'
//! Start a new topic, says this module doc.
/// Start a new topic, says this doc comment.
// Start a new topic, says this comment.
/* Start a new topic, says this block /* nested */ comment. */
pub fn run(x: Option<u32>) -> &'static str {
    tracing::info!(reason = "start a new topic", "Start a new topic");
    warn!("start over");
    debug_assert!(x.is_some(), "press + to start over");
    assert_eq!(1, 1, "Start a new topic");
    let value = x.expect("start a new conversation");
    if value == 0 {
        panic!("start a new topic");
    }
    "The plan is saved."
}

pub const COMMAND: &str = "/reset";

#[cfg(test)]
mod tests {
    #[test]
    fn says() {
        let text = "Start a new topic to write it.";
        assert!(!text.is_empty());
    }
}
RS
expect_exit "comments, log/assert/expect arguments and the test module pass" "$(run "$root" --contremaitre-root "$CORPUS")" 0
expect_absent "none of them is reported" "lib.rs:"

# 4b. A #[cfg(test)] item excludes itself, not what follows it.
root="$(tree "$TMP/trees/after_test_item")"
cat > "$root/crates/pierre-tool-runtime/src/lib.rs" <<'RS'
#[cfg(test)]
fn helper() -> &'static str {
    "start a new topic"
}

pub const AFTER: &str = "Start a new topic to write it.";
RS
expect_exit "production code after a #[cfg(test)] item is read" "$(run "$root" --contremaitre-root "$CORPUS")" 1
expect_output "the production literal is reported" 'crates/pierre-tool-runtime/src/lib.rs:6: "new topic"'
expect_absent "the test-only literal is not" "crates/pierre-tool-runtime/src/lib.rs:3:"

# 4c. A char literal holding a double quote, a lifetime and a raw string do not
#     derail the lexer: the literal after them is still read.
root="$(tree "$TMP/trees/lexer")"
cat > "$root/crates/pierre-tool-runtime/src/lib.rs" <<'RS'
pub fn quote<'conn>(s: &'conn str) -> (char, &'conn str, &'static str) {
    ('"', s, r#"{"note": "a raw "quoted" string"}"#)
}

pub const AFTER: &str = "Tap the + button.";
RS
expect_exit "a char literal, a lifetime and a raw string do not hide a phrase" "$(run "$root" --contremaitre-root "$CORPUS")" 1
expect_output "the phrase after them is reported" 'crates/pierre-tool-runtime/src/lib.rs:5: "Tap the +" [en: press/tap +]'

# 5. The contremaitre path: a system prompt and an agent prompt, a phrase wrapped
#    across two lines included, are read from the corpus fixture.
cm="$(corpus "$TMP/corpora/redirect")"
printf '# System\n\nWhen a write is held,\ntell them to start a new topic.\n' > "$cm/prompts/system/demo.md"
printf '# Démo\n\nSi rien ne marche, démarre une nouvelle\nconversation.\n' > "$cm/prompts/agents/demo/fr.md"
root="$(tree "$TMP/trees/corpus_hit")"
expect_exit "a redirect in the corpus fails" "$(run "$root" --contremaitre-root "$cm")" 1
expect_output "the system prompt hit names its file and line" \
    "$cm/prompts/system/demo.md:4: \"new topic\" [en: new topic/chat/conversation/thread]"
expect_output "a phrase wrapped across lines is still caught" \
    "$cm/prompts/agents/demo/fr.md:3: \"nouvelle conversation\" [fr: nouveau sujet/fil/nouvelle conversation]"

# 5a. A tool overlay and a prompt outside system/ and agents/ are read too.
cm="$(corpus "$TMP/corpora/overlay")"
printf 'description: >\n  When it cannot be read here, send them to their own\n  thread.\n' > "$cm/tools/demo.yaml"
mkdir -p "$cm/prompts/coaching"
printf 'Ask in another thread.\n' > "$cm/prompts/coaching/demo.md"
root="$(tree "$TMP/trees/overlay_hit")"
expect_exit "a redirect in a tool overlay or another prompt folder fails" "$(run "$root" --contremaitre-root "$cm")" 1
expect_output "the overlay hit, wrapped across lines, names its file and line" \
    "$cm/tools/demo.yaml:2: \"own thread\" [en: Group B: own conversation/thread]"
expect_output "the other prompt folder is read" "$cm/prompts/coaching/demo.md:1: \"another thread\" [en: Group B: another thread]"

# 5b. --contremaitre-only, the way check-contremaitre-sync.sh Check 4 runs it,
#     reads the corpus alone: a Rust phrase is not its business.
printf 'pub const TEXT: &str = "Start a new topic to write it.";\n' > "$root/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "--contremaitre-only fails on the corpus" "$(run "$root" --contremaitre-only --contremaitre-root "$cm")" 1
expect_absent "--contremaitre-only does not read the Rust texts" "crates/pierre-tool-runtime/src/lib.rs"
expect_exit "--contremaitre-only passes a clean corpus over a Rust phrase" \
    "$(run "$root" --contremaitre-only --contremaitre-root "$CORPUS")" 0
expect_output "--contremaitre-only counts prompts only" "no Group A or Group B phrase in 3 contremaitre prompts."

# 6. The corpus resolves the way check-contremaitre-sync.sh resolves it: with
#    no pin to read, a sibling ../dravr-contremaitre checkout.
sib="$TMP/sibling"
corpus "$sib/dravr-contremaitre" >/dev/null
printf 'Tell them to start over.\n' > "$sib/dravr-contremaitre/prompts/system/demo.md"
root="$(tree "$sib/platform")"
expect_exit "the sibling corpus is read with no --contremaitre-root" "$(run "$root")" 1
expect_output "its hit is reported" '../dravr-contremaitre/prompts/system/demo.md:1: "start over" [en: start over]'

# 7. Offline: no corpus resolves. The prompts are skipped with a warning and
#    the Rust texts are still judged; --contremaitre-only would judge nothing.
root="$(tree "$TMP/trees/offline")"
expect_exit "offline, a clean tree passes" "$(run "$root")" 0
expect_output "the skip is said" "contremaitre corpus could not be resolved (offline?)"
expect_output "the Rust half still ran" "no Group A or Group B phrase in 5 Rust literals in 5 files."
printf 'pub const TEXT: &str = "Start a new topic to write it.";\n' > "$root/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "offline, a Rust phrase still fails" "$(run "$root")" 1
expect_exit "offline, --contremaitre-only fails closed" "$(run "$root" --contremaitre-only)" 2

# 8. A scan that verified nothing fails closed.
root="$(tree "$TMP/trees/no_crate")"
rm -rf "$root/crates/pierre-chat-pipeline"
expect_exit "a missing crate fails closed" "$(run "$root" --contremaitre-root "$CORPUS")" 2
expect_output "the missing crate is named" "SCAN-INCOMPLETE: no .rs file under crates/pierre-chat-pipeline/src"
cm="$(corpus "$TMP/corpora/no_system")"
rm -rf "$cm/prompts/system"
root="$(tree "$TMP/trees/no_system")"
expect_exit "a corpus with no system prompts fails closed" "$(run "$root" --contremaitre-root "$cm")" 2
expect_output "the missing prompt directory is named" "SCAN-INCOMPLETE: no prompt (.md, .yaml) under $cm/prompts/system"
cm="$(corpus "$TMP/corpora/no_overlay")"
rm -f "$cm/tools/demo.yaml"
root="$(tree "$TMP/trees/no_overlay")"
expect_exit "a tools folder with no overlay fails closed" "$(run "$root" --contremaitre-root "$cm")" 2
expect_output "the empty tools folder is named" "SCAN-INCOMPLETE: no tool overlay (.yaml) under $cm/tools"
root="$(tree "$TMP/trees/unterminated")"
printf 'pub const TEXT: &str = "never closed;\n' > "$root/crates/pierre-tool-runtime/src/lib.rs"
expect_exit "an unreadable source file fails closed" "$(run "$root" --contremaitre-root "$CORPUS")" 2
expect_output "the unreadable file is named" "SCAN-INCOMPLETE: crates/pierre-tool-runtime/src/lib.rs: unterminated string literal"

if [ "$failures" -gt 0 ]; then
    echo "❌ $failures case(s) failed"
    exit 1
fi
echo "✅ all cases passed"
