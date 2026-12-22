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
const _: () = assert!(BODY_MAX <= u8::MAX as usize);
const PREFIX: [u8; 6] = *b"\x1b]133;";

/// Inline OSC 133 payload (truncated at [`BODY_MAX`] bytes).
#[derive(Clone, Copy)]
pub(crate) struct MarkBody {
    buf: [u8; BODY_MAX],
    len: u8,
}

impl MarkBody {
    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.buf[..usize::from(self.len)]
    }
}

pub use crate::types::CommandMark;

/// Explicit OSC 133 prompt/command lifecycle: makes `(prompt: None, started: Some(_))`
/// unrepresentable.
#[derive(Default)]
enum PromptState {
    #[default]
    Idle,
    Active {
        row: u128,
        started: Option<Instant>,
    },
}

enum PromptEvent {
    PromptStart(Option<u128>),
    CommandStart(Instant),
    CommandEnd { exit: Option<i32>, now: Instant },
}

enum PromptEffect {
    None,
    Record { row: u128, mark: CommandMark },
}

impl PromptState {
    fn step(&mut self, event: PromptEvent) -> PromptEffect {
        match (std::mem::take(self), event) {
            (_, PromptEvent::PromptStart(Some(row))) => {
                *self = Self::Active { row, started: None };
                PromptEffect::None
            }
            (_, PromptEvent::PromptStart(None)) => {
                *self = Self::Idle;
                PromptEffect::None
            }
            (Self::Active { row, .. }, PromptEvent::CommandStart(at)) => {
                *self = Self::Active { row, started: Some(at) };
                PromptEffect::None
            }
            (Self::Idle, PromptEvent::CommandStart(_)) => {
                *self = Self::Idle;
                PromptEffect::None
            }
            (Self::Active { row, started: Some(at) }, PromptEvent::CommandEnd { exit, now }) => {
                *self = Self::Idle;
                let ms = now
                    .saturating_duration_since(at)
                    .as_millis()
                    .min(u128::from(u32::MAX)) as u32;
                PromptEffect::Record { row, mark: CommandMark { exit, ms } }
            }
            // A prompt left with no command (Enter alone) ends with no `C`: nothing ran.
            (Self::Active { .. } | Self::Idle, PromptEvent::CommandEnd { .. }) => {
                *self = Self::Idle;
                PromptEffect::None
            }
        }
    }

