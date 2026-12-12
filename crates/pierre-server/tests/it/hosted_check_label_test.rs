// ABOUTME: Every hosted `.check` label holds one input and one element wrapping its text, never loose text runs
// ABOUTME: Scans every crate's templates and the string literals of its src/ so a new template or emitter is covered unasked
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The hosted sheet hangs a `.check` label's text 28px from its edge and sets
//! the box in that indent; the element wrapping the text (`.check > span`) is
//! the label's text block. A label whose text sits loose beside the input —
//! `<input …> {{LABEL}}` — is the shape that, under a flex-row sheet, drew a
//! sentence with two links as five columns on a phone and pushed the checkbox
//! off the page (the French OAuth accept page, carnet#1081's page). Every label
//! wraps its text in one element; this test holds every site to it, the
//! templates and the Rust that writes labels alike.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::fs;
use std::path::{Path, PathBuf};

/// The labels this repository carries today: a walker that finds fewer is broken.
const KNOWN_CHECK_LABELS: usize = 11;

/// The labels written by Rust rather than a template, counted on their own so a
/// lexer that stops reading literals cannot hide behind the templates' count.
const KNOWN_RUST_CHECK_LABELS: usize = 3;

/// Each crate's hosted templates, under the crate's own directory (never the
/// repository's top-level `templates/`, which no hosted page reads).
const CRATE_TEMPLATES: &str = "templates";

/// Each crate's sources, under the crate's own directory.
const CRATE_SOURCES: &str = "src";

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("pierre-server sits under crates/")
        .to_path_buf()
}

fn files_under(dir: &Path, extension: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, extension, found);
        } else if path.extension().is_some_and(|ext| ext == extension) {
            found.push(path);
        }
    }
}

/// Every crate's `templates/*.html`.
fn hosted_templates() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(crates_dir())
        .expect("crates/ is readable")
        .flatten()
    {
        files_under(&entry.path().join(CRATE_TEMPLATES), "html", &mut found);
    }
    found
}

/// Every crate's `src/**/*.rs` — never `tests/`, whose assertions quote
/// fragments of a label on purpose.
fn rust_sources() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(crates_dir())
        .expect("crates/ is readable")
        .flatten()
    {
        files_under(&entry.path().join(CRATE_SOURCES), "rs", &mut found);
    }
    found
}

