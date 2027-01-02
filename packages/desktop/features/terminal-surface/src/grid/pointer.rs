//! Non-generic viewport pointer, drag, wheel, scrollbar, and quote handlers with thin `El`
//! callback adapters.

use opencode_ui::keymap::logo_held;
use rune::{
    Cursor, Drag, El, KeyEvent, Phase, PointerButton, PointerEvent, RegionToken, Tx, WakeKey,
    WheelEvent, el,
};
use opencode_ui::palette::Pal;
use terminal::{
    GhosttyKey, GridPoint, KeyInput, MouseBtn, MouseInput, MouseKind, ScrollOp, ScrollbarSnapshot,
    SelectionOp,
};

use super::{SCROLLBAR_W, edge, hover_cache};
use crate::memory::WindowWakes;
use crate::mount::{EdgeScroll, TextDrag};
use crate::{HoverLink, TerminalPane, TerminalSurfaceHost, links, menu, ops, side_ops};

/// Unique even ASCII `WakeKey` (`b"trm_edgd"`, LSB `0`) for terminal drag edge-scroll ticks.
const TERM_EDGE_SCROLL_WAKE_KEY: WakeKey = WakeKey::new(0x7472_6d5f_6564_6764);

thread_local! {
    static EDGE_SCROLL_WAKES: WindowWakes = const { WindowWakes::new() };
}

fn sync_edge_scroll_wake(pane: &TerminalPane, tx: &mut Tx) {
    let earliest = pane
        .workspaces
        .values()
        .flat_map(|ws| ws.tabs.iter())
        .filter_map(|t| t.edge_scroll.get().and_then(|e| e.due.is_finite().then_some(e.due)))
        .reduce(f64::min);
    EDGE_SCROLL_WAKES.with(|w| w.sync(&pane.dirty_flag, TERM_EDGE_SCROLL_WAKE_KEY, earliest, tx));
}

#[derive(Clone)]
pub(super) struct ViewportInput {
    pub ws_key: String,
    pub tab_id: String,
    pub cell_w: f32,
    pub cell_h: f32,
    pub avail_h: f32,
    pub cw_px: u32,
    pub ch_px: u32,
    pub cols_cap: u16,
    pub rows_cap: u16,
    pub reports: bool,
    /// True when any-event hover motion tracking (`?1003`) is active.
    pub motion: bool,
    /// True when SGR-pixel (`?1016`) reporting is active (sub-cell coordinates matter).
    pub sgr_pixels: bool,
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

    fn cell_with_offset(&self, x: f32, y: f32, row_offset: u16) -> (f32, f32, u16, u16) {
        let (lx, ly, col, row) = self.cell(x, y);
        let row = row.saturating_add(row_offset).min(self.rows_cap.saturating_sub(1));
        (lx, ly + f32::from(row_offset) * self.cell_h, col, row)
    }

    /// Maps logical text-origin `(lx, ly)` and clamped `(col, row)` into the physical cell-pixel
    /// space `libghostty-vt`'s mouse encoder uses (`cb.size.{cell_width, cell_height}`).
    fn mouse_px(&self, lx: f32, ly: f32, col: u16, row: u16) -> (f32, f32) {
        let cw = self.cw_px.max(1) as f32;
        let ch = self.ch_px.max(1) as f32;
        if self.sgr_pixels {
            let max_x = (f32::from(self.cols_cap) * cw).next_down().max(0.0);
            let max_y = (f32::from(self.rows_cap) * ch).next_down().max(0.0);
            let x = if lx.is_finite() && self.cell_w.is_finite() && self.cell_w > 0.0 {
                ((lx / self.cell_w) * cw).clamp(0.0, max_x)
            } else {
                0.0
            };
            let y = if ly.is_finite() && self.cell_h.is_finite() && self.cell_h > 0.0 {
                ((ly / self.cell_h) * ch).clamp(0.0, max_y)
            } else {
                0.0
            };
            (x, y)
        } else {
            ((f32::from(col) + 0.5) * cw, (f32::from(row) + 0.5) * ch)
        }
    }
}