    #[inline]
    fn active_row(&self) -> Option<u128> {
        match self {
            Self::Active { row, .. } => Some(*row),
            Self::Idle => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Marks {
    scan: Scan,
    prompt: PromptState,
    by_row: rune_core::HashMap<u128, (CommandMark, Option<u64>)>,
    order: VecDeque<u128>,
}

impl Marks {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_row.is_empty()
    }

    /// Row ID of the current OSC 133 prompt while idle (between `133;A` and `133;C`).
    #[inline]
    pub(crate) fn idle_prompt_row(&self) -> Option<u128> {
        match self.prompt {
            PromptState::Active { row, started: None } => Some(row),
            _ => None,
        }
    }

    /// The end of the next OSC 133 sequence in `bytes` (past its terminator) and its body.
    pub(crate) fn next(&mut self, bytes: &[u8]) -> Option<(usize, MarkBody)> {
        self.scan.next(bytes)
    }

    /// Takes mark `body`; `prompt_row` is the cursor's row id when it's a prompt's start.
    /// Returns `true` when a finished command mark was recorded.
    pub(crate) fn step(&mut self, body: &[u8], prompt_row: Option<u128>) -> bool {
        let event = match body.first() {
            Some(b'A') => PromptEvent::PromptStart(prompt_row),
            Some(b'C') => PromptEvent::CommandStart(Instant::now()),
            Some(b'D') => {
                let exit = std::str::from_utf8(body)
                    .ok()
                    .and_then(|b| b.split(';').nth(1))
                    .and_then(|c| c.trim().parse().ok());
                PromptEvent::CommandEnd { exit, now: Instant::now() }
            }
            _ => return false,
        };
        let PromptEffect::Record { row, mark } = self.prompt.step(event) else {
            return false;
        };
        if self.by_row.insert(row, (mark, None)).is_none() {
            self.order.push_back(row);
        }
        while self.order.len() > KEPT {
            if let Some(old) = self.order.pop_front() {
                self.by_row.remove(&old);
            }
        }
        true
    }

    /// Drops recorded command marks outside `keep_rows` and shrinks backing tables (used on
    /// scrollback clear), preserving the active in-flight prompt state and surviving screen rows.
    pub(crate) fn clear_history(&mut self, keep_rows: &[u128]) {
        let active_row = self.prompt.active_row();
        let keep = |id: &u128| active_row == Some(*id) || keep_rows.contains(id);
        self.by_row.retain(|id, _| keep(id));
        self.order.retain(keep);
        self.by_row.shrink_to(self.by_row.len());
        self.order.shrink_to(self.order.len());
    }

    /// Approximate Rust-heap bytes retained by OSC 133 command marks (scanner state is inline).
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.by_row
            .capacity()
            .saturating_mul(std::mem::size_of::<(u128, (CommandMark, Option<u64>))>() + 8)
            .saturating_add(self.order.capacity().saturating_mul(std::mem::size_of::<u128>()))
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

/// Finds `ESC ] 133 ; <body> (BEL | ESC \)` across chunk boundaries, skipping to each prefix.
#[derive(Default)]
enum Scan {
    #[default]
    Idle,
    /// Matched `1..6` leading bytes of `\x1b]133;`.
    Prefix(u8),
    /// Collecting OSC 133 payload bytes; `esc` is true right after seeing `0x1b`.
    Body { buf: [u8; BODY_MAX], len: u8, esc: bool },
}

impl Scan {
    fn next(&mut self, bytes: &[u8]) -> Option<(usize, MarkBody)> {
        let total = bytes.len();
        let mut rest = bytes;
        loop {
            match self {
                Self::Idle => {
                    let Some(pos) = memchr::memmem::find(rest, &PREFIX) else {
                        if let Some(len) =
                            (1..PREFIX.len()).rev().find(|&n| rest.ends_with(&PREFIX[..n]))
                        {
                            *self = Self::Prefix(len as u8);
                        }
                        return None;
                    };
                    rest = &rest[pos + PREFIX.len()..];
                    *self = Self::Body { buf: [0; BODY_MAX], len: 0, esc: false };
                }
                Self::Prefix(matched) => {
                    let (&b, tail) = rest.split_first()?;
                    rest = tail;
                    let idx = usize::from(*matched);
                    if let Some(&want) = PREFIX.get(idx)
                        && b == want
                    {
                        if idx + 1 == PREFIX.len() {
                            *self = Self::Body { buf: [0; BODY_MAX], len: 0, esc: false };
                        } else {
                            *matched += 1;
                        }
                    } else {
                        *self = if b == 0x1b { Self::Prefix(1) } else { Self::Idle };
                    }
                }
                Self::Body { buf, len, esc } => {
                    let (&b, tail) = rest.split_first()?;
                    rest = tail;
                    if b == 0x07 || (*esc && b == b'\\') {
                        let done = MarkBody { buf: *buf, len: *len };
                        *self = Self::Idle;
                        return Some((total - rest.len(), done));
                    }
                    if *esc {
                        // ESC then something else: not a terminator, so not a mark.
                        *self = if b == 0x1b { Self::Prefix(1) } else { Self::Idle };
                    } else if b == 0x1b {
                        *esc = true;
                    } else if usize::from(*len) < BODY_MAX {
                        buf[usize::from(*len)] = b;
                        *len += 1;
                    }
                }
            }
        }
    }
}
