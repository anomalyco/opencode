//! Non-generic terminal pane layout, state resolution, and shell assembly compiled once inside
//! `terminal-surface`.

use std::sync::Arc;

use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL};
use rune::{Direction, El, ImePurpose, TextStyle, col, el, spacer, text};
use terminal::{ScrollbarSnapshot, TerminalSnapshot};

use super::metrics::{cell_metrics_at, cell_tracking, scale_cell_height, terminal_font_style};
use super::paint::{render_marks, render_preedit};
use super::{PAD_X, PAD_Y, SCREEN_KEY, SCROLLBAR_W};
use crate::{TerminalSurfaceHost, TerminalTab};

pub(super) struct PaneLayout {
    pub style: TextStyle,
    pub font_choice: u8,
    pub cell_w: f32,
    pub cell_h: f32,
    pub scale: f32,
    pub fit_cols: u16,
    pub fit_rows: u16,
    pub vis_rows: u16,
    pub pad_y: f32,
    pub cw_px: u32,
    pub ch_px: u32,
    pub pane_w: f32,
    pub pane_h: f32,
    pub body_h: f32,
}

pub(super) enum PaneState<'a> {
    Missing,
    Failed(&'a str),
    NoActive(bool),
    Ready {
        tab: &'a TerminalTab,
        snap_gen: u64,
        snap: Arc<TerminalSnapshot>,
        a11y_active: bool,
        failure: Option<String>,
        bell: bool,
    },
}

#[derive(Clone)]
pub(super) struct ScreenIslandCfg {
    pub ws_key: String,
    pub tab_id: String,
    pub style: TextStyle,
    pub style_key: (u8, u32, u32, u32, u32),
    pub cell_w: f32,
    pub cell_h: f32,
    pub scale: f32,
    pub fit_cols: u16,
    pub vis_rows: u16,
    pub clip_w: f32,
    pub avail_h: f32,
    pub focused: bool,
    pub shown: bool,
    pub narrow: bool,
}

#[derive(Clone)]
pub(super) struct ScrollbarIslandCfg {
    pub ws_key: String,
    pub tab_id: String,
    pub body_h: f32,
}

#[derive(Clone)]
pub(super) struct MarksIslandCfg {
    pub ws_key: String,
    pub tab_id: String,
    pub cell_h: f32,
    pub avail_h: f32,
}

#[inline(never)]
pub(super) fn compute_pane_layout(
    host: &dyn TerminalSurfaceHost,
    pane_size: (f32, f32),
    env_scale: f32,
) -> PaneLayout {
    let (font_choice, style) = terminal_font_style(host.knobs(), host.terminal_font_size());
    // ghostty-web's whole-device-pixel cell, the glyphs spaced one cell apart. `env_scale` is the
    // view's, at the app's zoom.
    let scale = env_scale;
    let (cell_w, cell_h) = cell_metrics_at(font_choice, style, scale);
    let cell_h = scale_cell_height(cell_h, host.terminal_line_height(), scale);
    let style = style
        .tracking(cell_tracking(font_choice, style, scale))
        .lh(cell_h);
    let pane_w = if pane_size.0.is_finite() && pane_size.0 > 0.0 { pane_size.0 } else { 200.0 };
    let pane_h = if pane_size.1.is_finite() && pane_size.1 > 0.0 { pane_size.1 } else { 100.0 };
    let pad_y = PAD_Y.min(((pane_h - cell_h) * 0.5).max(0.0).floor());
    let body_w = (pane_w - PAD_X * 2.0).max(cell_w * 10.0);
    let body_h = (pane_h - pad_y * 2.0).max(cell_h);
    let fit_cols = ((body_w / cell_w).floor() as u16).clamp(10, 500);
    let vis_rows = ((body_h / cell_h).floor() as u16).clamp(1, 240);
    let fit_rows = vis_rows.max(2);
    let cw_px = ((cell_w * scale).round() as u32).max(1);
    let ch_px = ((cell_h * scale).round() as u32).max(1);
    PaneLayout {
        style,
        font_choice,
        cell_w,
        cell_h,
        scale,
        fit_cols,
        fit_rows,
        vis_rows,
        pad_y,
        cw_px,
        ch_px,
        pane_w,
        pane_h,
        body_h,
    }
}

