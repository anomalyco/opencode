//! Compact little-endian binary wire codec shared between the `wasm32` browser host
//! (`crates/terminal`) and the standalone `terminal.wasm` guest (`tools/terminal-wasm`).
//! Snapshot encoding/decoding lives in sibling module `snapshot`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use crate::ffi::GhosttyKey;
use crate::theme::{Rgb, TerminalTheme};
use crate::types::{
    GridPoint, KeyAction, KeyInput, MouseBtn, MouseInput, MouseKind, ScrollOp, SelectionOp,
    TerminalRow, VtEvent,
};

/// Wire protocol version checked on snapshot decoding.
pub(crate) const WIRE_VERSION: u32 = 2;
/// Hard ceiling on a single host <-> guest payload (64 MiB).
pub(crate) const MAX_WIRE_BYTES: usize = 64 * 1024 * 1024;
/// Synchronized LRU cap for retained rows reused across snapshots.
pub(crate) const ROW_CACHE_CAP: usize = 320;
pub(crate) const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// Maximum VT events transferred in a single `term_take_events` batch.
pub(crate) const MAX_EVENT_BATCH: usize = 1_024;
/// Sanity cap on consecutive `term_take_events` drain calls per host poll.
pub(crate) const MAX_EVENT_DRAIN_ITERS: usize = 256;

fn key_from_i32(raw: i32) -> Option<GhosttyKey> {
    use GhosttyKey as K;
    static LOW: [GhosttyKey; 79] = [
        K::Unidentified, K::Backquote, K::Backslash, K::BracketLeft, K::BracketRight, K::Comma,
        K::Digit0, K::Digit1, K::Digit2, K::Digit3, K::Digit4, K::Digit5, K::Digit6, K::Digit7,
        K::Digit8, K::Digit9, K::Equal, K::IntlBackslash, K::IntlRo, K::IntlYen, K::A, K::B, K::C,
        K::D, K::E, K::F, K::G, K::H, K::I, K::J, K::K, K::L, K::M, K::N, K::O, K::P, K::Q, K::R,
        K::S, K::T, K::U, K::V, K::W, K::X, K::Y, K::Z, K::Minus, K::Period, K::Quote,
        K::Semicolon, K::Slash, K::AltLeft, K::AltRight, K::Backspace, K::CapsLock, K::ContextMenu,
        K::ControlLeft, K::ControlRight, K::Enter, K::MetaLeft, K::MetaRight, K::ShiftLeft,
        K::ShiftRight, K::Space, K::Tab, K::Convert, K::KanaMode, K::NonConvert, K::Delete, K::End,
        K::Help, K::Home, K::Insert, K::PageDown, K::PageUp, K::ArrowDown, K::ArrowLeft,
        K::ArrowRight, K::ArrowUp,
    ];
    static HIGH: [GhosttyKey; 13] = [
        K::Escape, K::F1, K::F2, K::F3, K::F4, K::F5, K::F6, K::F7, K::F8, K::F9, K::F10, K::F11,
        K::F12,
    ];
    if (0..=78).contains(&raw) {
        Some(LOW[raw as usize])
    } else if (120..=132).contains(&raw) {
        Some(HIGH[(raw - 120) as usize])
    } else {
        None
    }
}

/// Deterministic bounded row cache mirrored on guest and host for incremental snapshot transfer.
pub(crate) struct WireRowCache {
    map: Option<rune_core::HashMap<u128, Arc<TerminalRow>>>,
    lru: VecDeque<u128>,
    cached_row_bytes: usize,
}

impl WireRowCache {
    pub(crate) const fn new() -> Self {
        Self { map: None, lru: VecDeque::new(), cached_row_bytes: 0 }
    }

    pub(crate) fn clear(&mut self) {
        self.map = None;
        self.lru.clear();
        self.lru.shrink_to(0);
        self.cached_row_bytes = 0;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.as_ref().is_none_or(rune_core::HashMap::is_empty) && self.lru.is_empty()
    }

    pub(crate) fn get(&self, id: u128) -> Option<&Arc<TerminalRow>> {
        self.map.as_ref()?.get(&id)
    }

    pub(crate) fn record(&mut self, row: Arc<TerminalRow>) {
        let id = row.id;
        let added = row.estimated_bytes();
        let map = self.map.get_or_insert_with(rune_core::HashMap::default);
        if let Some(prev) = map.insert(id, row) {
            self.cached_row_bytes = self
                .cached_row_bytes
                .saturating_sub(prev.estimated_bytes())
                .saturating_add(added);
        } else {
            self.cached_row_bytes = self.cached_row_bytes.saturating_add(added);
            self.lru.push_back(id);
        }
    }