#[inline]
fn pack_mouse_state(button: MouseBtn, shift: bool, ctrl: bool, alt: bool, cmd: bool) -> u8 {
    let btn = match button {
        MouseBtn::None => 0u8,
        MouseBtn::Left => 1,
        MouseBtn::Right => 2,
        MouseBtn::Middle => 3,
        MouseBtn::WheelUp => 4,
        MouseBtn::WheelDown => 5,
        MouseBtn::WheelLeft => 6,
        MouseBtn::WheelRight => 7,
    };
    btn | (u8::from(shift) << 3)
        | (u8::from(ctrl) << 4)
        | (u8::from(alt) << 5)
        | (u8::from(cmd) << 6)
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
    // A plugin's stream workspace has no strip entry and no active-session fallback, so the
    // viewport that holds the keyboard is the only place its keys resolve: hand it the target.
    let plugin = host
        .terminal_untracked()
        .workspaces
        .get(ws_key)
        .is_some_and(|ws| ws.plugin_stream);
    if plugin {
        // Remember where the keyboard went: paste has no viewport to ask (`paste_focused_terminal`).
        *host.terminal_untracked().plugin_focus.borrow_mut() = Some((ws_key.to_owned(), tab_id.to_owned()));
    }
    let target = if narrow || plugin { Some((ws_key, tab_id)) } else { None };
    side_ops::key_terminal_in(host, target, ev, tx)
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
    // A press on a plugin stream's viewport takes its keyboard, and paste has no viewport to
    // ask: remember where the press went (`paste_focused_terminal` falls back to it).
    if d.phase == Phase::Down
        && host
            .terminal_untracked()
            .workspaces
            .get(&input.ws_key)
            .is_some_and(|ws| ws.plugin_stream)
    {
        *host.terminal_untracked().plugin_focus.borrow_mut() =
            Some((input.ws_key.clone(), input.tab_id.clone()));
    }
    let mods = tx.mods();
    let button = tx.button();
    let (already_focused, row_offset, reporting) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id)
        .map_or((false, 0, false), |t| {
            let report = match d.phase {
                Phase::Down => input.reports && !mods.shift,
                Phase::Move | Phase::Up => t.drag.get().reporting_button().is_some(),
            };
            (tab_is_already_focused(host, input, t, tx), t.retained.row_offset.get(), report)
        });
    // Non-reporting secondary/middle presses (such as opening the context menu) must not queue a
    // deferred terminal focus claim that steals focus back from the open menu.
    let mut needs_outer = !already_focused && (button == PointerButton::Primary || reporting);
    if needs_outer {
        // A press in a split pane's terminal gives that terminal the keyboard, not the
        // workspace's previously active one (which may be shown in the other pane).
        ops::select_terminal_tab(host, &input.ws_key, &input.tab_id);
    }
    let (lx, ly, col, row) = input.cell_with_offset(d.x, d.y, row_offset);
    let primary_mod = links::primary_link_mod(mods, tx.key_platform());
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
        let active_report_btn = t.drag.get().reporting_button();
        let report_drag = match d.phase {
            Phase::Down => input.reports && !mods.shift,
            Phase::Move | Phase::Up => active_report_btn.is_some(),
        };
        if report_drag {
            let kind = match d.phase {
                Phase::Down => MouseKind::Press,
                Phase::Move => MouseKind::Move,
                Phase::Up => MouseKind::Release,
            };
            let button = match (d.phase, active_report_btn) {
                (Phase::Move | Phase::Up, Some(btn)) => btn,
                _ => match button {
                    PointerButton::Middle => MouseBtn::Middle,
                    PointerButton::Secondary => MouseBtn::Right,
                    _ => MouseBtn::Left,
                },
            };
            let (x_px, y_px) = input.mouse_px(lx, ly, col, row);
            match d.phase {
                Phase::Down | Phase::Move => t.drag.set(TextDrag::Reporting {
                    button,
                    x_bits: x_px.to_bits(),
                    y_bits: y_px.to_bits(),
                }),
                Phase::Up => t.drag.set(TextDrag::Idle),
            }
            if t.edge_scroll.take().is_some() {
                sync_edge_scroll_wake(pane, tx);
            }
            let cmd = logo_held(mods);
            let key = (col, row, pack_mouse_state(button, mods.shift, mods.ctrl, mods.alt, cmd));
            let skip = matches!(d.phase, Phase::Move)
                && !input.sgr_pixels
                && t.retained.last_mouse_cell.get() == Some(key);
            if !skip {
                if !input.sgr_pixels {
                    let next_cell = match d.phase {
                        Phase::Down | Phase::Move => Some(key),
                        Phase::Up => Some((col, row, pack_mouse_state(MouseBtn::None, false, mods.ctrl, mods.alt, false))),
                    };
                    t.retained.last_mouse_cell.set(next_cell);
                }
                t.session.send_mouse(MouseInput {
                    kind,
                    button,
                    x_px,
                    y_px,
                    shift: mods.shift,
                    ctrl: mods.ctrl,
                    alt: mods.alt,
                    cmd,
                });
            }
            local_outcome(needs_outer, blink_relit)
        } else if button != PointerButton::Primary {
            if t.drag.get().reporting_button().is_some() {
                t.drag.set(TextDrag::Idle);
            }
            local_outcome(needs_outer, blink_relit)
        } else if d.touch() && d.clicks == 1 && !mods.shift {
            // On touch, a single-finger drag scrolls instead of selecting, and clearing an
            // existing selection waits for a plain tap's release so press-and-hold keeps it
            // for the context menu (Copy, Quote) and swiping leaves it intact.
            match d.phase {
                Phase::Down => {
                    d.data = 0.0;
                    t.scroll_px_accum.set(0.0);
                    t.drag.set(TextDrag::Idle);
                }
                Phase::Move => {
                    let dy = d.dy - d.data;
                    d.data = d.dy;
                    let alt_screen = t.session.peek().alt_screen;
                    scroll_by_px(t, alt_screen, dy, input.cell_h.max(4.0));
                }
                Phase::Up => {
                    t.drag.set(TextDrag::Idle);
                    if !d.cancelled() && d.data == 0.0 && d.dx.hypot(d.dy) <= 8.0 {
                        needs_outer |= t.retained.has_rendered_quote_corner();
                        t.session.select(SelectionOp::Clear);
                    }
                }
            }
            if t.edge_scroll.take().is_some() {
                sync_edge_scroll_wake(pane, tx);
            }
            local_outcome(needs_outer || (matches!(d.phase, Phase::Up) && !can_retain), blink_relit)
        } else {
            let mut follow_link = false;
            let mut held = false;
            match d.phase {
                // Shift+press (without Ctrl/⌘/Alt) moves the end of the selection there, and dragging
                // keeps moving it; on a link it clears the selection and the release opens the link,
                // as Desktop's click handler does whatever is selected (`terminal.tsx:312-340`).
                Phase::Down
                    if mods.shift
                        && !primary_mod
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
                    let prev_drag = t.drag.get();
                    let extending = prev_drag == TextDrag::Extending;
                    t.drag.set(TextDrag::Idle);
                    // Ctrl+click (⌘-click on macOS) or Shift+click follows a link: the cell's OSC 8
                    // target, else an address (or a file reference with Ctrl/⌘) under the pointer.
                    // Shift routes web links to the system browser (`terminal-key-event.ts:44,51`).
                    let follow = !mods.alt && (primary_mod || mods.shift);
                    if prev_drag.is_selecting() && !extending && d.clicks == 1 && d.dx.hypot(d.dy) <= 3.0 && follow {
                        follow_link = true;
                    } else if t.retained.has_rendered_quote_corner()
                        || super::selection_corner(&t.session.peek()).is_some()
                        || t.session.selected_text().is_some()
                    {
                        needs_outer = true;
                    }
                }
            }
            // A drag held past the text's top or bottom edge scrolls the terminal
            // ([`poll_edge_scroll`]) until it moves back inside or lets go.
            if held {
                let dir = edge::edge_dir(d.y - input.origin.1, input.avail_h);
                let prev_edge = t.edge_scroll.get();
                let next_edge = match prev_edge {
                    _ if dir == 0 => None,
                    Some(e) if e.dir == dir => Some(e),
                    _ => Some(EdgeScroll { dir, due: tx.clock() + edge::STEP_SECS, block: mods.alt }),
                };
                t.edge_scroll.set(next_edge);
                if prev_edge != next_edge {
                    sync_edge_scroll_wake(pane, tx);
                }
            } else if t.edge_scroll.take().is_some() {
                sync_edge_scroll_wake(pane, tx);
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
    let pane = host.terminal_untracked();
    let now = tx.clock();
    let mut earliest: Option<f64> = None;
    for ws in pane.workspaces.values() {
        for t in &ws.tabs {
            let Some(mut e) = t.edge_scroll.get() else { continue };
            let drag = t.drag.get();
            if !drag.is_selecting() {
                t.edge_scroll.set(None);
                continue;
            }
            if now >= e.due {
                let snap = t.session.peek();
                let last_row = snap.rows.saturating_sub(1);
                let row_off = t.retained.row_offset.get();
                let vis = crate::retained::effective_vis_rows(&snap, t.retained.vis_rows.get());
                let top_row = row_off.min(last_row);
                let bot_row = row_off.saturating_add(vis.saturating_sub(1)).min(last_row);
                let end = if e.dir < 0 {
                    GridPoint::Viewport { col: 0, row: top_row }
                } else {
                    GridPoint::Viewport { col: snap.cols.saturating_sub(1), row: bot_row }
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
            if e.due.is_finite() {
                earliest = Some(earliest.map_or(e.due, |prev| prev.min(e.due)));
            }
        }
    }
    EDGE_SCROLL_WAKES.with(|w| w.sync(&pane.dirty_flag, TERM_EDGE_SCROLL_WAKE_KEY, earliest, tx));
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
            let (lx, ly, col, row) = input.cell_with_offset(ev.x, ev.y, t.retained.row_offset.get());
            let (x_px, y_px) = input.mouse_px(lx, ly, col, row);
            t.session.send_mouse(MouseInput {
                kind: MouseKind::Press,
                button: btn,
                x_px,
                y_px,
                shift: ev.mods.shift,
                ctrl: ev.mods.ctrl,
                alt: ev.mods.alt,
                cmd: logo_held(ev.mods),
            });
        }
        tx.live_only();
        return true;
    }
    scroll_by_px(t, snap.alt_screen, ev.dy, step);
    tx.live_only();
    true
}

