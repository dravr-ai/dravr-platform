#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: Finds the server-rendered catalogue keys client code references, and holds the web's keep-list to them
# ABOUTME: Run by check-server-rendered-keys.sh; a key the web build strips must be one no client ever asks for
"""Which server-rendered keys does client code reference?

The web build removes the keys dravr-contremaitre lists in
strings/server-rendered-keys.txt from every catalogue it ships, except the
ones on frontend/scripts/server-rendered-keys.keep.txt. A stripped key a
client asks for renders as the raw key, so this scan and the keep-list must
agree exactly:

  * a listed key client code references must be on the keep-list;
  * a keep-list entry must name a listed key client code references, so the
    list never outgrows the evidence for it;
  * a `prefix.*` entry is for a family the client builds by name, and every
    listed key under it must be referenced.

No parser: the scan looks for key-shaped string literals, wherever they sit,
so a key in a table (`{ title: 'a.b.title' }`), an attribute or a default
counts as much as one inside `t()`. What counts as a reference:

  literal   'a.b.c'                the listed key itself, or its plural stem
  prefix    'a.b.' or 'a.b'        every listed key under it (a key built by
                                   concatenation, or a namespace handed on)
  suffix    '.title'               every listed key ending with it
  template  `a.${x}.c`             every listed key the pattern can spell; an
                                   interpolation stands for one or more
                                   segments. A leading `${name}` is resolved
                                   through `name = '...'` in the same file
                                   when there is one, so `${key}.title` under
                                   `const key = \\`a.${x}\\`` means a.*.title.

Comment lines are dropped first (a line starting with //, * or /*), so prose
naming a key is not a reference. Tests and mocks are not client code.

The web build strips the native-only families too
(frontend/scripts/native-only-keys.txt: catalogue families only the iOS app
renders). With --native and --locales, every key under such a family that
every locale's catalogue carries joins the listed keys, under the same rules.

Usage: server_rendered_key_refs.py --list FILE --keep FILE [--native FILE --locales DIR] DIR...
Prints one line per finding and exits 1; prints REFERENCES AGREE and exits 0
when the keep-list matches what the code references.
"""

import argparse
import json
import os
import re
import sys

SEGMENT = r"[A-Za-z0-9_-]+"
KEY_CHARS = r"[A-Za-z0-9_.-]"
SOURCE_SUFFIXES = (".ts", ".tsx", ".js", ".jsx", ".mjs")
SKIPPED_DIRS = {"node_modules", "__tests__", "__mocks__", "test", "tests", "e2e", "dist", "locales"}

COMMENT_LINE = re.compile(r"^[ \t]*(?://|/\*|\*).*$", re.M)
BACKTICK = "\x60"
# A quoted run of key characters: the closing quote is the opening one, and
# nothing else sits between them, so pairing never depends on parsing the file.
LITERAL = re.compile(r"(['\"" + BACKTICK + r"])(" + KEY_CHARS + r"+)\1")
INTERPOLATION = r"\$\{(?:[^{}" + BACKTICK + r"]|\{[^{}" + BACKTICK + r"]*\})*\}"
TEMPLATE = re.compile(BACKTICK + r"((?:" + KEY_CHARS + r"|" + INTERPOLATION + r")+)" + BACKTICK)
TEMPLATE_PART = re.compile(r"(" + INTERPOLATION + r")")
LEADING_NAME = re.compile(r"\$\{\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*\}")
EXACT = re.compile(SEGMENT + r"(?:\." + SEGMENT + r")+")
PREFIX = re.compile(SEGMENT + r"(?:\." + SEGMENT + r")*\.")
SUFFIX = re.compile(r"(?:\." + SEGMENT + r")+")
# i18next resolves t('a.b', { count }) to a.b_one, a.b_other and the other
# CLDR forms: a client names the stem, the catalogue carries the forms.
PLURAL = re.compile(r"(?:_ordinal)?_(?:zero|one|two|few|many|other)$")
ANY_SEGMENTS = KEY_CHARS + r"+"