    /// Evicts oldest rows beyond [`ROW_CACHE_CAP`], never evicting rows currently in `keep`.
    pub(crate) fn evict(&mut self, keep: &[Arc<TerminalRow>]) {
        let Some(map) = self.map.as_mut() else {
            return;
        };
        let mut remaining = self.lru.len();
        let mut checked = 0usize;
        let mut keep_set: Option<rune_core::HashMap<u128, ()>> = None;
        while map.len() > ROW_CACHE_CAP && remaining > 0 {
            remaining -= 1;
            let Some(old) = self.lru.pop_front() else {
                break;
            };
            let is_kept = if keep.len() > 8 && (checked > 0 || map.len() > ROW_CACHE_CAP + 1) {
                keep_set
                    .get_or_insert_with(|| {
                        let mut set: rune_core::HashMap<u128, ()> = rune_core::HashMap::default();
                        set.reserve(keep.len());
                        for row in keep {
                            set.insert(row.id, ());
                        }
                        set
                    })
                    .contains_key(&old)
            } else {
                keep.iter().any(|r| r.id == old)
            };
            checked += 1;
            if is_kept {
                self.lru.push_back(old);
            } else if let Some(removed) = map.remove(&old) {
                self.cached_row_bytes =
                    self.cached_row_bytes.saturating_sub(removed.estimated_bytes());
            }
        }
    }

    pub(crate) fn estimated_bytes(&self, exclude: &[Arc<TerminalRow>]) -> usize {
        let mut total = self.lru.capacity().saturating_mul(std::mem::size_of::<u128>());
        if let Some(map) = self.map.as_ref() {
            debug_assert_eq!(
                self.cached_row_bytes,
                map.values()
                    .map(|r| r.estimated_bytes())
                    .fold(0, usize::saturating_add),
            );
            total = total.saturating_add(
                map.capacity()
                    .saturating_mul(std::mem::size_of::<(u128, Arc<TerminalRow>)>() + 8),
            );
            let shared = shared_row_bytes(map, exclude);
            total = total.saturating_add(self.cached_row_bytes.saturating_sub(shared));
        }
        total
    }
}

fn shared_row_bytes(
    map: &rune_core::HashMap<u128, Arc<TerminalRow>>,
    rows: &[Arc<TerminalRow>],
) -> usize {
    if map.is_empty() || rows.is_empty() {
        return 0;
    }
    let mut shared = 0usize;
    let mut first: Option<u128> = None;
    let mut seen: Option<rune_core::HashMap<u128, ()>> = None;
    for row in rows {
        let Some(cached) = map.get(&row.id) else {
            continue;
        };
        if !Arc::ptr_eq(cached, row) {
            continue;
        }
        let fresh = if let Some(set) = seen.as_mut() {
            set.insert(row.id, ()).is_none()
        } else if let Some(prev) = first {
            if prev == row.id {
                false
            } else {
                let mut set: rune_core::HashMap<u128, ()> = rune_core::HashMap::default();
                set.reserve(rows.len());
                set.insert(prev, ());
                set.insert(row.id, ());
                seen = Some(set);
                true
            }
        } else {
            first = Some(row.id);
            true
        };
        if fresh {
            shared = shared.saturating_add(cached.estimated_bytes());
        }
    }
    shared
}

pub(super) struct Writer<'a>(pub(super) &'a mut Vec<u8>);

impl Writer<'_> {
    pub(super) fn u8(&mut self, v: u8) { self.0.push(v); }
    pub(super) fn bool(&mut self, v: bool) { self.0.push(u8::from(v)); }
    pub(super) fn u16(&mut self, v: u16) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn i16(&mut self, v: i16) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn u32(&mut self, v: u32) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn i32(&mut self, v: i32) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn u64(&mut self, v: u64) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn u128(&mut self, v: u128) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn f32(&mut self, v: f32) { self.0.extend_from_slice(&v.to_bits().to_le_bytes()); }
    pub(super) fn rgb(&mut self, c: Rgb) { self.0.extend_from_slice(&[c.r, c.g, c.b]); }

    pub(super) fn str(&mut self, s: &str) -> Option<()> {
        self.u32(u32::try_from(s.len()).ok()?);
        self.0.extend_from_slice(s.as_bytes());
        Some(())
    }

    fn theme(&mut self, theme: &TerminalTheme) {
        self.bool(theme.dark);
        self.rgb(theme.fg);
        self.rgb(theme.bg);
        self.rgb(theme.cursor);
        self.f32(theme.selection_alpha);
        for c in theme.ansi_base {
            self.rgb(c);
        }
    }

    fn grid_point(&mut self, pt: GridPoint) {
        match pt {
            GridPoint::Viewport { col, row } => { self.u8(0); self.u16(col); self.u16(row); }
            GridPoint::Screen { col, row } => { self.u8(1); self.u16(col); self.u32(row); }
            GridPoint::Active { col, row } => { self.u8(2); self.u16(col); self.u16(row); }
        }
    }
}