/// The text of every string literal in a Rust file, concatenated in order.
///
/// A label is often written across literals — `concat!` pieces, a `format!`
/// string — so the markup is read the way the program assembles it, not as
/// the source spells it.
fn string_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        let ident_before =
            at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        if source[at..].starts_with("//") {
            at = source[at..].find('\n').map_or(bytes.len(), |end| at + end);
        } else if source[at..].starts_with("/*") {
            at = source[at + 2..]
                .find("*/")
                .map_or(bytes.len(), |end| at + 2 + end + 2);
        } else if byte == b'r' && (!ident_before || bytes[at - 1] == b'b') {
            let hashes = source[at + 1..].bytes().take_while(|b| *b == b'#').count();
            if bytes.get(at + 1 + hashes) == Some(&b'"') {
                let open = at + 1 + hashes + 1;
                let close = format!("\"{}", "#".repeat(hashes));
                let end = source[open..]
                    .find(&close)
                    .map_or(bytes.len(), |end| open + end);
                out.push_str(&source[open..end]);
                at = end + close.len();
            } else {
                at += 1;
            }
        } else if byte == b'"' {
            at += 1;
            while at < bytes.len() && bytes[at] != b'"' {
                if bytes[at] == b'\\' {
                    match bytes.get(at + 1) {
                        Some(b'"') => out.push('"'),
                        Some(b'n') => out.push('\n'),
                        Some(b'\\') => out.push('\\'),
                        Some(b'\n') => {
                            // A line continuation drops the newline and the indent after it.
                            at += 2;
                            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                                at += 1;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    at += 2;
                } else {
                    let ch = source[at..].chars().next().expect("in bounds");
                    out.push(ch);
                    at += ch.len_utf8();
                }
            }
            at += 1;
        } else if byte == b'\'' {
            // A char literal ('x', '\'', '"') is skipped whole; a lifetime is one quote.
            // The escaped character (at + 2) may itself be a quote, so the
            // closing quote is searched for after it.
            if bytes.get(at + 1) == Some(&b'\\') {
                at = source[at + 3..]
                    .find('\'')
                    .map_or(bytes.len(), |end| at + 3 + end + 1);
            } else {
                let width = source[at + 1..].chars().next().map_or(0, char::len_utf8);
                at += if bytes.get(at + 1 + width) == Some(&b'\'') {
                    width + 2
                } else {
                    1
                };
            }
        } else {
            at += source[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

fn skip_space(markup: &str, at: usize) -> usize {
    markup[at..]
        .find(|c: char| !c.is_whitespace())
        .map_or(markup.len(), |offset| at + offset)
}

/// Whether an opening tag's `class` attribute carries the `check` token.
fn is_check_label(open_tag: &str) -> bool {
    let Some(start) = open_tag.find("class=\"") else {
        return false;
    };
    let value = &open_tag[start + 7..];
    value[..value.find('"').unwrap_or(value.len())]
        .split_whitespace()
        .any(|class| class == "check")
}

/// The end of the element whose opening tag starts at `at`, past its closing tag.
fn element_end(markup: &str, at: usize) -> Option<usize> {
    let name: String = markup[at + 1..]
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    if name.is_empty() {
        return None;
    }
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut depth = 0usize;
    let mut cursor = at;
    loop {
        let next_open = markup[cursor..].find(&open).map(|o| cursor + o);
        let next_close = markup[cursor..].find(&close).map(|c| cursor + c)?;
        match next_open {
            Some(o) if o < next_close => {
                depth += 1;
                cursor = o + open.len();
            }
            _ => {
                depth -= 1;
                cursor = next_close + close.len();
                if depth == 0 {
                    return Some(cursor);
                }
            }
        }
    }
}

/// Whether a label's content, from after its opening tag, is one input then
/// exactly one element, then `</label>`.
fn label_is_well_formed(markup: &str, content: usize) -> bool {
    let at = skip_space(markup, content);
    if !markup[at..].starts_with("<input") {
        return false;
    }
    let Some(input_end) = markup[at..].find('>').map(|end| at + end + 1) else {
        return false;
    };
    let at = skip_space(markup, input_end);
    if !markup[at..].starts_with('<') || markup[at..].starts_with("</") {
        return false;
    }
    let Some(element) = element_end(markup, at) else {
        return false;
    };
    markup[skip_space(markup, element)..].starts_with("</label>")
}

/// Each `.check` label in `markup`: whether it is well formed, and a snippet.
fn check_labels(markup: &str) -> Vec<(bool, String)> {
    let mut labels = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = markup[cursor..].find("<label") {
        let start = cursor + offset;
        let Some(tag_end) = markup[start..].find('>').map(|end| start + end + 1) else {
            break;
        };
        if is_check_label(&markup[start..tag_end]) {
            let snippet_end = markup[start..]
                .find("</label>")
                .map_or(markup.len(), |end| start + end + "</label>".len());
            labels.push((
                label_is_well_formed(markup, tag_end),
                markup[start..snippet_end].to_owned(),
            ));
        }
        cursor = tag_end;
    }
    labels
}

#[test]
fn every_hosted_check_label_wraps_its_text_in_one_element() {
    let mut seen = 0;
    let mut seen_in_rust = 0;
    let mut violations = Vec::new();

    // A scanner over a catalogue: the templates and the literals that emit
    // labels are the data under test, and no single build renders them all.
    for path in hosted_templates() {
        let markup = fs::read_to_string(&path).expect("template is readable");
        for (ok, snippet) in check_labels(&markup) {
            seen += 1;
            if !ok {
                violations.push(format!("{}: {snippet}", path.display()));
            }
        }
    }
    for path in rust_sources() {
        let source = fs::read_to_string(&path).expect("source is readable");
        if !source.contains("class=\"check") && !source.contains("class=\\\"check") {
            continue;
        }
        for (ok, snippet) in check_labels(&string_literals(&source)) {
            seen += 1;
            seen_in_rust += 1;
            if !ok {
                violations.push(format!("{}: {snippet}", path.display()));
            }
        }
    }

    assert!(
        seen >= KNOWN_CHECK_LABELS,
        "found {seen} .check labels, expected at least {KNOWN_CHECK_LABELS}: the walk is broken"
    );
    assert!(
        seen_in_rust >= KNOWN_RUST_CHECK_LABELS,
        "found {seen_in_rust} .check labels in Rust, expected at least {KNOWN_RUST_CHECK_LABELS}"
    );
    assert!(
        violations.is_empty(),
        "a .check label must hold one input then ONE element wrapping its text \
         (`<input …> <span>…</span>`): the sheet styles that element as the \
         label's text block, and loose text and links beside the input once ran \
         off a phone's screen\n{}",
        violations.join("\n")
    );
}

#[test]
fn the_label_check_refuses_loose_text_and_accepts_one_wrapper() {
    let loose = r#"<label class="check"><input type="checkbox"> I accept the <a href="/t">Terms</a></label>"#;
    let wrapped = r#"<label class="check"><input type="checkbox"> <span>I accept the <a href="/t">Terms</a></span></label>"#;
    let two =
        r#"<label class="check"><input type="checkbox"> <span>a</span><span>b</span></label>"#;
    let nested = r#"<label class="check standing-policy"><input type="radio"> <span>a <span>b</span></span></label>"#;
    let other = r#"<label class="checkbox"><input type="checkbox"> loose</label>"#;

    assert_eq!(
        check_labels(loose),
        vec![(false, loose.to_owned())],
        "a label with loose text beside its input must be refused"
    );
    assert_eq!(
        check_labels(wrapped),
        vec![(true, wrapped.to_owned())],
        "a label wrapping its text and links in one span must be accepted"
    );
    assert_eq!(
        check_labels(two),
        vec![(false, two.to_owned())],
        "a label with two elements after its input must be refused"
    );
    assert_eq!(
        check_labels(nested),
        vec![(true, nested.to_owned())],
        "one wrapper holding a nested element is one element, and `check` is read as a class token"
    );
    assert!(
        check_labels(other).is_empty(),
        "a class that only starts with `check` is not a .check label"
    );
}

#[test]
fn literals_are_read_as_the_program_assembles_them() {
    let source = concat!(
        "// a comment with \"<label class=\\\"check\\\">\"\n",
        "let a = '\"'; let q = ['\\'','\"']; fn f<'a>(x: &'a str) {}\n",
        "format!(concat!(r#\"<label class=\"check\"><input> \"#,\n",
        "    r#\"<span>{x}</span></label>\"#), x = \"y\");\n",
    );
    let literals = string_literals(source);
    assert_eq!(
        literals,
        r#"<label class="check"><input> <span>{x}</span></label>y"#,
        "comments, char literals and lifetimes are skipped; raw and plain literals are read in order"
    );
}
