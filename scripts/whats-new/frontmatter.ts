// ABOUTME: Tiny YAML-frontmatter reader and byte-preserving key rewriter for the vault's What's New notes
// ABOUTME: Flat keys only: scalars, inline lists, block lists and `{}`; no YAML dependency

export type FmValue = string | string[];

export interface Note {
  /** Frontmatter keys in file order. */
  data: Record<string, FmValue>;
  /** Everything after the closing `---` line. */
  body: string;
}

const FENCE = /^---[ \t\r]*$/;
const KEY_LINE = /^([A-Za-z_][\w-]*):(?:[ \t]+(.*)|[ \t]*)$/;

/** Index of the closing fence, `null` when the note has no frontmatter. */
function closingFence(lines: string[]): number | null {
  if (lines.length === 0 || !FENCE.test(lines[0])) return null;
  for (let i = 1; i < lines.length; i++) {
    if (FENCE.test(lines[i])) return i;
  }
  return null;
}

function stripComment(raw: string): string {
  let quote: string | null = null;
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i];
    if (quote) {
      if (c === quote) quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === "#" && (i === 0 || /\s/.test(raw[i - 1]))) {
      return raw.slice(0, i);
    }
  }
  return raw;
}

function unquote(raw: string): string {
  const s = raw.trim();
  if (s.length >= 2 && ((s[0] === '"' && s.at(-1) === '"') || (s[0] === "'" && s.at(-1) === "'"))) {
    return s.slice(1, -1);
  }
  return s;
}

function splitInline(inner: string): string[] {
  const items: string[] = [];
  let cur = "";
  let quote: string | null = null;
  for (const c of inner) {
    if (quote) {
      cur += c;
      if (c === quote) quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
      cur += c;
    } else if (c === ",") {
      items.push(cur);
      cur = "";
    } else {
      cur += c;
    }
  }
  items.push(cur);
  return items.map(unquote).filter((s) => s !== "");
}

function parseValue(raw: string): FmValue {
  const s = stripComment(raw).trim();
  // `[[wikilink]]` unquoted is a scalar, not a list.
  if (s.startsWith("[") && s.endsWith("]") && !s.startsWith("[[")) return splitInline(s.slice(1, -1));
  if (s === "{}") return "";
  return unquote(s);
}

function isBlockItem(line: string): boolean {
  return /^\s*-\s/.test(line);
}

export function parseNote(text: string): Note {
  const lines = text.split("\n");
  const end = closingFence(lines);
  if (end === null) return { data: {}, body: text };
  const data: Record<string, FmValue> = {};
  for (let i = 1; i < end; i++) {
    const m = KEY_LINE.exec(lines[i].replace(/\r$/, ""));
    if (!m) continue;
    const key = m[1];
    const rest = m[2] ?? "";
    if (stripComment(rest).trim() === "") {
      const items: string[] = [];
      let j = i + 1;
      while (j < end && isBlockItem(lines[j])) {
        items.push(unquote(stripComment(lines[j].replace(/^\s*-\s+/, "")).trim()));
        j++;
      }
      data[key] = items.length > 0 ? items : "";
      i = j - 1;
    } else {
      data[key] = parseValue(rest);
    }
  }
  return { data, body: lines.slice(end + 1).join("\n") };
}

export function asList(v: FmValue | undefined): string[] {
  if (v === undefined || v === "") return [];
  return Array.isArray(v) ? v : [v];
}

export function asString(v: FmValue | undefined): string {
  if (v === undefined) return "";
  return Array.isArray(v) ? v.join(", ") : v;
}

/** Render a string as a double-quoted YAML scalar. */
export function quoted(value: string): string {
  return `"${value.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

/**
 * Set top-level frontmatter keys. `values` holds rendered YAML (`sent`, `"[[x]]"`). An existing
 * key keeps its position (a block list under it is replaced); a missing key is appended before
 * the closing fence. Every other byte of the note is untouched.
 */
export function setKeys(text: string, values: Record<string, string>): string {
  const lines = text.split("\n");
  const end = closingFence(lines);
  if (end === null) throw new Error("note has no frontmatter to rewrite");
  const eol = lines[0].endsWith("\r") ? "\r" : "";
  const pending = new Map(Object.entries(values));
  const out: string[] = [lines[0]];
  for (let i = 1; i < end; i++) {
    const m = KEY_LINE.exec(lines[i].replace(/\r$/, ""));
    const key = m?.[1];
    if (m && key !== undefined && pending.has(key)) {
      let j = i + 1;
      if (stripComment(m[2] ?? "").trim() === "") {
        while (j < end && isBlockItem(lines[j])) j++;
      }
      out.push(`${key}: ${pending.get(key)}${eol}`);
      pending.delete(key);
      i = j - 1;
    } else {
      out.push(lines[i]);
    }
  }
  for (const [key, value] of pending) out.push(`${key}: ${value}${eol}`);
  return [...out, ...lines.slice(end)].join("\n");
}
