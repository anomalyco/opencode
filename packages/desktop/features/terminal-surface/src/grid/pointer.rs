//! Non-generic viewport pointer, drag, wheel, scrollbar, and quote handlers with thin `El`
//! callback adapters.

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use opencode_ui::keymap::{logo_held, modifier_label};
use rune::{
    Anim, Cursor, Drag, El, KeyEvent, Phase, PointerButton, PointerEvent, RegionToken, Spring,
    TextStyle, Transition, Tx, WheelEvent, el, icon, row, text,
};
use opencode_ui::style::composer_fill;
use opencode_ui::palette::Pal;
use opencode_ui::style::OUTLINE_QUOTE;
use terminal::{
    GhosttyKey, GridPoint, KeyInput, MouseBtn, MouseInput, MouseKind, ScrollOp, ScrollbarSnapshot,
    SelectionOp, TerminalSnapshot,
};

use super::{PAD_X, PAD_Y, SCROLLBAR_W, edge};
use crate::mount::{EdgeScroll, TextDrag};
use crate::{HoverLink, TerminalSurfaceHost, links, menu, ops, side_ops};

const INSTANT: Anim = Anim::INSTANT;
const QUOTE_BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);

#[derive(Clone)]
pub(super) struct ViewportInput {
    pub ws_key: String,
    pub tab_id: String,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols_cap: u16,
    pub rows_cap: u16,
    pub reports: bool,
    /// Whether this viewport is rendered in narrow mobile view rather than a wide side/bottom pane.
    pub narrow: bool,
    /// Where the text starts in the handling element: the viewport's padding, or zero on the
    /// screen text itself.
    pub origin: (f32, f32),
}

impl ViewportInput {
    fn cell(&self, x: f32, y: f32) -> (f32, f32, u16, u16) {
        super::cell::cell_at(x, y, self.origin, (self.cell_w, self.cell_h), (self.cols_cap, self.rows_cap))
    }
}

fn primary_link_mod(mods: rune::Mods) -> bool {
    if cfg!(target_os = "macos") { mods.cmd } else { mods.ctrl }
}

fn handle_key(host: &mut dyn TerminalSurfaceHost, ws_key: &str, tab_id: &str, narrow: bool, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if narrow {
        if !host.narrow_terminal_active() {
            return false;
        }
        super::mark_tab_narrow_shown(tab_id);
    }
    if side_ops::terminal_focus(host).is_none() {
        ops::focus_terminal_surface(host);
    }
    side_ops::key_terminal_in(host, narrow.then_some((ws_key, tab_id)), ev, tx)
}

fn tab_is_already_focused(
    host: &dyn TerminalSurfaceHost,
    input: &ViewportInput,
    tab: &crate::TerminalTab,
    tx: &Tx,
) -> bool {
    if tx.focused() != Some(super::SCREEN_KEY) || host.is_composer_focused() {
        return false;
    }
    let pane = host.terminal_untracked();
    if pane.focus_claim.is_pending() {
        return false;
    }
    if host.is_story_stage() {
        return pane.story.is_focused();
    }
    let active_matches = pane
        .workspaces
        .get(&input.ws_key)
        .and_then(|ws| {
            ws.active
                .as_deref()
                .or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
        })
        == Some(input.tab_id.as_str());
    if !active_matches {
        return false;
    }
    if input.narrow {
        return !host.is_window_blurred();
    }
    tab.focused.get()
        && host.is_side_focused()
        && host
            .focused_pane_shown_tab()
            .as_deref()
            .and_then(|k| k.strip_prefix(side_ops::PLUGIN)?.strip_prefix(':'))
            == Some(input.tab_id.as_str())
}

enum DragOutcome {
    LiveOnly,
    Retained(RegionToken),
    Outer,
    FollowLink,
}