pub(super) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self { Self { buf, pos: 0 } }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    pub(super) fn finish(self) -> Option<()> { (self.pos == self.buf.len()).then_some(()) }
    pub(super) fn u8(&mut self) -> Option<u8> { Some(self.take(1)?[0]) }
    pub(super) fn bool(&mut self) -> Option<bool> {
        match self.u8()? { 0 => Some(false), 1 => Some(true), _ => None }
    }
    pub(super) fn u16(&mut self) -> Option<u16> { Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?)) }
    pub(super) fn i16(&mut self) -> Option<i16> { Some(i16::from_le_bytes(self.take(2)?.try_into().ok()?)) }
    pub(super) fn u32(&mut self) -> Option<u32> { Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?)) }
    pub(super) fn i32(&mut self) -> Option<i32> { Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?)) }
    pub(super) fn u64(&mut self) -> Option<u64> { Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?)) }
    pub(super) fn u128(&mut self) -> Option<u128> { Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?)) }
    pub(super) fn f32(&mut self) -> Option<f32> { Some(f32::from_bits(self.u32()?)) }
    pub(super) fn rgb(&mut self) -> Option<Rgb> { let b = self.take(3)?; Some(Rgb::new(b[0], b[1], b[2])) }

    pub(super) fn str(&mut self, max_len: usize) -> Option<&'a str> {
        let len = self.u32()? as usize;
        if len > max_len { return None; }
        std::str::from_utf8(self.take(len)?).ok()
    }

    fn theme(&mut self) -> Option<TerminalTheme> {
        let dark = self.bool()?;
        let fg = self.rgb()?;
        let bg = self.rgb()?;
        let cursor = self.rgb()?;
        let raw_alpha = self.f32()?;
        let selection_alpha = if raw_alpha.is_finite() { raw_alpha.clamp(0.0, 1.0) } else { 0.25 };
        let mut ansi_base = [Rgb::default(); 16];
        for slot in &mut ansi_base {
            *slot = self.rgb()?;
        }
        Some(TerminalTheme { dark, fg, bg, cursor, selection_alpha, ansi_base })
    }

    fn grid_point(&mut self) -> Option<GridPoint> {
        match self.u8()? {
            0 => Some(GridPoint::Viewport { col: self.u16()?, row: self.u16()? }),
            1 => Some(GridPoint::Screen { col: self.u16()?, row: self.u32()? }),
            2 => Some(GridPoint::Active { col: self.u16()?, row: self.u16()? }),
            _ => None,
        }
    }
}

pub(crate) fn encode_new(cols: u16, rows: u16, scrollback: u32, theme: &TerminalTheme, out: &mut Vec<u8>) {
    out.clear();
    let mut w = Writer(out);
    w.u16(cols);
    w.u16(rows);
    w.u32(scrollback);
    w.theme(theme);
}

pub(crate) fn decode_new(bytes: &[u8]) -> Option<(u16, u16, u32, TerminalTheme)> {
    let mut r = Reader::new(bytes);
    let cols = r.u16()?;
    let rows = r.u16()?;
    let scrollback = r.u32()?;
    let theme = r.theme()?;
    r.finish()?;
    Some((cols, rows, scrollback, theme))
}

pub(crate) fn encode_theme(theme: &TerminalTheme, out: &mut Vec<u8>) {
    out.clear();
    Writer(out).theme(theme);
}

pub(crate) fn decode_theme_exact(bytes: &[u8]) -> Option<TerminalTheme> {
    let mut r = Reader::new(bytes);
    let theme = r.theme()?;
    r.finish()?;
    Some(theme)
}

pub(crate) fn encode_scroll(op: ScrollOp) -> (u32, u32, u32) {
    let split = |v: i64| (v as u64 as u32, ((v as u64) >> 32) as u32);
    match op {
        ScrollOp::Delta(n) => { let (lo, hi) = split(n as i64); (0, lo, hi) }
        ScrollOp::Top => (1, 0, 0),
        ScrollOp::Bottom => (2, 0, 0),
        ScrollOp::Row(n) => { let v = n as u64; (3, v as u32, (v >> 32) as u32) }
        ScrollOp::Prompt(n) => { let (lo, hi) = split(n as i64); (4, lo, hi) }
    }
}