#[inline(never)]
pub(super) fn resolve_pane_state<'a>(
    host: &'a dyn TerminalSurfaceHost,
    ws_key: &str,
    tab_id: Option<&str>,
    layout: &PaneLayout,
    shown: bool,
) -> PaneState<'a> {
    let pane = host.terminal();
    let Some(ws) = pane.workspaces.get(ws_key) else {
        return PaneState::Missing;
    };
    if ws.tabs.is_empty()
        && ws.call == crate::calls::Call::Idle
        && let Some(err) = &ws.failure
    {
        return PaneState::Failed(err.as_str());
    }
    let Some(tab) = tab_id
        .or(ws.active.as_deref())
        .and_then(|id| ws.tabs.iter().find(|t| t.id == id))
        .or_else(|| ws.tabs.first())
    else {
        return PaneState::NoActive(ws.call != crate::calls::Call::Idle);
    };
    // Sync grid fit when the pane's layout dimensions change.
    tab.ensure_fit(layout.fit_cols, layout.fit_rows, layout.cw_px, layout.ch_px);
    // Read generation BEFORE peeking/snapshotting so a concurrent publish never stamps a newer
    // generation onto an older snapshot. When AccessKit is inactive, outer shell peeks structural
    // metadata while the mounted `RetainedRegion` performs the back-pressured `snapshot()` read;
    // when AccessKit is active, the screen renders directly on `SCREEN_KEY` outside `RetainedRegion`.
    let a11y_active = pane.a11y_active.get();
    let snap_gen = tab.session.generation();
    let snap = if a11y_active && shown {
        tab.session.snapshot()
    } else {
        tab.session.peek()
    };
    // A stopped attachment keeps its last screen under Desktop's notice (`text-12-regular
    // text-text-danger-base`, `px-6 py-3` on the terminal's background).
    let failure = match tab.session.status() {
        terminal::SessionStatus::Failed(why) => Some(why),
        _ => None,
    };
    let bell = pane.bell.is_ringing(host.clock());
    PaneState::Ready {
        tab,
        snap_gen,
        snap,
        a11y_active,
        failure,
        bell,
    }
}

#[inline(never)]
pub(super) fn empty_terminal_el(p: &Pal, key: &'static str, loading: bool) -> El {
    let base = col().key(key).w_full().h_full().fill(p.bg_base);
    if loading {
        base.child(notice(
            p,
            opencode_i18n::t!("plugin.terminal.loading"),
            None,
            None,
        ))
    } else {
        base
    }
}

#[inline(never)]
pub(super) fn failed_terminal_el(p: &Pal, err: &str, retry: El) -> El {
    col()
        .key("terminal-failed")
        .w_full()
        .h_full()
        .fill(p.bg_base)
        .child(notice(
            p,
            opencode_i18n::t!("plugin.terminal.list.failed"),
            Some(err),
            Some(retry),
        ))
}