fn handle_drag(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, d: &mut Drag, tx: &mut Tx) {
    tx.instant();
    let already_focused = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id)
        .is_some_and(|t| tab_is_already_focused(host, input, t, tx));
    let mut needs_outer = !already_focused;
    if needs_outer {
        ops::focus_terminal_surface(host);
    }
    let (lx, ly, col, row) = input.cell(d.x, d.y);
    let mods = tx.mods();
    let button = tx.button();
    let outcome = {
        let pane = host.terminal_untracked();
        let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else {
            return;
        };
        let can_retain = !pane.a11y_active.get() && t.retained.both_mounted();
        let mut blink_relit = false;
        // A press takes control of a shared terminal at this pane's size (interacted).
        if matches!(d.phase, Phase::Down) {
            t.session.interact();
            if already_focused {
                let now = host.clock();
                blink_relit = !pane.cursor_lit(now);
                pane.reset_blink_untracked(now);
            }
        }
        let local_outcome = |outer: bool, relit: bool| {
            if outer || (relit && !can_retain) {
                DragOutcome::Outer
            } else if relit {
                DragOutcome::Retained(t.retained.screen.token())
            } else {
                DragOutcome::LiveOnly
            }
        };
        if input.reports && !mods.shift {
            let kind = match d.phase {
                Phase::Down => MouseKind::Press,
                Phase::Move => MouseKind::Move,
                Phase::Up => MouseKind::Release,
            };
            let button = if button == PointerButton::Middle { MouseBtn::Middle } else { MouseBtn::Left };
            t.session.send_mouse(MouseInput {
                kind,
                button,
                x_px: lx,
                y_px: ly,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: logo_held(mods),
            });
            local_outcome(needs_outer, blink_relit)
        } else if button != PointerButton::Primary {
            local_outcome(needs_outer, blink_relit)
        } else {
            let mut follow_link = false;
            let mut held = false;
            match d.phase {
                // Shift+press (without Ctrl/⌘/Alt) moves the end of the selection there, and dragging
                // keeps moving it; on a link it clears the selection and the release opens the link,
                // as Desktop's click handler does whatever is selected (`terminal.tsx:312-340`).
                Phase::Down
                    if mods.shift
                        && !primary_link_mod(mods)
                        && !mods.alt
                        && d.clicks == 1
                        && t.session.selected_text().is_some()
                        && !links::is_url_at(&t.session.peek(), col, row) =>
                {
                    needs_outer |= t.retained.has_rendered_quote_corner();
                    t.drag.set(TextDrag::Extending);
                    t.session.select(SelectionOp::Extend(GridPoint::Viewport { col, row }));
                }
                Phase::Move if t.drag.get() == TextDrag::Extending => {
                    t.session.select(SelectionOp::Extend(GridPoint::Viewport { col, row }));
                    held = true;
                }
                Phase::Down => {
                    needs_outer |= t.retained.has_rendered_quote_corner();
                    let top = t.session.peek().scrollbar.offset as u32;
                    t.drag.set(TextDrag::Selecting { anchor: (col, top + u32::from(row)) });
                    match d.clicks {
                        2 => t.session.select(SelectionOp::Word(GridPoint::Viewport { col, row })),
                        3.. => t.session.select(SelectionOp::Line(GridPoint::Viewport { col, row })),
                        _ => t.session.select(SelectionOp::Clear),
                    }
                }
                Phase::Move => {
                    if (d.dx.hypot(d.dy)) > 3.0
                        && let TextDrag::Selecting { anchor } = t.drag.get()
                    {
                        // Alt drags a block, as in Windows Terminal, iTerm2 and Ghostty.
                        t.session.select(SelectionOp::Range {
                            start: GridPoint::Screen { col: anchor.0, row: anchor.1 },
                            end: GridPoint::Viewport { col, row },
                            rectangular: mods.alt,
                        });
                        held = true;
                    }
                }
                Phase::Up => {
                    let extending = t.drag.get() == TextDrag::Extending;
                    t.drag.set(TextDrag::Idle);
                    t.edge_scroll.set(None);
                    // Ctrl+click (⌘-click on macOS) or Shift+click follows a link: the cell's OSC 8
                    // target, else an address (or a file reference with Ctrl/⌘) under the pointer.
                    // Shift routes web links to the system browser (`terminal-key-event.ts:44,51`).
                    let follow = !mods.alt && (primary_link_mod(mods) || mods.shift);
                    if !extending && d.clicks == 1 && d.dx.hypot(d.dy) <= 3.0 && follow {
                        follow_link = true;
                    } else if t.retained.has_rendered_quote_corner()
                        || super::selection_corner(&t.session.peek()).is_some()
                        || t.session.selected_text().is_some()
                    {
                        needs_outer = true;
                    }
                }
            }
            // A drag held at or past the text's top or bottom edge scrolls the terminal
            // ([`poll_edge_scroll`]) until it moves back inside or lets go.
            if held {
                let dir = edge::edge_dir(d.y - input.origin.1, f32::from(input.rows_cap) * input.cell_h);
                let next_edge = match t.edge_scroll.get() {
                    _ if dir == 0 => None,
                    Some(e) if e.dir == dir => Some(e),
                    _ => {
                        let due = tx.clock() + edge::STEP_SECS;
                        tx.wake_at(due);
                        Some(EdgeScroll { dir, due, block: mods.alt })
                    }
                };
                t.edge_scroll.set(next_edge);
            }
            if follow_link {
                DragOutcome::FollowLink
            } else {
                local_outcome(needs_outer || !can_retain, blink_relit)
            }
        }
    };
    match outcome {
        DragOutcome::LiveOnly => tx.live_only(),
        DragOutcome::Retained(token) => tx.retained_only(token),
        DragOutcome::Outer => {
            let _ = host.terminal_mut();
        }
        DragOutcome::FollowLink => links::follow(host, &input.ws_key, &input.tab_id, col, row, tx),
    }
}

