//! Search-text normalisers: a reply's Markdown as a line of words, and whitespace collapse.

use std::borrow::Cow;

/// Single-pass sink matching `collapse_ws(&out.replace("**", "").replace("__", "").replace('`', "").replace('|', " "))`.
struct PlainSink {
    out: String,
    pending_star: bool,
    pending_under: bool,
    need_space: bool,
}

impl PlainSink {
    fn with_capacity(cap: usize) -> Self {
        Self { out: String::with_capacity(cap), pending_star: false, pending_under: false, need_space: false }
    }

    fn emit_final(&mut self, c: char) {
        if c == '`' {
            return;
        }
        if c == '|' || c.is_whitespace() {
            if !self.out.is_empty() {
                self.need_space = true;
            }
            return;
        }
        if self.need_space {
            self.out.push(' ');
            self.need_space = false;
        }
        self.out.push(c);
    }

    fn emit_after_stars(&mut self, c: char) {
        if c == '_' {
            self.pending_under = !self.pending_under;
            return;
        }
        if self.pending_under {
            self.pending_under = false;
            self.emit_final('_');
        }
        self.emit_final(c);
    }

    fn push_char(&mut self, c: char) {
        if c == '*' {
            self.pending_star = !self.pending_star;
            return;
        }
        if self.pending_star {
            self.pending_star = false;
            self.emit_after_stars('*');
        }
        self.emit_after_stars(c);
    }

    fn push_str(&mut self, s: &str) {
        for c in s.chars() {
            self.push_char(c);
        }
    }

    fn finish(mut self) -> String {
        if self.pending_star {
            self.pending_star = false;
            self.emit_after_stars('*');
        }
        if self.pending_under {
            self.pending_under = false;
            self.emit_final('_');
        }
        self.out
    }
}

/// A reply's Markdown as a line of words: no fences, code ticks, emphasis marks, heading or
/// quote marks, table rules or pipes, and a link's text without its address.
pub(super) fn plain(md: &str) -> String {
    let mut sink = PlainSink::with_capacity(md.len());
    for line in md.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") || (t.starts_with('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))) {
            continue;
        }
        let t = t.trim_start_matches('#').trim_start_matches('>').trim_start();
        let mut rest = t;
        while let Some(open) = rest.find('[') {
            sink.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            match after.find("](").and_then(|close| after[close + 2..].find(')').map(|end| (close, close + 2 + end))) {
                Some((close, end)) => {
                    sink.push_str(&after[..close]);
                    rest = &after[end + 1..];
                }
                None => {
                    sink.push_char('[');
                    rest = after;
                }
            }
        }
        sink.push_str(rest);
        sink.push_char(' ');
    }
    sink.finish()
}

pub(super) fn collapse_ws(s: &str) -> Cow<'_, str> {
    let trimmed = s.trim();
    let already_collapsed = if trimmed.is_ascii() {
        let mut prev_space = false;
        trimmed.bytes().all(|b| {
            if b == b' ' {
                let ok = !prev_space;
                prev_space = true;
                ok
            } else {
                prev_space = false;
                // `u8::is_ascii_whitespace` omits U+000B, which `char::is_whitespace` splits on.
                !b.is_ascii_whitespace() && b != b'\x0b'
            }
        })
    } else {
        let mut prev_space = false;
        trimmed.chars().all(|c| {
            if c == ' ' {
                let ok = !prev_space;
                prev_space = true;
                ok
            } else {
                prev_space = false;
                !c.is_whitespace()
            }
        })
    };
    if already_collapsed {
        return Cow::Borrowed(trimmed);
    }
    let mut words = trimmed.split_whitespace();
    let Some(first) = words.next() else {
        return Cow::Borrowed("");
    };
    let mut out = String::with_capacity(trimmed.len());
    out.push_str(first);
    for word in words {
        out.push(' ');
        out.push_str(word);
    }
    Cow::Owned(out)
}