def read_entries(path):
    """The non-comment, non-blank lines of a list file, in order."""
    with open(path, encoding="utf8") as handle:
        return [line.strip() for line in handle if line.strip() and not line.lstrip().startswith("#")]


def leaf_keys(tree, prefix=""):
    """Every leaf of a catalogue tree, as a dotted key."""
    for name, value in tree.items():
        dotted = f"{prefix}.{name}" if prefix else name
        if isinstance(value, dict):
            yield from leaf_keys(value, dotted)
        else:
            yield dotted


def native_only_keys(families, locales_dir):
    """{family: [keys]}: the keys under each `family.*` that every locale's catalogue carries."""
    catalogues = []
    for locale in sorted(os.listdir(locales_dir)):
        path = os.path.join(locales_dir, locale, "translation.json")
        if os.path.isfile(path):
            with open(path, encoding="utf8") as handle:
                catalogues.append(set(leaf_keys(json.load(handle))))
    common = set.intersection(*catalogues) if catalogues else set()
    return {family: sorted(key for key in common if key.startswith(family[:-1])) for family in families}


def source_files(roots):
    for root in roots:
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = sorted(d for d in dirnames if d not in SKIPPED_DIRS)
            for name in sorted(filenames):
                if not name.endswith(SOURCE_SUFFIXES) or name.endswith(".d.ts"):
                    continue
                if ".test." in name or ".spec." in name:
                    continue
                yield os.path.join(dirpath, name)


def template_pattern(body, code, depth=0):
    """The regex a key-shaped template can spell, or None when it is not key-shaped."""
    parts = TEMPLATE_PART.split(body)
    static = "".join(parts[0::2])
    if "." not in static or not re.search(r"[A-Za-z0-9_-]", static):
        return None
    out = []
    for index, part in enumerate(parts):
        if index % 2 == 0:
            out.append(re.escape(part))
            continue
        resolved = None
        named = LEADING_NAME.fullmatch(part)
        if named and index == 1 and parts[0] == "" and depth == 0:
            resolved = assigned_pattern(named.group(1), code)
        out.append(resolved or ANY_SEGMENTS)
    return "".join(out)


def assigned_pattern(name, code):
    """What `name = '...'` assigns in this file, as a regex alternation; None when nothing key-shaped."""
    assignment = re.compile(
        r"\b" + re.escape(name) + r"\s*(?::[^=;\n]+)?=\s*(['\"" + BACKTICK + r"])((?:" + KEY_CHARS + r"|" + INTERPOLATION + r")+)\1"
    )
    found = []
    for match in assignment.finditer(code):
        body = match.group(2)
        if "${" in body:
            pattern = template_pattern(body, code, depth=1)
            if pattern:
                found.append(pattern)
        else:
            found.append(re.escape(body))
    return "(?:" + "|".join(found) + ")" if found else None