/// Steps every terminal's due edge scroll: [`edge::LINES`] toward the edge, then the selection's
/// end to the edge row's far cell (the top row's first, the bottom row's last), as ghostty-web's
/// auto-scroll interval does (`selection-manager.ts:797-829`). The session runs the scroll before
/// the selection, so the edge row is the one the scroll brought into view.
pub(crate) fn poll_edge_scroll(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let any_active = host
        .terminal_untracked()
        .workspaces
        .values()
        .any(|ws| ws.tabs.iter().any(|t| t.edge_scroll.get().is_some()));
    if !any_active {
        return false;
    }
    let now = tx.clock();
    for ws in host.terminal_untracked().workspaces.values() {
        for t in &ws.tabs {
            let Some(mut e) = t.edge_scroll.get() else { continue };
            let drag = t.drag.get();
            if drag == TextDrag::Idle {
                t.edge_scroll.set(None);
                continue;
            }
            if now >= e.due {
                let snap = t.session.peek();
                let end = if e.dir < 0 {
                    GridPoint::Viewport { col: 0, row: 0 }
                } else {
                    GridPoint::Viewport { col: snap.cols.saturating_sub(1), row: snap.rows.saturating_sub(1) }
                };
                t.session.scroll(ScrollOp::Delta(isize::from(e.dir) * edge::LINES));
                match drag {
                    TextDrag::Selecting { anchor } => t.session.select(SelectionOp::Range {
                        start: GridPoint::Screen { col: anchor.0, row: anchor.1 },
                        end,
                        rectangular: e.block,
                    }),
                    _ => t.session.select(SelectionOp::Extend(end)),
                }
                e.due = now + edge::STEP_SECS;
                t.edge_scroll.set(Some(e));
            }
            tx.wake_at(e.due);
        }
    }
    false
}

fn handle_wheel(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, ev: WheelEvent, tx: &mut Tx) -> bool {
    tx.instant();
    let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else {
        return false;
    };
    let snap = t.session.peek();
    let step = if ev.precise { input.cell_h } else { input.cell_h * 0.5 }.max(4.0);
    if snap.mouse_tracking && !ev.mods.shift {
        if ev.dy.abs() >= 0.5 {
            let btn = if ev.dy > 0.0 { MouseBtn::WheelUp } else { MouseBtn::WheelDown };
            t.session.send_mouse(MouseInput {
                kind: MouseKind::Press,
                button: btn,
                x_px: (ev.x - PAD_X).max(0.0),
                y_px: (ev.y - PAD_Y).max(0.0),
                shift: ev.mods.shift,
                ctrl: ev.mods.ctrl,
                alt: ev.mods.alt,
                cmd: logo_held(ev.mods),
            });
        }
        tx.live_only();
        return true;
    }
    let accum = t.scroll_px_accum.get() + ev.dy;
    let lines = (accum / step).trunc() as isize;
    if lines == 0 {
        t.scroll_px_accum.set(accum);
        tx.live_only();
        return true;
    }
    t.scroll_px_accum.set(accum - (lines as f32) * step);
    // The alternate screen has no scrollback: a pager or editor that didn't ask for the
    // mouse scrolls by arrow keys (xterm's alternate scroll, `?1007`), as every terminal does.
    if snap.alt_screen {
        let key = if lines > 0 { GhosttyKey::ArrowUp } else { GhosttyKey::ArrowDown };
        for _ in 0..lines.unsigned_abs().min(50) {
            t.session.send_key(KeyInput::press(key));
        }
        tx.live_only();
        return true;
    }
    // Natural scrolling: positive `dy` moves content down, revealing older lines (`-lines`).
    t.session.scroll(ScrollOp::Delta(-lines));
    tx.live_only();
    true
}

