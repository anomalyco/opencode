//! A Markdown file's leading YAML frontmatter, split off as Desktop's artifact view does
//! (`packages/gui-plugins/src/file/artifact.ts` `splitFrontmatter`) so the closing `---` doesn't
//! render as a setext heading: top-level `key: value` entries show as a quiet list of properties
//! above the text (`artifact-view.tsx` `ArtifactProperties`), and frontmatter this reader can't
//! split stays in the body as a fenced `yaml` code block.

use std::borrow::Cow;

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use rune::{Cursor, El, TextStyle, Tx, col, el, row, text};

use crate::FilesHost;
use crate::markdown::PropertiesShown;

/// One top-level frontmatter entry. `code` marks a nested map or list, shown as its YAML source.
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
    /// fenced `yaml` block when it couldn't be split into properties.
    pub body: Cow<'a, str>,
    /// Where in the file the text after the frontmatter starts (0 without frontmatter).
    pub rest: usize,
}

/// `text` split at its frontmatter, as `splitFrontmatter` does. Empty frontmatter is dropped.
pub fn split(text: &str) -> Split<'_> {
    let Some((yaml, rest)) = block(text) else {
        return Split { properties: None, body: Cow::Borrowed(text), rest: 0 };
    };
    let body = &text[rest..];
    let yaml = normalize_newlines(yaml);
    if yaml.trim().is_empty() {
        return Split { properties: None, body: Cow::Borrowed(body), rest };
    }
    if let Some(properties) = read_properties(&yaml) {
        return Split { properties: Some(properties), body: Cow::Borrowed(body), rest };
    }
    let longest = yaml.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    let block = format!("{fence}yaml\n{yaml}\n{fence}");
    let body = if body.trim().is_empty() { block } else { format!("{block}\n\n{body}") };
    Split { properties: None, body: Cow::Owned(body), rest }
}

fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if !s.contains('\r') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(&s[last..i]);
            out.push('\n');
            i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[last..]);
    Cow::Owned(out)
}

/// The frontmatter's YAML and where the text after it starts: `artifact.ts`'s
/// `/^\uFEFF?---[ \t]*\r?\n(?:([\s\S]*?)\r?\n)??---[ \t]*(?:\r?\n|$)/`, read line by line.
fn block(text: &str) -> Option<(&str, usize)> {
    let s = text.strip_prefix('\u{feff}').unwrap_or(text);
    let open = s.strip_prefix("---")?.trim_start_matches([' ', '\t']);
    let open = open.strip_prefix('\n').or_else(|| open.strip_prefix("\r\n"))?;
    let start = text.len() - open.len();
    let mut at = start;
    for line in text[start..].split_inclusive('\n') {
        let content = match line.strip_suffix('\n') {
            Some(l) => l.strip_suffix('\r').unwrap_or(l),
            None => line,
        };
        if content.strip_prefix("---").is_some_and(|t| t.bytes().all(|b| b == b' ' || b == b'\t')) {
            // The YAML runs to the line break before the closing fence.
            let yaml = &text[start..at];
            let yaml = yaml.strip_suffix('\n').map_or(yaml, |y| y.strip_suffix('\r').unwrap_or(y));
            return Some((yaml, at + line.len()));
        }
        at += line.len();
    }
    None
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
        row()
            .role("listitem")
            .w_full()
            .items_start()
            .gap(24.0)
            .child(text(e.key.clone()).font(PROP).color(p.muted).wrap_anywhere().w(key_w).shrink().min_w(0.0))
            .child(
                text(e.value.clone())
                    .font(if e.code { PROP_CODE } else { PROP })
                    .color(p.text)
                    .wrap_anywhere()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
    });
    let mut out = col().key("artifact-properties").w_full().mb(28.0).child(
        col()
            .w_full()
            .gap(6.0)
            .role("list")
            .label(opencode_i18n::t!("plugin.file.view.properties"))
            .children(rows),
    );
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
