//! Finished commands from the shell's OSC 133 marks (`A` prompt, `C` output starts, `D;<exit>`
//! done): each one's exit status and how long it ran, kept on its prompt's row.
//!
//! The emulator jumps between prompts by these marks itself but keeps no exit status, so the
//! output is scanned for them here, and [`crate::core::VtCore::feed`] stops at each so the
//! prompt's row is the cursor's when `A` arrives. Rows are known by the emulator's row id; a mark
//! also keeps the text of the row it first showed on, so an id reused for other text loses it.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use rune_core::time::Instant;

/// Marks kept, oldest dropped first.
const KEPT: usize = 2_000;
/// The longest mark body read (`D;<exit>;aid=...`); longer ones are cut there.
const BODY_MAX: usize = 64;
const PREFIX: [u8; 6] = *b"\x1b]133;";

/// A command that finished: its exit code (when the shell said it) and its run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandMark {
    pub exit: Option<i32>,
    pub ms: u32,
}

#[derive(Default)]
pub(crate) struct Marks {
    scan: Scan,
    prompt: Option<u128>,
    started: Option<Instant>,
    by_row: rune_core::HashMap<u128, (CommandMark, Option<u64>)>,
    order: VecDeque<u128>,
}

impl Marks {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_row.is_empty()
    }

    /// The end of the next OSC 133 sequence in `bytes` (past its terminator) and its body.
    pub(crate) fn next(&mut self, bytes: &[u8]) -> Option<(usize, Vec<u8>)> {
        self.scan.next(bytes)
    }

    /// Takes mark `body`; `prompt_row` is the cursor's row id when it's a prompt's start.
    pub(crate) fn step(&mut self, body: &[u8], prompt_row: Option<u128>) {
        match body.first() {
            Some(b'A') => (self.prompt, self.started) = (prompt_row, None),
            Some(b'C') => self.started = Some(Instant::now()),
            Some(b'D') => {
                // A prompt left with no command (Enter alone) ends with no `C`: nothing ran.
                let (Some(row), Some(at)) = (self.prompt.take(), self.started.take()) else { return };
                let exit = std::str::from_utf8(body).ok().and_then(|b| b.split(';').nth(1)).and_then(|c| c.trim().parse().ok());
                let ms = at.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
                if self.by_row.insert(row, (CommandMark { exit, ms }, None)).is_none() {
                    self.order.push_back(row);
                }
                while self.order.len() > KEPT {
                    if let Some(old) = self.order.pop_front() {
                        self.by_row.remove(&old);
                    }
                }
            }
            _ => {}
        }
    }

    /// Row `id`'s mark, if it has one and its text (`hash`) is the text it was made on.
    pub(crate) fn on_row(&mut self, id: u128, hash: u64) -> Option<CommandMark> {
        let (mark, seen) = self.by_row.get_mut(&id)?;
        match seen {
            Some(h) if *h != hash => None,
            Some(_) => Some(*mark),
            None => {
                *seen = Some(hash);
                Some(*mark)
            }
        }
    }
}

/// Finds `ESC ] 133 ; <body> (BEL | ESC \)` across chunk boundaries, skipping to each ESC.
#[derive(Default)]
enum Scan {
    #[default]
    Idle,
    /// Matched `1..6` leading bytes of `\x1b]133;`.
    Prefix(u8),
    /// Collecting OSC 133 payload bytes; `esc` is true right after seeing `0x1b`.
    Body { buf: Vec<u8>, esc: bool },
}

impl Scan {
    fn next(&mut self, bytes: &[u8]) -> Option<(usize, Vec<u8>)> {
        let total = bytes.len();
        let mut rest = bytes;
        loop {
            match self {
                Self::Idle => {
                    let pos = memchr::memchr(0x1b, rest)?;
                    rest = rest.get(pos + 1..)?;
                    *self = Self::Prefix(1);
                }
                Self::Prefix(matched) => {
                    let (&b, tail) = rest.split_first()?;
                    rest = tail;
                    let idx = usize::from(*matched);
                    if let Some(&want) = PREFIX.get(idx)
                        && b == want
                    {
                        if idx + 1 == PREFIX.len() {
                            *self = Self::Body { buf: Vec::new(), esc: false };
                        } else {
                            *matched += 1;
                        }
                    } else {
                        *self = if b == 0x1b { Self::Prefix(1) } else { Self::Idle };
                    }
                }
                Self::Body { buf, esc } => {
                    let (&b, tail) = rest.split_first()?;
                    rest = tail;
                    if b == 0x07 || (*esc && b == b'\\') {
                        let done = std::mem::take(buf);
                        *self = Self::Idle;
                        return Some((total - rest.len(), done));
                    }
                    if *esc {
                        // ESC then something else: not a terminator, so not a mark.
                        *self = if b == 0x1b { Self::Prefix(1) } else { Self::Idle };
                    } else if b == 0x1b {
                        *esc = true;
                    } else if buf.len() < BODY_MAX {
                        buf.push(b);
                    }
                }
            }
        }
    }
}