pub(crate) fn decode_scroll(tag: u32, lo: u32, hi: u32) -> Option<ScrollOp> {
    let raw = u64::from(lo) | (u64::from(hi) << 32);
    match tag {
        0 => Some(ScrollOp::Delta(raw as i64 as isize)),
        1 => Some(ScrollOp::Top),
        2 => Some(ScrollOp::Bottom),
        3 => Some(ScrollOp::Row(raw as usize)),
        4 => Some(ScrollOp::Prompt(raw as i64 as isize)),
        _ => None,
    }
}

pub(crate) fn encode_selection(op: SelectionOp, out: &mut Vec<u8>) {
    out.clear();
    let mut w = Writer(out);
    match op {
        SelectionOp::Range { start, end, rectangular } => {
            w.u8(0); w.grid_point(start); w.grid_point(end); w.bool(rectangular);
        }
        SelectionOp::Word(pt) => { w.u8(1); w.grid_point(pt); }
        SelectionOp::Line(pt) => { w.u8(2); w.grid_point(pt); }
        SelectionOp::All => w.u8(3),
        SelectionOp::Clear => w.u8(4),
        SelectionOp::Extend(pt) => { w.u8(5); w.grid_point(pt); }
        SelectionOp::Nudge { dx, dy } => { w.u8(6); w.i16(dx); w.i16(dy); }
    }
}

pub(crate) fn decode_selection(bytes: &[u8]) -> Option<SelectionOp> {
    let mut r = Reader::new(bytes);
    let op = match r.u8()? {
        0 => SelectionOp::Range { start: r.grid_point()?, end: r.grid_point()?, rectangular: r.bool()? },
        1 => SelectionOp::Word(r.grid_point()?),
        2 => SelectionOp::Line(r.grid_point()?),
        3 => SelectionOp::All,
        4 => SelectionOp::Clear,
        5 => SelectionOp::Extend(r.grid_point()?),
        6 => SelectionOp::Nudge { dx: r.i16()?, dy: r.i16()? },
        _ => return None,
    };
    r.finish()?;
    Some(op)
}

pub(crate) fn encode_key(input: &KeyInput, out: &mut Vec<u8>) -> Option<()> {
    out.clear();
    let mut w = Writer(out);
    w.i32(input.key as i32);
    w.u8(match input.action { KeyAction::Release => 0, KeyAction::Press => 1, KeyAction::Repeat => 2 });
    let mods = u8::from(input.shift)
        | (u8::from(input.ctrl) << 1)
        | (u8::from(input.alt) << 2)
        | (u8::from(input.cmd) << 3)
        | (u8::from(input.unshifted_codepoint.is_some()) << 4)
        | (u8::from(input.text.is_some()) << 5);
    w.u8(mods);
    if let Some(cp) = input.unshifted_codepoint { w.u32(cp); }
    if let Some(text) = input.text.as_deref() { w.str(text)?; }
    Some(())
}

pub(crate) fn decode_key(bytes: &[u8]) -> Option<KeyInput> {
    let mut r = Reader::new(bytes);
    let key = key_from_i32(r.i32()?)?;
    let action = match r.u8()? { 0 => KeyAction::Release, 1 => KeyAction::Press, 2 => KeyAction::Repeat, _ => return None };
    let mods = r.u8()?;
    let unshifted_codepoint = if (mods & (1 << 4)) != 0 { Some(r.u32()?) } else { None };
    let text = if (mods & (1 << 5)) != 0 { Some(r.str(MAX_TEXT_BYTES)?.to_owned()) } else { None };
    r.finish()?;
    Some(KeyInput {
        text,
        unshifted_codepoint,
        key,
        action,
        shift: (mods & 1) != 0,
        ctrl: (mods & (1 << 1)) != 0,
        alt: (mods & (1 << 2)) != 0,
        cmd: (mods & (1 << 3)) != 0,
    })
}