def scan(roots, listed):
    """{listed key: [(site, how)]} over every client source file, plus the file count."""
    by_stem = {}
    for key in listed:
        if PLURAL.search(key):
            by_stem.setdefault(PLURAL.sub("", key), []).append(key)
    ordered = sorted(listed)
    references = {}
    scanned = 0

    def note(key, path, code, offset, how):
        line = code.count("\n", 0, offset) + 1
        references.setdefault(key, []).append((f"{path}:{line}", how))

    for path in source_files(roots):
        scanned += 1
        with open(path, encoding="utf8") as handle:
            code = COMMENT_LINE.sub("", handle.read())
        for match in LITERAL.finditer(code):
            text = match.group(2)
            if text in listed:
                note(text, path, code, match.start(), "literal")
            for key in by_stem.get(text, ()):
                note(key, path, code, match.start(), f"plural stem '{text}'")
            if PREFIX.fullmatch(text):
                under = text
            elif EXACT.fullmatch(text):
                under = text + "."
            else:
                under = None
            if under:
                for key in ordered:
                    if key.startswith(under):
                        note(key, path, code, match.start(), f"prefix '{text}'")
            if SUFFIX.fullmatch(text):
                for key in ordered:
                    if key.endswith(text):
                        note(key, path, code, match.start(), f"suffix '{text}'")
        for match in TEMPLATE.finditer(code):
            body = match.group(1)
            if "${" not in body:
                continue
            pattern = template_pattern(body, code)
            if not pattern:
                continue
            spelled = re.compile(pattern)
            for key in ordered:
                if spelled.fullmatch(key):
                    note(key, path, code, match.start(), f"template {BACKTICK}{body}{BACKTICK}")
    return references, scanned


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--list", required=True, dest="list_file")
    parser.add_argument("--keep", required=True, dest="keep_file")
    parser.add_argument("--native", dest="native_file")
    parser.add_argument("--locales", dest="locales_dir")
    parser.add_argument("roots", nargs="+")
    args = parser.parse_args()
    if bool(args.native_file) != bool(args.locales_dir):
        parser.error("--native and --locales go together: the families expand against the catalogues")
    # A root that is not there was not scanned: os.walk yields nothing for it.
    absent = [root for root in args.roots if not os.path.isdir(root)]
    if absent:
        print("not a directory: " + ", ".join(absent))
        print("SCAN INCOMPLETE")
        return 1

    listed = set(read_entries(args.list_file))
    native_findings = []
    if args.native_file:
        entries = read_entries(args.native_file)
        # A bare key is reported and expands to nothing: the file names families.
        native_findings += [
            f"NATIVE-ONLY {entry} is not a family: write it as prefix.*" for entry in entries if not entry.endswith(".*")
        ]
        native = native_only_keys([entry for entry in entries if entry.endswith(".*")], args.locales_dir)
        for family, keys in sorted(native.items()):
            if not keys:
                native_findings.append(f"NATIVE-ONLY {family} covers no key every catalogue carries: drop the entry")
            listed.update(keys)
    keep = read_entries(args.keep_file)
    references, scanned = scan(args.roots, listed)

    exact = {entry for entry in keep if not entry.endswith(".*")}
    families = [entry[:-1] for entry in keep if entry.endswith(".*")]

    def kept(key):
        return key in exact or any(key.startswith(family) for family in families)

    findings = list(native_findings)
    for key in sorted(references):
        if kept(key):
            continue
        for site, how in references[key]:
            findings.append(f"ON THE CLIENT {key} {site} ({how})")
    duplicates = sorted({entry for entry in keep if keep.count(entry) > 1})
    findings += [f"KEEP-LIST {entry} is listed twice" for entry in duplicates]
    for entry in sorted(exact):
        if entry not in listed:
            findings.append(f"KEEP-LIST {entry} is not a server-rendered key: the web ships it anyway, drop the entry")
        elif entry not in references:
            findings.append(f"KEEP-LIST {entry} is referenced by no client code: drop the entry so the web stops shipping it")
        elif any(entry.startswith(family) for family in families):
            findings.append(f"KEEP-LIST {entry} is already kept by a family entry: drop one of them")
    for family in sorted(families):
        covered = sorted(key for key in listed if key.startswith(family))
        if not covered:
            findings.append(f"KEEP-LIST {family}* covers no server-rendered key: drop the entry")
        for key in covered:
            if key not in references:
                findings.append(
                    f"KEEP-LIST {family}* keeps {key}, which no client code references: name the referenced keys instead"
                )

    print(f"server-rendered keys: {len(listed)}")
    print(f"files scanned: {scanned}")
    print(f"referenced by client code: {len(references)}")
    print(f"kept for the web: {sum(1 for key in listed if kept(key))}")
    for finding in findings:
        print(finding)
    # A scan that read no list or no source has verified nothing.
    if not listed or not scanned:
        print("SCAN INCOMPLETE")
        return 1
    if findings:
        return 1
    print("REFERENCES AGREE")
    return 0


if __name__ == "__main__":
    sys.exit(main())