fn scroll_by_px(t: &crate::TerminalTab, alt_screen: bool, dy: f32, step: f32) {
    let accum = t.scroll_px_accum.get() + dy;
    let lines = (accum / step).trunc() as isize;
    if lines == 0 {
        t.scroll_px_accum.set(accum);
        return;
    }
    t.scroll_px_accum.set(accum - (lines as f32) * step);
    // The alternate screen has no scrollback: a pager or editor that didn't ask for the
    // mouse scrolls by arrow keys (xterm's alternate scroll, `?1007`), as every terminal does.
    if alt_screen {
        let key = if lines > 0 { GhosttyKey::ArrowUp } else { GhosttyKey::ArrowDown };
        for _ in 0..lines.unsigned_abs().min(50) {
            t.session.send_key(KeyInput::press(key));
        }
        return;
    }
    // Natural scrolling: positive `dy` moves content down, revealing older lines (`-lines`).
    t.session.scroll(ScrollOp::Delta(-lines));
}

fn handle_secondary_press(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, p: PointerEvent, tx: &mut Tx) {
    // Right-button press, drag, and release are forwarded through `handle_drag` (opted in via
    // `.pointer_buttons([PointerButton::Middle, PointerButton::Secondary])`) while mouse reporting
    // is active without Shift; suppress the context menu here so a short right-click neither
    // duplicates mouse reports nor opens the menu.
    let suppress_menu = {
        let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else { return };
        (input.reports || t.session.peek().mouse_tracking) && !tx.mods().shift
    };
    if suppress_menu {
        tx.live_only();
    } else {
        menu::open(host, &input.ws_key, &input.tab_id, p.window(), tx);
    }
}

