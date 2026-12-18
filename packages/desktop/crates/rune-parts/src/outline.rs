//! The outline inside a ```` ```ui ```` fence: one part per line, kids indented under it.
//!
//! The parser never fails. A line it can't place still becomes a node, so a half-written
//! outline draws while it streams; [`crate::check`] is where mistakes become errors.

use std::fmt;

use crate::catalog::{PartSpec, spec};

/// Inline `L{line}` key (`L` plus up to 20 decimal digits for `u64::MAX`), avoiding heap
/// allocations during both `parse_outline` (memo-hit re-parses, `check`) and render.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LineKey {
    buf: [u8; 21],
    start: u8,
}

impl LineKey {
    fn new(mut line: usize) -> Self {
        let mut buf = [0u8; 21];
        let mut start = buf.len();
        loop {
            start -= 1;
            buf[start] = b'0' + (line % 10) as u8;
            line /= 10;
            if line == 0 {
                break;
            }
        }
        start -= 1;
        buf[start] = b'L';
        Self { buf, start: start as u8 }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[usize::from(self.start)..]).unwrap_or("")
    }
}

impl fmt::Debug for LineKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// One line's part: its name and the words after it, split the way the name asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Part {
    /// The first word, as written (an unknown name stays as typed).
    pub name: String,
    /// `{word}` after the name: a tone, `say`'s how, `toggle`'s on or off.
    pub tone: Option<String>,
    /// `kv`'s label or `say`'s speaker.
    pub key: String,
    pub text: String,
    /// What follows ` · `, drawn quietly.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub part: Part,
    /// 1-based line in the outline, so keys stay put as lines stream in below.
    pub line: usize,
    /// Leading spaces.
    pub indent: usize,
    /// The line's own hash: a view may reuse what it drew for an unchanged `(line, hash)`.
    pub hash: u64,
    pub kids: Vec<Node>,
    key: LineKey,
}

impl Node {
    pub fn spec(&self) -> Option<&'static PartSpec> {
        spec(&self.part.name)
    }

    /// A stable key within its outline: `L{line}`.
    pub fn key(&self) -> &str {
        self.key.as_str()
    }

    /// Every word the line shows, for counting and for plain text.
    pub fn words(&self) -> String {
        let p = &self.part;
        let (head, sep, text) = match (p.key.is_empty(), p.text.is_empty()) {
            (false, false) => (p.key.as_str(), ": ", p.text.as_str()),
            (false, true) => (p.key.as_str(), "", ""),
            _ => (p.text.as_str(), "", ""),
        };
        let (dot, detail) = if p.detail.is_empty() { ("", "") } else { (" · ", p.detail.as_str()) };
        // One exact-size allocation for every piece.
        [head, sep, text, dot, detail].concat()
    }
}

/// `{word} rest` → (`word`, `rest`).
pub(crate) fn tone_prefix(s: &str) -> (Option<String>, &str) {
    let Some(rest) = s.strip_prefix('{') else { return (None, s) };
    match rest.split_once('}') {
        Some((w, after)) if !w.trim().is_empty() && w.len() <= 32 && !w.contains('{') => (Some(w.trim().to_owned()), after.trim_start()),
        _ => (None, s),
    }
}

fn split_detail(s: &str) -> (String, String) {
    match s.split_once(" · ") {
        Some((t, d)) => (t.trim().to_owned(), d.trim().to_owned()),
        None => (s.trim().to_owned(), String::new()),
    }
}

pub(crate) fn parse_part(line: &str) -> Part {
    let line = line.trim();
    let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
    let rest = rest.trim();
    let mut p = Part { name: name.to_owned(), ..Part::default() };
    match name {
        "say" => {
            let (head, words) = match rest.split_once(": ") {
                Some((h, w)) => (h, w),
                None => match rest.strip_suffix(':') {
                    Some(h) => (h, ""),
                    None => ("", rest),
                },
            };
            let (who, how) = match head.split_once('{') {
                Some((who, how)) => (who.trim(), Some(how.trim_end().trim_end_matches('}').trim().to_owned())),
                None => (head.trim(), None),
            };
            p.key = who.to_owned();
            p.tone = how.filter(|h| !h.is_empty());
            p.text = words.trim().to_owned();
        }
        "kv" => {
            let (label, value) = rest.split_once(':').unwrap_or((rest, ""));
            let (tone, value) = tone_prefix(value.trim());
            p.key = label.trim().to_owned();
            p.tone = tone;
            (p.text, p.detail) = split_detail(value);
        }
        "chips" | "tools" => p.text = rest.to_owned(),
        _ => {
            let (tone, rest) = tone_prefix(rest);
            p.tone = tone;
            (p.text, p.detail) = split_detail(rest);
        }
    }
    p
}

/// FNV-1a: the same on every target, so a cache keyed by it survives Wasm and native alike.
pub(crate) fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// Leading width, a tab counting as two spaces.
pub(crate) fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 2 } else { 1 }).sum()
}

pub fn parse_outline(src: &str) -> Vec<Node> {
    let lines: Vec<(usize, usize, &str)> = src
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| (i + 1, indent_of(l), l))
        .collect();
    fn take(lines: &[(usize, usize, &str)], at: &mut usize, depth: usize) -> Vec<Node> {
        let mut out = Vec::new();
        while let Some(&(line, indent, raw)) = lines.get(*at).filter(|l| l.1 >= depth) {
            *at += 1;
            let kids = match lines.get(*at) {
                Some(&(_, next, _)) if next > indent => take(lines, at, next),
                _ => Vec::new(),
            };
            out.push(Node { part: parse_part(raw), line, indent, hash: hash(raw), kids, key: LineKey::new(line) });
        }
        out
    }
    take(&lines, &mut 0, 0)
}

/// The outline as indented plain lines: what a screen reader, a notification or a word count sees.
pub fn to_plain(nodes: &[Node]) -> String {
    fn walk(out: &mut String, nodes: &[Node], depth: usize) {
        for n in nodes {
            let w = n.words();
            if !w.is_empty() {
                for _ in 0..depth {
                    out.push_str("  ");
                }
                out.push_str(&w);
                out.push('\n');
            }
            walk(out, &n.kids, depth + usize::from(!w.is_empty()));
        }
    }
    let mut out = String::new();
    walk(&mut out, nodes, 0);
    out
}
