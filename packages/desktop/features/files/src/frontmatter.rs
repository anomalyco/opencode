//! A Markdown file's leading YAML (`---`) or TOML (`+++`) frontmatter, split off as Desktop's
//! artifact view does (`packages/gui-plugins/src/file/artifact.ts` `splitFrontmatter`) so the
//! closing delimiter doesn't render as a setext heading or paragraph: top-level entries show as a
//! quiet list of properties above the text (`artifact-view.tsx` `ArtifactProperties`), and
//! frontmatter this reader can't split stays in the body as a fenced `yaml` or `toml` code block.

use std::borrow::Cow;

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use rune::{Cursor, El, TextStyle, Tx, col, el, row, text};

use crate::FilesHost;
use crate::markdown::PropertiesShown;

/// One top-level frontmatter entry. `code` marks a nested map, inline table, or list, shown in monospace.
pub struct Property {
    pub key: String,
    pub value: String,
    pub code: bool,
}

/// A Markdown file split at its frontmatter.
pub struct Split<'a> {
    /// The frontmatter's entries, when it has any this reader can split.
    pub properties: Option<Vec<Property>>,
    /// The Markdown to render: the text after the frontmatter, led by the frontmatter as a
    /// fenced `yaml` or `toml` block when it couldn't be split into properties.
    pub body: Cow<'a, str>,
    /// Where in the file the text after the frontmatter starts (0 without frontmatter).
    pub rest: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fence {
    Yaml,
    Toml,
}

impl Fence {
    const fn lang(self) -> &'static str {
        match self {
            Self::Yaml => "yaml",
            Self::Toml => "toml",
        }
    }
}

/// `text` split at its frontmatter, as `splitFrontmatter` does. Empty frontmatter is dropped.
pub fn split(text: &str) -> Split<'_> {
    let Some((kind, raw, rest)) = block(text) else {
        return Split { properties: None, body: Cow::Borrowed(text), rest: 0 };
    };
    let body = &text[rest..];
    let raw = normalize_newlines(raw);
    if raw.trim().is_empty() {
        return Split { properties: None, body: Cow::Borrowed(body), rest };
    }
    let parsed = match kind {
        Fence::Yaml => read_properties(&raw),
        Fence::Toml => read_toml_properties(&raw),
    };
    if let Some(properties) = parsed {
        return Split { properties: Some(properties), body: Cow::Borrowed(body), rest };
    }
    let longest = raw.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    let lang = kind.lang();
    let block = format!("{fence}{lang}\n{raw}\n{fence}");
    let body = if body.trim().is_empty() { block } else { format!("{block}\n\n{body}") };
    Split { properties: None, body: Cow::Owned(body), rest }
}

/// `s` with each `\r\n` and lone `\r` as `\n`.
fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if s.contains('\r') { Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n")) } else { Cow::Borrowed(s) }
}

/// Checks whether `line` is `delim` followed only by spaces/tabs.
fn is_fence_line(line: &str, delim: &str) -> bool {
    line.strip_prefix(delim).is_some_and(|t| t.bytes().all(|b| b == b' ' || b == b'\t'))
}

/// The frontmatter's kind (`---` YAML or `+++` TOML), raw block, and byte offset where the body starts.
fn block(text: &str) -> Option<(Fence, &str, usize)> {
    let s = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (kind, delim, open) = s
        .strip_prefix("---")
        .map(|rest| (Fence::Yaml, "---", rest))
        .or_else(|| s.strip_prefix("+++").map(|rest| (Fence::Toml, "+++", rest)))?;
    let open = open.trim_start_matches([' ', '\t']);
    let open = open.strip_prefix('\n').or_else(|| open.strip_prefix("\r\n"))?;
    let start = text.len() - open.len();
    let mut at = start;
    let mut toml_multiline: Option<&'static str> = None;
    for line in text[start..].split_inclusive('\n') {
        let content = match line.strip_suffix('\n') {
            Some(l) => l.strip_suffix('\r').unwrap_or(l),
            None => line,
        };
        if kind == Fence::Toml {
            if let Some(q) = toml_multiline {
                if content.contains(q) {
                    toml_multiline = None;
                }
                at += line.len();
                continue;
            }
            if is_fence_line(content, delim) {
                let raw = &text[start..at];
                let raw = raw.strip_suffix('\n').map_or(raw, |y| y.strip_suffix('\r').unwrap_or(y));
                return Some((kind, raw, at + line.len()));
            }
            if let Some((_, rhs)) = content.split_once('=') {
                let rhs = strip_toml_comment(rhs).trim();
                if rhs.starts_with("\"\"\"") && !(rhs.len() >= 6 && rhs.ends_with("\"\"\"")) {
                    toml_multiline = Some("\"\"\"");
                } else if rhs.starts_with("'''") && !(rhs.len() >= 6 && rhs.ends_with("'''")) {
                    toml_multiline = Some("'''");
                }
            }
        } else if is_fence_line(content, delim) {
            // The YAML runs to the line break before the closing fence.
            let raw = &text[start..at];
            let raw = raw.strip_suffix('\n').map_or(raw, |y| y.strip_suffix('\r').unwrap_or(y));
            return Some((kind, raw, at + line.len()));
        }
        at += line.len();
    }
    None
}

fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in line.char_indices() {
        match quote {
            Some('"') => {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
            }
            _ => match ch {
                '"' | '\'' => quote = Some(ch),
                '#' => return line[..idx].trim_end(),
                _ => {}
            },
        }
    }
    line.trim_end()
}

fn toml_bracket_delta(line: &str) -> i32 {
    let mut delta = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in line.chars() {
        match quote {
            Some('"') => {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
            }
            _ => match ch {
                '"' | '\'' => quote = Some(ch),
                '#' => break,
                '[' | '{' => delta += 1,
                ']' | '}' => delta -= 1,
                _ => {}
            },
        }
    }
    delta
}

fn clean_toml_key(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')).filter(|_| t.len() >= 2) {
        return (!inner.is_empty()).then_some(inner);
    }
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).filter(|_| t.len() >= 2) {
        return (!inner.is_empty()).then_some(inner);
    }
    t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-').then_some(t)
}

fn unescape_toml_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn format_toml_value(raw: &str) -> (String, bool) {
    let v = raw.trim();
    if let Some(inner) = v.strip_prefix("\"\"\"").and_then(|s| s.strip_suffix("\"\"\"")).filter(|_| v.len() >= 6) {
        let decoded = unescape_toml_basic(inner.strip_prefix('\n').unwrap_or(inner));
        let code = decoded.contains('\n');
        return (decoded, code);
    }
    if let Some(inner) = v.strip_prefix("'''").and_then(|s| s.strip_suffix("'''")).filter(|_| v.len() >= 6) {
        let body = inner.strip_prefix('\n').unwrap_or(inner);
        return (body.to_owned(), body.contains('\n'));
    }
    if let Some(inner) = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).filter(|_| v.len() >= 2) {
        let decoded = unescape_toml_basic(inner);
        let code = decoded.contains('\n');
        return (decoded, code);
    }
    if let Some(inner) = v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).filter(|_| v.len() >= 2) {
        return (inner.to_owned(), false);
    }
    if v.starts_with('[') || v.starts_with('{') {
        let compact: String = v.split_whitespace().collect::<Vec<_>>().join(" ");
        return (compact, true);
    }
    (v.to_owned(), false)
}