fn handle_secondary_press(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, p: PointerEvent, tx: &mut Tx) {
    let (lx, ly, _, _) = input.cell(p.x, p.y);
    let forwarded = {
        let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else { return };
        // A program reading the mouse gets the right button (press and release together: the
        // release isn't heard apart); otherwise the terminal's menu.
        if t.session.peek().mouse_tracking && !tx.mods().shift {
            for kind in [MouseKind::Press, MouseKind::Release] {
                t.session.send_mouse(MouseInput {
                    kind,
                    button: MouseBtn::Right,
                    x_px: lx,
                    y_px: ly,
                    shift: false,
                    ctrl: false,
                    alt: false,
                    cmd: false,
                });
            }
            true
        } else {
            false
        }
    };
    if forwarded {
        tx.live_only();
    } else {
        menu::open(host, &input.ws_key, &input.tab_id, p.window(), tx);
    }
}

#[derive(Clone, Copy)]
struct HoverKey<'a> {
    ws_key: &'a str,
    tab_id: &'a str,
    content_gen: u64,
    snap: &'a Arc<TerminalSnapshot>,
    col: u16,
    row: u16,
}

#[derive(Default)]
struct HoverSpanEntry {
    ws_key: String,
    tab_id: String,
    content_gen: u64,
    snap: Weak<TerminalSnapshot>,
    col: u16,
    row: u16,
    is_url: Option<bool>,
    span: Option<Vec<(u16, u16, u16)>>,
}

impl HoverSpanEntry {
    #[inline]
    fn matches(&self, key: HoverKey<'_>) -> bool {
        self.col == key.col
            && self.row == key.row
            && self.content_gen == key.content_gen
            && std::ptr::eq(self.snap.as_ptr(), Arc::as_ptr(key.snap))
            && self.snap.strong_count() > 0
            && self.tab_id == key.tab_id
            && self.ws_key == key.ws_key
    }

    fn reset(&mut self, key: HoverKey<'_>) {
        self.ws_key.clear();
        self.ws_key.push_str(key.ws_key);
        if self.ws_key.capacity() > 128 && self.ws_key.len() <= 64 {
            self.ws_key.shrink_to(64);
        }
        self.tab_id.clear();
        self.tab_id.push_str(key.tab_id);
        if self.tab_id.capacity() > 64 && self.tab_id.len() <= 32 {
            self.tab_id.shrink_to(32);
        }
        self.content_gen = key.content_gen;
        self.snap = Arc::downgrade(key.snap);
        self.col = key.col;
        self.row = key.row;
        self.is_url = None;
        self.span = None;
    }
}

/// Bounded 2-slot LRU cache keyed by `(ws_key, tab_id, content_gen, snap, col, row)` so pointer
/// motion within the same cell or across adjacent cells never re-scans unchanged link spans.
#[derive(Default)]
struct HoverSpanCache {
    slots: [HoverSpanEntry; 2],
    next_evict: usize,
}

impl HoverSpanCache {
    fn find_or_alloc(&mut self, key: HoverKey<'_>, avoid_slot: Option<usize>) -> usize {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.matches(key) {
                self.next_evict = i ^ 1;
                return i;
            }
        }
        let idx = match avoid_slot {
            Some(avoid) => avoid ^ 1,
            None => self.next_evict & 1,
        };
        self.next_evict = idx ^ 1;
        self.slots[idx].reset(key);
        idx
    }

    fn is_url_at(&mut self, key: HoverKey<'_>) -> bool {
        let idx = self.find_or_alloc(key, None);
        *self.slots[idx].is_url.get_or_insert_with(|| links::is_url_at(key.snap, key.col, key.row))
    }

    fn ensure_span(&mut self, key: HoverKey<'_>, avoid_slot: Option<usize>) -> usize {
        let idx = self.find_or_alloc(key, avoid_slot);
        let slot = &mut self.slots[idx];
        if slot.span.is_none() {
            let mut computed = links::span(key.snap, key.col, key.row);
            if computed.capacity() > 8 && computed.len() <= 2 {
                computed.shrink_to(4);
            }
            slot.span = Some(computed);
        }
        idx
    }
}