#[inline(never)]
pub(super) fn pane_shell(
    p: &Pal,
    viewport: El,
    find_bar: Option<El>,
    failure: Option<String>,
    bell: bool,
) -> El {
    let body = col()
        .key("terminal-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(viewport)
        .children(find_bar)
        .children(failure.map(|why| {
            el().key("terminal-failure")
                .absolute(0.0, 0.0)
                .w_full()
                .px(24.0)
                .py(12.0)
                .fill(p.bg_base)
                .inert()
                // Desktop's `text-text-danger-base` names no token, so the notice keeps the pane's
                // strong ink.
                .child(text(why).font(UI_SMALL).color(p.text))
        }));

    // A bell flashes the pane's top edge in the accent.
    col()
        .key("terminal-pane")
        .role("region")
        .label_static(opencode_i18n::t!("plugin.terminal.tab.title"))
        .w_full()
        .h_full()
        .fill(p.bg_base)
        .instant_changes()
        .child(body)
        .children(bell.then(|| {
            el().key("terminal-bell")
                .absolute(0.0, 0.0)
                .w_full()
                .h(1.0)
                .fill(p.accent)
                .inert()
        }))
}

/// Desktop's centred panel notice: a 13 px strong line over a 12 px weak one, with an optional action.
#[inline(never)]
fn notice(p: &Pal, title: &str, detail: Option<&str>, action: Option<El>) -> El {
    col()
        .key("terminal-notice")
        .w_full()
        .grow(1.0)
        .center()
        .gap(4.0)
        .px(16.0)
        .child(text(title.to_owned()).font(UI).color(if detail.is_some() {
            p.text
        } else {
            p.faint
        }))
        .children(detail.map(|d| text(d.to_owned()).font(UI_SMALL).color(p.faint)))
        .children(action.map(|a| a.mt(8.0)))
}

#[inline(never)]
pub(super) fn screen_a11y_shell(target: El, tab: &TerminalTab) -> El {
    target
        .key(SCREEN_KEY)
        .focusable(true)
        .landmark_entry()
        // The caret shows focus, never a ring (`packages/gui-plugins/src/terminal/terminal.tsx`: `outline-none`).
        .no_focus_ring()
        // A name that holds while a command runs: a shell retitles its window per command, and
        // each change of the focused element's name is said again. The tab shows the shell's.
        .label(opencode_i18n::t!(
            "rune.a11y.terminal",
            title = if tab.custom_title {
                tab.title.clone()
            } else {
                opencode_i18n::t!(
                    "plugin.terminal.title.numbered",
                    number = tab.title_number.max(1)
                )
            }
        ))
        .description_static(opencode_i18n::t!("rune.a11y.terminal.leave"))
}

pub(super) fn on_screen_focus_change(host: &mut dyn TerminalSurfaceHost, focused: bool) {
    let _ = host.terminal_untracked().sync_screen_focus(focused);
    if !focused {
        let _ = crate::touch_keys::reset_ctrl_latch(host);
    }
}

#[inline(never)]
pub(super) fn finish_canvas_layer(
    host: &dyn TerminalSurfaceHost,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
    cfg: &ScreenIslandCfg,
    ime_pos: Option<(u16, u16)>,
    quote: Option<((f32, f32), El)>,
    mut canvas_layer: El,
) -> El {
    if let Some(((x, y), bar)) = quote {
        let ui_dir = match opencode_i18n::direction() {
            opencode_i18n::Direction::Ltr => Direction::Ltr,
            opencode_i18n::Direction::Rtl => Direction::Rtl,
        };
        canvas_layer = canvas_layer.child(
            el().key("terminal-quote")
                .absolute(x, y)
                .unmirrored()
                .dir(ui_dir)
                .paint_contained_self()
                .child(bar),
        );
    }
    // The input method's caret sits outside `terminal-screen-region` so `ElFlags::IME_CURSOR`
    // never blocks isolated splices; a password prompt keeps the input method off.
    if let Some((col, row)) = ime_pos {
        let (x, y) = (f32::from(col) * cfg.cell_w, f32::from(row) * cfg.cell_h);
        canvas_layer = canvas_layer
            .child(
                el().key("terminal-ime")
                    .absolute(x, y)
                    .size(cfg.cell_w, cfg.cell_h)
                    .a11y_hidden()
                    .ime_cursor()
                    .ime_purpose(ImePurpose::Terminal)
                    .ime_option_as_alt(host.terminal_option_meta()),
            )
            .children(
                tab.preedit
                    .as_ref()
                    .map(|pre| render_preedit(pre, snap, (x, y), cfg.cell_h, cfg.clip_w, cfg.cell_w, cfg.style)),
            );
    }
    canvas_layer
}

#[inline(never)]
pub(super) fn scrollbar_empty_el(body_h: f32) -> El {
    el().key("terminal-scrollbar-empty")
        .w(SCROLLBAR_W)
        .h(body_h)
}

#[inline(never)]
pub(super) fn marks_a11y_el(
    p: &Pal,
    snap: &TerminalSnapshot,
    cell_h: f32,
    avail_h: f32,
    pad_y: f32,
    row_offset: u16,
) -> El {
    el().key("terminal-marks-a11y")
        .absolute(0.0, pad_y)
        .w(PAD_X)
        .h(avail_h)
        .clip_soft(0.0)
        .children(render_marks(p, snap, cell_h, row_offset))
}

#[inline(never)]
pub(super) fn finish_viewport(
    outer: El,
    edge: El,
    marks: El,
    canvas_layer: El,
    scrollbar: El,
) -> El {
    outer
        .child(edge)
        .child(marks)
        .child(canvas_layer)
        .child(spacer())
        .child(scrollbar)
}

#[inline(never)]
pub(super) fn scrollbar_island_snapshot(
    host: &dyn TerminalSurfaceHost,
    cfg: &ScrollbarIslandCfg,
) -> Option<ScrollbarSnapshot> {
    let tab = host
        .terminal_untracked()
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))?;
    let sb = tab.session.peek().scrollbar;
    (sb.total > sb.len && sb.total > 0).then_some(sb)
}

#[inline(never)]
pub(super) fn build_marks_island_dyn(
    host: &dyn TerminalSurfaceHost,
    p: &Pal,
    cfg: &MarksIslandCfg,
) -> El {
    let pane = host.terminal_untracked();
    let base = el().key("terminal-marks-live").w(PAD_X).h(cfg.avail_h);
    if let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    {
        let snap = tab.session.peek();
        let row_offset = crate::retained::tab_row_offset(tab, &snap);
        let marks_hash = crate::retained::hash_marks(&snap, row_offset);
        tab.retained.last_marks_hash.set(marks_hash);
        if !snap.marks.is_empty() {
            return base.children(render_marks(p, &snap, cfg.cell_h, row_offset));
        }
    }
    base
}