/// Every top-level / table entry in TOML frontmatter, or `None` when any syntax can't be split cleanly.
fn read_toml_properties(toml: &str) -> Option<Vec<Property>> {
    let lines: Vec<&str> = toml.split('\n').collect();
    let mut out = Vec::new();
    let mut section_prefix = String::new();
    let mut i = 0;

    while i < lines.len() {
        let stripped = strip_toml_comment(lines[i]).trim();
        if stripped.is_empty() {
            i += 1;
            continue;
        }
        if let Some(sec) = stripped
            .strip_prefix("[[")
            .and_then(|s| s.strip_suffix("]]"))
            .or_else(|| stripped.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
        {
            let parts: Vec<&str> = sec.split('.').map(clean_toml_key).collect::<Option<Vec<_>>>()?;
            if parts.is_empty() {
                return None;
            }
            section_prefix = parts.join(".");
            i += 1;
            continue;
        }
        let (raw_key, rhs) = stripped.split_once('=')?;
        let key_parts: Vec<&str> = raw_key.trim().split('.').map(clean_toml_key).collect::<Option<Vec<_>>>()?;
        if key_parts.is_empty() {
            return None;
        }
        let key = if section_prefix.is_empty() {
            key_parts.join(".")
        } else {
            format!("{section_prefix}.{}", key_parts.join("."))
        };
        let mut raw_val = rhs.trim().to_owned();
        if (raw_val.starts_with("\"\"\"") && !(raw_val.len() >= 6 && raw_val.ends_with("\"\"\"")))
            || (raw_val.starts_with("'''") && !(raw_val.len() >= 6 && raw_val.ends_with("'''")))
        {
            let delim = if raw_val.starts_with("\"\"\"") { "\"\"\"" } else { "'''" };
            let start_rhs = lines[i].split_once('=')?.1.trim_start();
            let mut chunks = vec![start_rhs];
            let mut closed = false;
            while i + 1 < lines.len() {
                i += 1;
                chunks.push(lines[i]);
                if lines[i].contains(delim) {
                    closed = true;
                    break;
                }
            }
            if !closed {
                return None;
            }
            let joined = chunks.join("\n");
            let end_pos = joined[3..].find(delim)?;
            let after = strip_toml_comment(&joined[3 + end_pos + 3..]).trim();
            if !after.is_empty() {
                return None;
            }
            raw_val = joined[..3 + end_pos + 3].to_owned();
        } else if (raw_val.starts_with('[') || raw_val.starts_with('{')) && toml_bracket_delta(&raw_val) > 0 {
            let mut balance = toml_bracket_delta(&raw_val);
            let mut chunks = vec![raw_val];
            while balance > 0 && i + 1 < lines.len() {
                i += 1;
                let part = strip_toml_comment(lines[i]).trim();
                if part.is_empty() {
                    continue;
                }
                balance += toml_bracket_delta(part);
                chunks.push(part.to_owned());
            }
            if balance != 0 {
                return None;
            }
            raw_val = chunks.join(" ");
        }
        let (value, code) = format_toml_value(&raw_val);
        out.push(Property { key, value, code });
        i += 1;
    }

    (!out.is_empty()).then_some(out)
}

/// Every top-level entry, or `None` when any line doesn't read as one (`readProperties`).
fn read_properties(yaml: &str) -> Option<Vec<Property>> {
    let lines: Vec<&str> = yaml.split('\n').filter(|l| !l.starts_with('#')).collect();
    // A top-level key starts at column 0; a column-0 "- " item belongs to the key above it.
    let top = |l: &str| {
        let mut c = l.chars();
        match c.next() {
            Some('-') => c.next().is_some_and(|n| !n.is_whitespace()),
            Some(f) => !f.is_whitespace(),
            None => false,
        }
    };
    let starts: Vec<usize> = (0..lines.len()).filter(|&i| top(lines[i])).collect();
    let first = *starts.first()?;
    if lines[..first].iter().any(|l| !l.trim().is_empty()) {
        return None;
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &i)| read_property(lines[i], &lines[i + 1..starts.get(n + 1).copied().unwrap_or(lines.len())]))
        .collect()
}

/// A `#` at the start or after whitespace begins a YAML comment in a plain scalar.
fn has_comment(s: &str) -> bool {
    s.starts_with('#') || s.char_indices().any(|(i, c)| c.is_whitespace() && s[i + c.len_utf8()..].starts_with('#'))
}