thread_local! {
    static HOVER_SPAN_CACHE: RefCell<HoverSpanCache> = RefCell::new(HoverSpanCache::default());
}

fn handle_pointer_move(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, p: PointerEvent, tx: &mut Tx) {
    let (lx, ly, col, row) = input.cell(p.x, p.y);
    let mods = tx.mods();
    {
        let pane = host.terminal_untracked();
        let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else {
            return;
        };
        if input.reports && !mods.shift {
            t.session.send_mouse(MouseInput {
                kind: MouseKind::Move,
                button: MouseBtn::None,
                x_px: lx,
                y_px: ly,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: false,
            });
            tx.live_only();
            return;
        }
        let prev_hover = t.hover.get();
        let primary = primary_link_mod(mods);
        // Fast path: when Shift URL probing is unnecessary and the hovered cell + follow state are
        // unchanged, skip locking `session.peek()`, `links::span()`, and `terminal_mut()`.
        if mods.alt || primary || !mods.shift {
            let next = HoverLink::at(col, row, !mods.alt && primary);
            if next == prev_hover {
                tx.live_only();
                return;
            }
        }
        let content_gen = t.session.generation();
        let snap = t.session.peek();
        let now_key = HoverKey {
            ws_key: &input.ws_key,
            tab_id: &input.tab_id,
            content_gen,
            snap: &snap,
            col,
            row,
        };
        let follow = !mods.alt
            && (primary || (mods.shift && HOVER_SPAN_CACHE.with_borrow_mut(|cache| cache.is_url_at(now_key))));
        let next = HoverLink::at(col, row, follow);
        if next == prev_hover {
            tx.live_only();
            return;
        }
        let (prev_cell, was_follow) = match prev_hover {
            HoverLink::None => (None, None),
            HoverLink::Plain { col: c, row: r } => (Some((c, r)), Some(false)),
            HoverLink::Followable { col: c, row: r } => (Some((c, r)), Some(true)),
        };
        let drawn_same = HOVER_SPAN_CACHE.with_borrow_mut(|cache| match prev_cell {
            Some((pc, pr)) if pc == col && pr == row => {
                let idx = cache.ensure_span(now_key, None);
                let empty = cache.slots[idx].span.as_deref().is_none_or(<[_]>::is_empty);
                empty || was_follow == Some(follow)
            }
            Some((pc, pr)) => {
                // Probe previous cell first so it hits its existing cache slot before `now` fills the other.
                let was_key = HoverKey { col: pc, row: pr, ..now_key };
                let was_idx = cache.ensure_span(was_key, None);
                let now_idx = cache.ensure_span(now_key, Some(was_idx));
                let was = cache.slots[was_idx].span.as_deref().unwrap_or(&[]);
                let now = cache.slots[now_idx].span.as_deref().unwrap_or(&[]);
                now == was && (now.is_empty() || was_follow == Some(follow))
            }
            None => {
                let now_idx = cache.ensure_span(now_key, None);
                cache.slots[now_idx].span.as_deref().is_none_or(<[_]>::is_empty)
            }
        });
        t.hover.set(next);
        if drawn_same {
            tx.live_only();
            return;
        }
        if !pane.a11y_active.get() && t.retained.screen.is_mounted() {
            tx.retained_only(t.retained.screen.token());
            return;
        }
    }
    let _ = host.terminal_mut();
}

