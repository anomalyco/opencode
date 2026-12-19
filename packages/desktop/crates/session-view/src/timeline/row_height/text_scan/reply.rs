//! Content-only facts shared by projection, the shown row and the Copy lane.
//! Received and paced text have independent cursors. No font metrics live here:
//! the same reply can be displayed at different scales.
use std::hash::{Hash, Hasher};
use std::ops::Range;

use crate::timeline::{rhythm, stream_prefix};

#[derive(Default)]
pub(in crate::timeline) struct Reply {
    complete: Lines,
    offset: usize,
    current: Lines,
    urls: Urls,
    len: usize,
    pub(in crate::timeline) split: stream_prefix::Cursor,
}

#[derive(Clone, Default)]
struct Lines {
    last: Range<usize>,
    code: Code,
    trim_fence: Option<u8>,
}

/// Match projection's split_whitespace URL tokens. Revisit only the unfinished
/// token (including a scheme split across appends), never the earlier links.
#[derive(Default)]
struct Urls {
    start: usize,
    sealed: rustc_hash::FxHasher,
    hash: u64,
}

impl Urls {
    fn advance(&mut self, body: &str, from: usize) {
        // Most deltas (and most cold replies) have no URLs. In that case
        // only the start of the open token can matter on the next append.
        if !body[self.start..].contains("://") {
            if let Some((i, ch)) = body[from..].rmatch_indices(char::is_whitespace).next() {
                self.start = from + i + ch.len();
            }
            return;
        }
        for (i, ch) in body[from..].match_indices(char::is_whitespace) {
            let token = &body[self.start..from + i];
            if token.contains("://") {
                token.hash(&mut self.sealed);
            }
            self.start = from + i + ch.len();
        }
        let token = &body[self.start..];
        let mut hash = self.sealed.clone();
        if token.contains("://") {
            token.hash(&mut hash);
        }
        self.hash = hash.finish();
    }
}

/// The Copy lane needs a *closed* fence of at least the opener's length.
/// Bottom trim historically toggles on any matching triple, even with a
/// suffix. Neither rule is the CommonMark split scanner's fence grammar.
#[derive(Clone, Copy, Default)]
enum Code {
    #[default]
    Prose,
    Open { mark: u8, len: usize, diagram: bool },
    Closed { diagram: bool },
    /// First non-empty prose line after a closed Mermaid diagram, keeping the row's streaming
    /// height floor released even when a single commit crosses from open fence into trailing prose.
    AfterDiagram,
}

impl Lines {
    fn push(&mut self, start: usize, raw: &str) {
        let line = raw.trim();
        if line.is_empty() {
            return;
        }
        self.last = start..start + raw.len();
        let bytes = line.as_bytes();
        let mark = bytes[0];
        if line.starts_with("```") || line.starts_with("~~~") {
            self.trim_fence = match self.trim_fence {
                Some(open) if open == mark => None,
                Some(other) => Some(other),
                None => Some(mark),
            };
            let run = bytes.iter().take_while(|&&b| b == mark).count();
            self.code = match self.code {
                Code::Open { mark: open, len, diagram }
                    if mark == open
                        && run >= len
                        && bytes[run..].iter().all(u8::is_ascii_whitespace) =>
                {
                    Code::Closed { diagram }
                }
                Code::Open { .. } => self.code,
                _ if mark == b'~' || !bytes[run..].contains(&b'`') => Code::Open {
                    mark,
                    len: run,
                    diagram: crate::style::may_have_mermaid_diagram(line),
                },
                Code::Closed { diagram: true } => Code::AfterDiagram,
                _ => Code::Prose,
            };
        } else {
            self.code = match self.code {
                Code::Open { .. } => self.code,
                Code::Closed { diagram: true } => Code::AfterDiagram,
                _ => Code::Prose,
            };
        }
    }
}

pub(in crate::timeline) struct Facts {
    pub(in crate::timeline) code: bool,
    pub(in crate::timeline) release_floor: bool,
    pub(in crate::timeline) tail: rhythm::TailKind,
    pub(in crate::timeline) trim: f32,
    pub(in crate::timeline) urls: u64,
}

impl Reply {
    pub(in crate::timeline) fn single_line(&self, len: usize) -> bool {
        self.len == len && self.offset == 0
    }

    fn facts_for(&mut self, body: &str, thought: bool) -> Facts {
        // Only LF seals a line. A trailing CR, URL token or closing fence
        // can change meaning with the next byte.
        if self.len != body.len() {
            self.urls.advance(body, self.len);
            for (i, _) in body[self.len..].match_indices('\n') {
                let end = self.len + i + 1;
                self.complete.push(self.offset, &body[self.offset..end]);
                self.offset = end;
            }
            self.current.clone_from(&self.complete);
            self.current.push(self.offset, &body[self.offset..]);
            self.len = body.len();
        }
        let end = &self.current;
        let last = body[end.last.clone()].trim();
        let open_fence = end.trim_fence.is_some();
        let tail = rhythm::tail_kind(last, open_fence);
        let trim = if thought {
            rhythm::thought_tail_trim(tail)
        } else {
            rhythm::tail_trim(tail)
        };
        Facts {
            code: matches!(end.code, Code::Closed { .. }),
            release_floor: matches!(end.code, Code::Closed { diagram: true } | Code::AfterDiagram),
            tail,
            trim,
            urls: self.urls.hash,
        }
    }
}

fn facts_impl(body: &str, epoch: Option<u64>, thought: bool) -> Facts {
    // Ordinary settled prose needs only its last line, not a line-by-line fold.
    if epoch.is_none() && !body.contains("```") && !body.contains("~~~") && !body.contains("://") {
        let last = body.trim_end().lines().next_back().unwrap_or("").trim();
        let tail = rhythm::tail_kind(last, false);
        let trim = if thought {
            rhythm::thought_tail_trim(tail)
        } else {
            rhythm::tail_trim(tail)
        };
        return Facts {
            code: false,
            release_floor: false,
            tail,
            trim,
            urls: 0,
        };
    }
    super::with_reply(epoch, body.len(), |reply| reply.facts_for(body, thought))
}

pub(in crate::timeline) fn reply_facts(body: &str, epoch: Option<u64>) -> Facts {
    facts_impl(body, epoch, false)
}

pub(in crate::timeline) fn thought_facts(body: &str, epoch: Option<u64>) -> Facts {
    facts_impl(body, epoch, true)
}