/// A block scalar's header (`|`, `>-`, `|2`): `^[|>][+-]?\d?$`, `mark` its first character.
fn scalar_header(value: &str, mark: char) -> bool {
    let Some(rest) = value.strip_prefix(mark) else { return false };
    let rest = rest.strip_prefix(['+', '-']).unwrap_or(rest);
    rest.is_empty() || (rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
}

/// One entry from its `key: value` line and the lines under it (`readProperty`).
fn read_property(head: &str, rest: &[&str]) -> Option<Property> {
    // `^([^\s:][^:]*?):(?:[ \t]+(.*))?$`
    let (key, after) = head.split_once(':')?;
    if key.is_empty() || key.starts_with(char::is_whitespace) {
        return None;
    }
    let value = if after.is_empty() {
        ""
    } else if after.starts_with([' ', '\t']) {
        after.trim()
    } else {
        return None;
    };
    let key = key.to_owned();
    let last = rest.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
    let block = &rest[..last];
    // Only quoted values that close on this line without escapes are read; others fall back to the YAML block.
    if let Some(q) = value.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let inner = value.strip_prefix(q).and_then(|v| v.strip_suffix(q)).filter(|_| value.len() >= 2)?;
        let clean = if q == '"' { !inner.contains(['"', '\\']) } else { !inner.contains('\'') };
        if !clean || !block.is_empty() {
            return None;
        }
        return Some(Property { key, value: inner.to_owned(), code: false });
    }
    if has_comment(value) {
        return None;
    }
    if block.is_empty() {
        return Some(Property { key, value: value.to_owned(), code: false });
    }
    let lead = |l: &str| l.chars().take_while(|c| c.is_whitespace()).count();
    let indent = block.iter().filter(|l| !l.trim().is_empty()).map(|l| lead(l)).min().unwrap_or(0);
    let lines: Vec<String> = block.iter().map(|l| l.chars().skip(indent).collect()).collect();
    if scalar_header(value, '|') {
        return Some(Property { key, value: lines.join("\n"), code: false });
    }
    // Folded (`>`) and plain multi-line scalars read as one line.
    if !value.is_empty() {
        let folded = scalar_header(value, '>');
        if !folded && lines.iter().any(|l| has_comment(l)) {
            return None;
        }
        let head = if folded { "" } else { value };
        let words: Vec<&str> = std::iter::once(head).chain(lines.iter().map(|l| l.trim())).filter(|w| !w.is_empty()).collect();
        return Some(Property { key, value: words.join(" "), code: false });
    }
    Some(Property { key, value: lines.join("\n"), code: true })
}

/// `[data-slot="artifact-properties"]`'s 13 px text on 20 px lines (`artifact-view.css:257-287`).
const PROP: TextStyle = UI.lh(20.0);
/// `dd[data-code]`: a nested map or list in the monospace font at 12 px.
const PROP_CODE: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(20.0);
/// The keys' column at its widest.
const KEY_MAX: f32 = 240.0;

/// The frontmatter's properties above the text (`ArtifactProperties`): muted keys beside their
/// values, a `border-muted` rule 20 below and 28 of room before the text. Frontmatter of more
/// than eight entries shows its first six until the reader asks for the rest.
pub fn view<H: FilesHost + 'static>(p: &Pal, sid: &str, path: &str, all: &[Property], shown: PropertiesShown) -> El {
    let cut = shown == PropertiesShown::First && all.len() > 8;
    let list = if cut { &all[..6] } else { all };
    // `grid-template-columns: minmax(0, max-content) minmax(0, 1fr)`: the keys' column is as wide
    // as the widest key, narrowing only when the row has no room.
    // Capped, so one long key can't crush every value to a sliver.
    let key_w = list.iter().map(|e| rune::text::measure(&e.key, &[], PROP, None).0.ceil()).fold(0.0, f32::max).min(KEY_MAX);
    let rows = list.iter().map(|e| {
        let key = text(e.key.clone()).font(PROP).color(p.muted).wrap_anywhere().w(key_w).shrink().min_w(0.0);
        let value = text(e.value.clone()).font(if e.code { PROP_CODE } else { PROP }).color(p.text).wrap_anywhere().grow(1.0).shrink().min_w(0.0);
        row().role("listitem").w_full().items_start().gap(24.0).child(key).child(value)
    });
    let entries = col().w_full().gap(6.0).role("list").label(opencode_i18n::t!("plugin.file.view.properties")).children(rows);
    let mut out = col().key("artifact-properties").w_full().mb(28.0).child(entries);
    if cut {
        let (sid, path) = (sid.to_owned(), path.to_owned());
        let words = opencode_i18n::t!("plugin.file.view.properties.showAll", count = all.len());
        // `[data-slot="artifact-properties-more"]` (`artifact-view.css:289-307`): muted, the text
        // colour under the pointer, a pointer cursor and a 2 pt ring 2 out.
        out = out.child(
            row()
                .key("artifact-properties-more")
                // A `<button>` in a block: as wide as its words, not the column.
                .self_start()
                .role("button")
                .label(words.clone())
                .mt(10.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .hover_group_focus()
                .focus_default(p)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if let Some(ws) = s.files_mut().sessions.get_mut(&sid) {
                        ws.md.entry(path.clone()).or_default().properties = PropertiesShown::All;
                    }
                })
                .child(text(words).font(PROP).color(p.muted).group_color(p.text)),
        );
    }
    out.child(el().w_full().h(1.0).mt(20.0).fill(p.border_muted))
}