fn handle_hover_change(
    host: &mut dyn TerminalSurfaceHost,
    ws_key: &str,
    tab_id: &str,
    inside: bool,
    tx: &mut Tx,
) {
    if inside {
        tx.live_only();
        return;
    }
    {
        let pane = host.terminal_untracked();
        let Some(t) = ops::terminal_tab_untracked(host, ws_key, tab_id) else {
            tx.live_only();
            return;
        };
        let (pc, pr) = match t.hover.get() {
            HoverLink::None => {
                tx.live_only();
                return;
            }
            HoverLink::Plain { col, row } | HoverLink::Followable { col, row } => (col, row),
        };
        let content_gen = t.session.generation();
        let snap = t.session.peek();
        let had_link = !snap.mouse_tracking && {
            let key = HoverKey { ws_key, tab_id, content_gen, snap: &snap, col: pc, row: pr };
            HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
                let idx = cache.ensure_span(key, None);
                cache.slots[idx].span.as_deref().is_some_and(|s| !s.is_empty())
            })
        };
        t.hover.set(HoverLink::None);
        if !had_link {
            tx.live_only();
            return;
        }
        if !pane.a11y_active.get() && t.retained.screen.is_mounted() {
            tx.retained_only(t.retained.screen.token());
            return;
        }
    }
    let _ = host.terminal_mut();
}

#[allow(clippy::too_many_arguments)]
fn handle_scrollbar_drag(
    host: &mut dyn TerminalSurfaceHost,
    ws_key: &str,
    tab_id: &str,
    thumb_h: f32,
    travel: f32,
    max_row: u64,
    d: &mut Drag,
    tx: &mut Tx,
) {
    tx.instant();
    match d.phase {
        Phase::Down => {
            let frac = ((d.y - thumb_h * 0.5) / travel.max(1.0)).clamp(0.0, 1.0);
            let target = (frac * max_row as f32).round() as usize;
            if let Some(t) = ops::terminal_tab_untracked(host, ws_key, tab_id) {
                t.session.scroll(ScrollOp::Row(target));
            }
            d.data = target as f32;
        }
        Phase::Move => {
            let frac = ((d.y - thumb_h * 0.5) / travel.max(1.0)).clamp(0.0, 1.0);
            let target = (frac * max_row as f32).round() as usize;
            if let Some(t) = ops::terminal_tab_untracked(host, ws_key, tab_id) {
                t.session.scroll(ScrollOp::Row(target));
            }
        }
        Phase::Up => {}
    }
    tx.live_only();
}

fn handle_quote_press(host: &mut dyn TerminalSurfaceHost, ws_key: &str, tab_id: &str, cell: (f32, f32), tx: &mut Tx) {
    // The button's click opens the quote's comment editor; with Alt held it skips the comment,
    // as its tooltip says (`quote.tsx`: `skipComment: event.altKey`).
    let comment = !tx.mods().alt;
    let (text, place) = {
        let Some(t) = ops::terminal_tab_mut(host, ws_key, tab_id) else { return };
        let Some(text) = t.session.selected_text() else { return };
        // The editor opens beside the rows the quote came from (`quote.tsx`'s anchor): read
        // where they are before the selection goes.
        let place = comment.then(|| super::quote::place(&t.session.snapshot(), cell.0, cell.1)).flatten();
        t.quote_source.set(place.as_ref().map(|(source, _)| *source));
        t.session.select(SelectionOp::Clear);
        (text, place.map(|(_, place)| place))
    };
    // A selection whose rows can't be read still opens its editor, at the composer.
    let place = comment.then(|| place.unwrap_or_else(|| super::quote::QuotePlace { bounds: super::VIEWPORT_KEY, origin: super::quote::ORIGIN_KEY, boxes: Vec::new(), single: true }));
    host.quote_terminal_selection(&text, place, tx);
}

pub(super) fn attach_viewport_handlers<H: TerminalSurfaceHost + 'static>(outer: El, input: ViewportInput) -> El {
    let key_in = (input.ws_key.clone(), input.tab_id.clone(), input.narrow);
    let drag_in = input.clone();
    let wheel_in = input.clone();
    let menu_in = input.clone();
    let move_in = input.clone();
    let (wk_leave, tid_leave) = (input.ws_key, input.tab_id);
    outer
        .on_key(move |app: &mut H, ev: &KeyEvent, tx: &mut Tx| handle_key(app, &key_in.0, &key_in.1, key_in.2, ev, tx))
        .on_drag(move |app: &mut H, d: &mut Drag, tx: &mut Tx| handle_drag(app, &drag_in, d, tx))
        .on_wheel(move |app: &mut H, ev: WheelEvent, tx: &mut Tx| handle_wheel(app, &wheel_in, ev, tx))
        .on_secondary_press_local(move |app: &mut H, p: PointerEvent, tx: &mut Tx| handle_secondary_press(app, &menu_in, p, tx))
        .on_pointer_move_local(move |app: &mut H, p: PointerEvent, tx: &mut Tx| handle_pointer_move(app, &move_in, p, tx))
        .on_hover_change(move |app: &mut H, inside: bool, tx: &mut Tx| handle_hover_change(app, &wk_leave, &tid_leave, inside, tx))
}