fn handle_pointer_move(host: &mut dyn TerminalSurfaceHost, input: &ViewportInput, p: PointerEvent, tx: &mut Tx) {
    let mods = tx.mods();
    {
        let pane = host.terminal_untracked();
        let Some(t) = ops::terminal_tab_untracked(host, &input.ws_key, &input.tab_id) else {
            return;
        };
        if t.drag.get().reporting_button().is_some() {
            tx.live_only();
            return;
        }
        let (lx, ly, col, row) = input.cell_with_offset(p.x, p.y, t.retained.row_offset.get());
        if input.reports && !mods.shift {
            if !input.motion {
                tx.live_only();
                return;
            }
            let key = (col, row, pack_mouse_state(MouseBtn::None, false, mods.ctrl, mods.alt, false));
            if !input.sgr_pixels {
                if t.retained.last_mouse_cell.get() == Some(key) {
                    tx.live_only();
                    return;
                }
                t.retained.last_mouse_cell.set(Some(key));
            }
            let (x_px, y_px) = input.mouse_px(lx, ly, col, row);
            t.session.send_mouse(MouseInput {
                kind: MouseKind::Move,
                button: MouseBtn::None,
                x_px,
                y_px,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: false,
            });
            tx.live_only();
            return;
        }
        let prev_hover = t.hover.get();
        let primary = links::primary_link_mod(mods, tx.key_platform());
        // Fast path: when Shift URL probing is unnecessary and the hovered cell + follow state are
        // unchanged, skip locking `session.peek()`, `links::span()`, and `terminal_mut()`.
        if mods.alt || primary || !mods.shift {
            let next = HoverLink::at(col, row, !mods.alt && primary);
            if next == prev_hover {
                tx.live_only();
                return;
            }
        }
        let snap = t.session.peek();
        let follow = !mods.alt
            && (primary || (mods.shift && hover_cache::is_url_at(&input.ws_key, &input.tab_id, &snap, col, row)));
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
        let drawn_same = match prev_cell {
            Some((pc, pr)) if pc == col && pr == row => {
                hover_cache::span(&input.ws_key, &input.tab_id, &snap, col, row).is_empty()
                    || was_follow == Some(follow)
            }
            Some((pc, pr)) => hover_cache::spans_match_for_hover(
                &input.ws_key,
                &input.tab_id,
                &snap,
                (pc, pr),
                (col, row),
                was_follow == Some(follow),
            ),
            None => hover_cache::span(&input.ws_key, &input.tab_id, &snap, col, row).is_empty(),
        };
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
        t.retained.last_mouse_cell.set(None);
        if !t.drag.get().is_selecting() && t.edge_scroll.take().is_some() {
            sync_edge_scroll_wake(pane, tx);
        }
        let (pc, pr) = match t.hover.get() {
            HoverLink::None => {
                tx.live_only();
                return;
            }
            HoverLink::Plain { col, row } | HoverLink::Followable { col, row } => (col, row),
        };
        let snap = t.session.peek();
        let had_link = !snap.mouse_tracking
            && !hover_cache::span(ws_key, tab_id, &snap, pc, pr).is_empty();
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

pub(super) fn attach_viewport_handlers<H: TerminalSurfaceHost + 'static>(outer: El, input: ViewportInput) -> El {
    let key_in = (input.ws_key.clone(), input.tab_id.clone(), input.narrow);
    let key_up_in = key_in.clone();
    let drag_in = input.clone();
    let wheel_in = input.clone();
    let menu_in = input.clone();
    let move_in = input.clone();
    let (wk_leave, tid_leave) = (input.ws_key, input.tab_id);
    outer
        .on_key(move |app: &mut H, ev: &KeyEvent, tx: &mut Tx| handle_key(app, &key_in.0, &key_in.1, key_in.2, ev, tx))
        .on_key_up(move |app: &mut H, ev: &KeyEvent, tx: &mut Tx| side_ops::key_up_terminal_in(app, &key_up_in.0, &key_up_in.1, key_up_in.2, ev, tx))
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
    let menu_in = input.clone();
    // Attach the secondary-press handler on the text element itself so Rune does not suppress
    // touch long-press context menus on an `on_drag` target.
    text.on_drag(move |app: &mut H, d: &mut Drag, tx: &mut Tx| handle_drag(app, &input, d, tx))
        .on_secondary_press_local(move |app: &mut H, p: PointerEvent, tx: &mut Tx| {
            handle_secondary_press(app, &menu_in, p, tx);
        })
}

pub(super) fn render_scrollbar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    ws_key: &str,
    tab_id: &str,
    sb: &ScrollbarSnapshot,
    track_h: f32,
) -> El {
    let track_h = if track_h.is_finite() { track_h.max(0.0) } else { 0.0 };
    let total = (sb.total as f32).max(1.0);
    let len = (sb.len as f32).clamp(0.0, total);
    let ratio = if total.is_finite() && total > 0.0 { len / total } else { 0.0 };
    let thumb_h = (ratio * track_h).clamp(20.0_f32.min(track_h), track_h);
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
                .hover(p.icon.alpha(0.8)),
        )
}