pub(crate) fn encode_mouse(input: MouseInput, out: &mut Vec<u8>) {
    out.clear();
    let mut w = Writer(out);
    w.f32(input.x_px);
    w.f32(input.y_px);
    w.u8(match input.kind { MouseKind::Press => 0, MouseKind::Release => 1, MouseKind::Move => 2 });
    w.u8(match input.button {
        MouseBtn::None => 0, MouseBtn::Left => 1, MouseBtn::Right => 2, MouseBtn::Middle => 3,
        MouseBtn::WheelUp => 4, MouseBtn::WheelDown => 5, MouseBtn::WheelLeft => 6, MouseBtn::WheelRight => 7,
    });
    let mods = u8::from(input.shift) | (u8::from(input.ctrl) << 1) | (u8::from(input.alt) << 2) | (u8::from(input.cmd) << 3);
    w.u8(mods);
}

pub(crate) fn decode_mouse(bytes: &[u8]) -> Option<MouseInput> {
    let mut r = Reader::new(bytes);
    let x_px = r.f32()?;
    let y_px = r.f32()?;
    let kind = match r.u8()? { 0 => MouseKind::Press, 1 => MouseKind::Release, 2 => MouseKind::Move, _ => return None };
    let button = match r.u8()? {
        0 => MouseBtn::None, 1 => MouseBtn::Left, 2 => MouseBtn::Right, 3 => MouseBtn::Middle,
        4 => MouseBtn::WheelUp, 5 => MouseBtn::WheelDown, 6 => MouseBtn::WheelLeft, 7 => MouseBtn::WheelRight,
        _ => return None,
    };
    let mods = r.u8()?;
    r.finish()?;
    Some(MouseInput {
        x_px, y_px, kind, button,
        shift: (mods & 1) != 0, ctrl: (mods & (1 << 1)) != 0, alt: (mods & (1 << 2)) != 0, cmd: (mods & (1 << 3)) != 0,
    })
}

fn event_wire_len(ev: &VtEvent) -> Option<usize> {
    match ev {
        VtEvent::Bell => Some(1),
        VtEvent::RenderHold(_) => Some(2),
        VtEvent::TitleChanged(s) | VtEvent::PwdChanged(s) => {
            (s.len() <= MAX_TEXT_BYTES).then(|| 5usize.checked_add(s.len())).flatten()
        }
    }
}

/// Encodes up to `max_batch` (clamped to [`MAX_EVENT_BATCH`]) leading events from `pending`
/// that fit within [`MAX_WIRE_BYTES`], draining only the events actually encoded.
pub(crate) fn encode_events_batch(
    pending: &mut VecDeque<VtEvent>,
    max_batch: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    let limit = max_batch.clamp(1, MAX_EVENT_BATCH);
    let mut used = 5usize; // [has_more: u8][count: u32]
    let mut take = 0usize;
    for ev in pending.iter().take(limit) {
        let len = event_wire_len(ev)?;
        if used.checked_add(len).is_none_or(|total| total > MAX_WIRE_BYTES) {
            break;
        }
        used += len;
        take += 1;
    }
    if take == 0 && !pending.is_empty() {
        return None;
    }
    let has_more = take < pending.len();
    let mut w = Writer(out);
    w.bool(has_more);
    w.u32(u32::try_from(take).ok()?);
    for ev in pending.drain(..take) {
        match ev {
            VtEvent::Bell => w.u8(0),
            VtEvent::TitleChanged(s) => { w.u8(1); w.str(&s)?; }
            VtEvent::PwdChanged(s) => { w.u8(2); w.str(&s)?; }
            VtEvent::RenderHold(held) => { w.u8(3); w.bool(held); }
        }
    }
    if pending.is_empty() && pending.capacity() > 64 {
        pending.shrink_to(0);
    }
    Some(())
}

/// Decodes one bounded event batch into `out` and returns `Some(has_more)`.
/// Rejects `count == 0` when `has_more` is set or on continuation batches (`!allow_empty`).
pub(crate) fn decode_events_into(bytes: &[u8], allow_empty: bool, out: &mut Vec<VtEvent>) -> Option<bool> {
    if bytes.is_empty() { return allow_empty.then_some(false); }
    let mut r = Reader::new(bytes);
    let has_more = r.bool()?;
    let count = r.u32()? as usize;
    if count > MAX_EVENT_BATCH || (count == 0 && (has_more || !allow_empty)) {
        return None;
    }
    out.reserve(count);
    for _ in 0..count {
        out.push(match r.u8()? {
            0 => VtEvent::Bell,
            1 => VtEvent::TitleChanged(r.str(MAX_TEXT_BYTES)?.to_owned()),
            2 => VtEvent::PwdChanged(r.str(MAX_TEXT_BYTES)?.to_owned()),
            3 => VtEvent::RenderHold(r.bool()?),
            _ => return None,
        });
    }
    r.finish()?;
    Some(has_more)
}