/// The screen text's own drag: it is a focusable element (the terminal's Tab stop), and a press
/// goes to the topmost focusable element under it, so the viewport's `on_drag` never hears a
/// press that starts on the text. Selecting, a double-click's word, Shift+click and Ctrl+click on
/// a link start here; the viewport keeps its own for presses in its padding.
pub(super) fn attach_text_drag<H: TerminalSurfaceHost + 'static>(text: El, input: ViewportInput) -> El {
    text.on_drag(move |app: &mut H, d: &mut Drag, tx: &mut Tx| handle_drag(app, &input, d, tx))
}

pub(super) fn render_scrollbar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    ws_key: &str,
    tab_id: &str,
    sb: &ScrollbarSnapshot,
    track_h: f32,
) -> El {
    let total = (sb.total as f32).max(1.0);
    let len = (sb.len as f32).min(total);
    let thumb_h = ((len / total) * track_h).clamp(20.0, track_h);
    let max_offset = sb.total.saturating_sub(sb.len).max(1) as f32;
    let travel = (track_h - thumb_h).max(0.0);
    let thumb_y = ((sb.offset as f32 / max_offset) * travel).clamp(0.0, travel);
    let max_row = sb.total.saturating_sub(sb.len);

    let (wk, tid) = (ws_key.to_owned(), tab_id.to_owned());
    scrollbar_shell(p, track_h, thumb_y, thumb_h)
        .on_drag(move |app: &mut H, d: &mut Drag, tx: &mut Tx| {
            handle_scrollbar_drag(app, &wk, &tid, thumb_h, travel, max_row, d, tx);
        })
}

fn scrollbar_shell(p: &Pal, track_h: f32, thumb_y: f32, thumb_h: f32) -> El {
    el().key("terminal-scrollbar")
        .w(SCROLLBAR_W)
        .h(track_h)
        .cursor(Cursor::Default)
        .child(
            el().key("terminal-scrollbar-thumb")
                .absolute(2.0, thumb_y)
                .size(4.0, thumb_h)
                .radius(2.0)
                .fill(p.icon_muted.alpha(0.55))
                .hover(p.icon.alpha(0.8))
                .hover_motion(INSTANT, INSTANT),
        )
}

/// Floating Quote button matching Desktop's `TerminalQuote` toolbar.
pub(super) fn render_quote_bar<H: TerminalSurfaceHost + 'static>(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> El {
    let (wk, tid) = (ws_key.to_owned(), tab_id.to_owned());
    let button = quote_button_shell(p)
        .on_press(move |app: &mut H, tx: &mut Tx| handle_quote_press(app, &wk, &tid, cell, tx));
    quote_toolbar_shell(p, button)
}

fn quote_button_shell(p: &Pal) -> El {
    row()
        .key("quote-add")
        .role("button")
        .label_static(opencode_i18n::t!("session.quote.add"))
        .help(opencode_i18n::t!("session.quote.addWithoutComment"))
        .help_keys([modifier_label(rune::ChordMod::Alt)])
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&OUTLINE_QUOTE, 16.0).color(p.text))
        .child(text(opencode_i18n::t!("session.quote.add")).font(QUOTE_BUTTON).color(p.text))
}

fn quote_toolbar_shell(p: &Pal, button: El) -> El {
    row()
        .key("quote-toolbar")
        .role("toolbar")
        .label_static(opencode_i18n::t!("session.quote.actions"))
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(composer_fill(p))
        .box_shadow(Pal::ring_out(p.ring))
        .shadow(2.0, 4.0, p.shadow_far)
        .shadow(1.0, 2.0, p.shadow)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .opacity_motion(INSTANT)
        .keeps_text_selection()
        .child(button)
}
