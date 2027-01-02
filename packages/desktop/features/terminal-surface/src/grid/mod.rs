//! High-throughput Rune terminal grid renderer (`120 fps`, per-row `RowId` `memo` + `GlyphCache`,
//! box-drawing vector shapes, selection, interactive scrollback scrollbar, and phase-locked cursor).

mod cell;
mod edge;
mod hover_cache;
mod metrics;
mod padding;
mod paint;
mod pointer;
pub(crate) mod quote;
mod rows;
mod shell;

use std::sync::Arc;

use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::{with_prefixed_key, with_u64_key};
use rune::{Cursor, Cx, Direction, El, PointerButton, RetainedRegion, el, row};
use terminal::{ScrollbarSnapshot, TerminalSnapshot};

pub use self::metrics::{
    cell_metrics, cell_metrics_at, cell_tracking, scale_cell_height, set_custom_font,
    terminal_font_style,
};
pub(crate) use self::padding::hash_edges;
use self::padding::EdgeIslandCfg;
use self::paint::{hovered_link_state, render_cursor, render_hovered_links};
pub(crate) use self::pointer::poll_edge_scroll;
use self::pointer::{ViewportInput, attach_text_drag, attach_viewport_handlers, render_scrollbar};
pub use self::quote::{QuotePlace, QuoteSource};
use self::rows::build_rows;
pub use self::rows::{clear_idle_rows, trim_hidden_rows};
pub(crate) use self::rows::{
    estimated_bytes as grid_rows_estimated_bytes, evict_expired_rows, evict_tab_rows,
    evict_tab_rows_if_hidden, has_cached_rows, is_tab_active_in_grid, is_tab_narrow_shown,
    mark_tab_narrow_shown, only_cached_tab_is_shown, scan_hidden_rows,
};
use self::shell::{
    MarksIslandCfg, PaneLayout, PaneState, ScreenIslandCfg, ScrollbarIslandCfg,
    build_marks_island_dyn, compute_pane_layout, empty_terminal_el, failed_terminal_el,
    finish_canvas_layer, finish_viewport, marks_a11y_el, on_screen_focus_change, pane_shell,
    resolve_pane_state, screen_a11y_shell, scrollbar_empty_el, scrollbar_island_snapshot,
};
use crate::{TerminalSurfaceHost, TerminalTab, find};

/// The terminal's pane, which owns its keys while the screen in it has focus.
pub const VIEWPORT_KEY: &str = "terminal-viewport";
/// The terminal's screen (`rune::grid`): its Tab stop, the text a reader reads, and the key that
/// tells the terminal it has the keyboard.
pub const SCREEN_KEY: &str = "terminal-rows";

/// Desktop's panel strip (`--tabs-bar-height`).
pub const BAR_H: f32 = 48.0;
/// The terminal's inset in Desktop's panel (`px-[14px] py-3`).
pub const PAD_X: f32 = 14.0;
pub const PAD_Y: f32 = 12.0;
pub(super) const SCROLLBAR_W: f32 = 8.0;

/// Desktop's `terminal` icon (`packages/ui/src/icons/catalog.ts:76-78`): 16x16 prompt in a box.
pub static TERMINAL_ICON: rune::Icon = rune::Icon {
    name: "terminal-tab",
    view: 16.0,
    body: r#"<path d="M4.5 11.5L7.5 8.5L4.5 5.5M11.5 11.5H8.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor" fill="none"/><path d="M1.5 14.25V1.75C1.5 1.61193 1.61193 1.5 1.75 1.5H14.25C14.3881 1.5 14.5 1.61193 14.5 1.75V14.25C14.5 14.3881 14.3881 14.5 14.25 14.5H1.75C1.61193 14.5 1.5 14.3881 1.5 14.25Z" stroke-linecap="round" stroke="currentColor" fill="none"/>"#,
};

/// A terminal's view in its pane (Desktop's `TerminalPanel`): the selected terminal `tab_id` (the
/// workspace's active one without it) inset 14 by 12, or the notice while the session's terminals
/// load or failed to. Its tab lives in the side region's shared strip.
#[allow(clippy::too_many_arguments)]
pub fn render_terminal_pane<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    ws_key: &str,
    tab_id: Option<&str>,
    pane_size: (f32, f32),
    env_scale: f32,
    focused: bool,
    shown: bool,
) -> El {
    render_terminal_pane_inner(
        s, p, ws_key, tab_id, pane_size, env_scale, focused, shown, false,
    )
}

/// Narrow mobile view variant of [`render_terminal_pane`] that marks the viewport and grid cache
/// as narrow-mode so pointer drag focus checks do not require wide side-pane focus.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_narrow_terminal_pane<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    ws_key: &str,
    tab_id: Option<&str>,
    pane_size: (f32, f32),
    env_scale: f32,
    focused: bool,
    shown: bool,
) -> El {
    render_terminal_pane_inner(
        s, p, ws_key, tab_id, pane_size, env_scale, focused, shown, true,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_terminal_pane_inner<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    ws_key: &str,
    tab_id: Option<&str>,
    pane_size: (f32, f32),
    env_scale: f32,
    focused: bool,
    shown: bool,
    narrow: bool,
) -> El {
    let layout = compute_pane_layout(s, pane_size, env_scale);
    match resolve_pane_state(s, ws_key, tab_id, &layout, shown) {
        PaneState::Missing => empty_terminal_el(p, "terminal-empty", true),
        PaneState::Failed(err) => {
            let wk = ws_key.to_owned();
            let retry = opencode_ui::widgets::button(
                opencode_i18n::t!("rune.home.noServer.retryShort"),
                rune_kit::ButtonVariant::Neutral,
            )
            .on_press(move |s: &mut H, tx: &mut rune::Tx| crate::calls::retry(s, &wk, tx))
            .build(&opencode_ui::palette::kit(p))
            .key("terminal-retry");
            failed_terminal_el(p, err, retry)
        }
        PaneState::NoActive(loading) => empty_terminal_el(p, "terminal-no-active", loading),
        PaneState::Ready {
            tab,
            snap_gen,
            snap,
            a11y_active,
            failure,
            bell,
        } => {
            let viewport = render_viewport(
                s,
                p,
                ws_key,
                tab,
                (snap_gen, &snap),
                &layout,
                (focused, shown, narrow, a11y_active),
            );
            let find_bar = find::bar::<H>(p, ws_key, tab, &snap);
            pane_shell(p, viewport, find_bar, failure, bell)
        }
    }
}

fn screen_a11y_attrs<H: TerminalSurfaceHost + 'static>(target: El, tab: &TerminalTab) -> El {
    screen_a11y_shell(target, tab).on_focus_change(
        |s: &mut H, focused: bool, _tx: &mut rune::Tx| {
            on_screen_focus_change(s, focused);
        },
    )
}

/// Shared live-screen builder (find highlights, `rune::grid`, cursor, hovered link underlines, and
/// quote origin mark), used both inside `terminal-screen-region` (retained 240 Hz path) and
/// directly inside `terminal-canvas` when AccessKit screen-reader mode is active.
#[inline(never)]
fn populate_screen_layer(
    mut container: El,
    host: &dyn TerminalSurfaceHost,
    p: &Pal,
    tab: &TerminalTab,
    (snap_gen, snap): (u64, &Arc<TerminalSnapshot>),
    cfg: &ScreenIslandCfg,
    wrap_grid: &mut dyn FnMut(El) -> El,
) -> El {
    let vis_rows = cfg.vis_rows.max(1);
    let row_offset = crate::retained::visible_row_offset(snap, vis_rows);
    let row_offset_usize = usize::from(row_offset);
    tab.retained.vis_rows.set(vis_rows);
    tab.retained.row_offset.set(row_offset);
    let remaining_rows = snap.screen_rows.len().saturating_sub(row_offset_usize);
    let slot_rows = (((cfg.avail_h / cfg.cell_h).ceil() as usize) + 1).max(remaining_rows);
    let grid_h = (slot_rows as f32) * cfg.cell_h;
    let cols = if snap.screen_rows.is_empty() {
        cfg.fit_cols
    } else {
        snap.cols
    };
    let rows = build_rows(
        &tab.id,
        snap_gen,
        snap,
        p,
        cfg.style,
        cfg.style_key,
        cfg.cell_w,
        cfg.cell_h,
        cfg.scale,
        slot_rows,
        row_offset_usize,
        cfg.shown,
        cfg.narrow,
    );

    let grid_el = rune::grid(cols, cfg.cell_w, cfg.cell_h, rows)
        .w(cfg.clip_w)
        .h(grid_h);
    let cursor_vis_row = (snap.cursor.visible && snap.cursor.in_viewport)
        .then(|| snap.cursor.row.checked_sub(row_offset))
        .flatten();
    let grid_el = if let Some(vis_row) = cursor_vis_row {
        grid_el.grid_caret(snap.cursor.col, vis_row)
    } else {
        grid_el
    };
    let grid_el = wrap_grid(grid_el);

    let (hovered, follows) = hovered_link_state(&cfg.ws_key, &tab.id, snap, tab.hover.get());

    // Find's matches in view, under the text: the session's Find marks (`hit_bg`'s accent at 0.28), the
    // selected one in the accent at half strength so the terminal's text stays readable.
    container = container
        .cursor(if follows {
            Cursor::Pointer
        } else {
            Cursor::Text
        })
        .children(
            snap.find
                .iter()
                .flat_map(|f| f.hits.iter())
                .enumerate()
                .filter_map(|(i, hit)| {
                    let vis_row = hit.row.checked_sub(row_offset)?;
                    let (x, y) = (
                        f32::from(hit.start) * cfg.cell_w,
                        f32::from(vis_row) * cfg.cell_h,
                    );
                    let w = f32::from(hit.end.saturating_sub(hit.start) + 1) * cfg.cell_w;
                    let fill = if hit.selected {
                        p.accent.alpha(0.5)
                    } else {
                        p.accent.alpha(0.28)
                    };
                    Some(
                        with_u64_key("terminal-find-hit-", i as u64, |k| el().key(k))
                            .absolute(x, y)
                            .size(w, cfg.cell_h)
                            .fill(fill)
                            .inert(),
                    )
                }),
        )
        .child(grid_el);

    // Phase-locked cursor overlay (kept mounted with transparent fill during off-half).
    if cursor_vis_row.is_some() {
        let lit = if cfg.focused && !host.is_window_blurred() && snap.cursor.blinking {
            host.terminal_untracked().cursor_lit(host.clock())
        } else {
            true
        };
        container = container.child(render_cursor(
            p,
            snap,
            cfg.cell_w,
            cfg.cell_h,
            row_offset,
            cfg.focused,
            lit,
        ));
    }

    container = container.children(render_hovered_links(
        p, snap, hovered.as_slice(), cfg.cell_w, cfg.cell_h, row_offset,
    ));

    // The quote last taken: where its comment editor measures from, while its rows still hold;
    // once they don't, its source is gone for good (`quote-machine.ts:258-270`).
    let mark = tab
        .quote_source
        .get()
        .and_then(|source| quote::origin(snap, source, cfg.cell_h, row_offset));
    if mark.is_none() {
        tab.quote_source.set(None);
    }
    container.children(mark)
}

struct ViewportPrep {
    input: ViewportInput,
    text_input: ViewportInput,
    screen_cfg: ScreenIslandCfg,
    row_offset: u16,
    ime_pos: Option<(u16, u16)>,
    quote_pos: Option<(f32, f32)>,
    canvas_base: El,
    outer_base: El,
}

#[inline(never)]
fn prepare_viewport(
    host: &dyn TerminalSurfaceHost,
    ws_key: &str,
    tab: &TerminalTab,
    (snap_gen, snap): (u64, &Arc<TerminalSnapshot>),
    layout: &PaneLayout,
    (focused, shown, narrow, a11y_active): (bool, bool, bool, bool),
) -> ViewportPrep {
    let style_key = (
        layout.font_choice,
        layout.style.size.to_bits(),
        layout.cell_w.to_bits(),
        layout.cell_h.to_bits(),
        layout.scale.to_bits(),
    );
    let avail_h = layout.body_h.max(layout.cell_h);
    let clip_w = f32::from(layout.fit_cols) * layout.cell_w;
    let vis_rows = layout.vis_rows.max(1);
    let row_offset = crate::retained::visible_row_offset(snap, vis_rows);
    tab.retained.vis_rows.set(vis_rows);
    tab.retained.fit_cols.set(layout.fit_cols);
    tab.retained.row_offset.set(row_offset);
    let ime_pos = (focused && !snap.cursor.password_input)
        .then(|| crate::retained::cursor_ime_cell(snap, vis_rows));
    tab.retained
        .note_outer_rendered(tab, snap_gen, snap, ime_pos, a11y_active);
    let input = ViewportInput {
        ws_key: ws_key.to_owned(),
        tab_id: tab.id.clone(),
        cell_w: layout.cell_w,
        cell_h: layout.cell_h,
        avail_h,
        cw_px: layout.cw_px,
        ch_px: layout.ch_px,
        cols_cap: snap.cols.max(1),
        rows_cap: snap.rows.max(1),
        reports: snap.mouse_tracking,
        motion: snap.mouse_motion,
        sgr_pixels: snap.mouse_sgr_pixels,
        narrow,
        origin: (PAD_X, layout.pad_y),
    };
    let text_input = ViewportInput {
        origin: (0.0, 0.0),
        ..input.clone()
    };
    let screen_cfg = ScreenIslandCfg {
        ws_key: ws_key.to_owned(),
        tab_id: tab.id.clone(),
        style: layout.style,
        style_key,
        cell_w: layout.cell_w,
        cell_h: layout.cell_h,
        scale: layout.scale,
        fit_cols: layout.fit_cols,
        vis_rows,
        clip_w,
        avail_h,
        focused,
        shown,
        narrow,
    };
    // Quote: a settled selection offers to go into the composer, under its last line (above
    // when that's the screen's bottom), as Desktop's `TerminalQuote` does.
    let quote_pos = (!tab.drag.get().is_selecting())
        .then(|| {
            let selected = tab.session.selected_text()?;
            host.can_quote_terminal_selection(&selected)
                .then(|| selection_corner(snap))
                .flatten()
        })
        .flatten()
        .and_then(|(left, last)| {
            let vis_last = last.checked_sub(row_offset)?;
            let below = f32::from(vis_last.saturating_add(1)) * layout.cell_h + 6.0;
            let y = if below + 28.0 > avail_h {
                (f32::from(vis_last) * layout.cell_h - 34.0).max(0.0)
            } else {
                below
            };
            let x = (f32::from(left) * layout.cell_w).min((clip_w - 90.0).max(0.0));
            Some((x, y))
        });
    let canvas_base = with_prefixed_key("terminal-canvas-", &tab.id, |k| el().key(k))
        .w(clip_w)
        .h(avail_h)
        .clip_soft(0.0);
    let outer_base = row()
        .key(VIEWPORT_KEY)
        .dir(Direction::Ltr)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pl(PAD_X)
        .pr(PAD_X - SCROLLBAR_W)
        .pt(layout.pad_y)
        .pb(layout.pad_y)
        .clip_soft(0.0)
        .cursor(Cursor::Text)
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary]);
    ViewportPrep {
        input,
        text_input,
        screen_cfg,
        row_offset,
        ime_pos,
        quote_pos,
        canvas_base,
        outer_base,
    }
}

struct ViewportArgs<'a> {
    ws_key: &'a str,
    tab: &'a TerminalTab,
    snap_gen: u64,
    snap: &'a Arc<TerminalSnapshot>,
    layout: &'a PaneLayout,
    flags: (bool, bool, bool, bool),
}

trait ViewportOps {
    fn wire_text_target(&self, target: El, tab: &TerminalTab, input: ViewportInput) -> El;
    fn attach_screen_island(&self, el: El, region: &RetainedRegion, cfg: ScreenIslandCfg) -> El;
    fn render_quote_bar(&self, p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> Option<El>;
    fn attach_viewport_handlers(&self, outer: El, input: ViewportInput) -> El;
    fn render_scrollbar(&self, p: &Pal, ws_key: &str, tab_id: &str, sb: &ScrollbarSnapshot, body_h: f32) -> El;
    fn attach_scrollbar_island(&self, el: El, region: &RetainedRegion, cfg: ScrollbarIslandCfg) -> El;
    fn attach_marks_island(&self, el: El, region: &RetainedRegion, cfg: MarksIslandCfg) -> El;
    fn attach_edge_island(&self, el: El, region: &RetainedRegion, cfg: EdgeIslandCfg) -> El;
}

const _: Option<&dyn ViewportOps> = None;

impl<H: TerminalSurfaceHost + 'static> ViewportOps for H {
    fn wire_text_target(&self, target: El, tab: &TerminalTab, input: ViewportInput) -> El {
        attach_text_drag::<H>(screen_a11y_attrs::<H>(target, tab), input)
    }

    fn attach_screen_island(&self, el: El, region: &RetainedRegion, cfg: ScreenIslandCfg) -> El {
        el.retained(region, move |host: &H, cx: &mut Cx<H>| {
            build_screen_island(host, cx, &cfg)
        })
    }

    fn render_quote_bar(&self, p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> Option<El> {
        #[cfg(target_arch = "wasm32")]
        {
            crate::split_bridge::quote_bar(p, ws_key, tab_id, cell)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Some(quote::render_bar_impl::<H>(p, ws_key, tab_id, cell))
        }
    }

    fn attach_viewport_handlers(&self, outer: El, input: ViewportInput) -> El {
        attach_viewport_handlers::<H>(outer, input)
    }

    fn render_scrollbar(&self, p: &Pal, ws_key: &str, tab_id: &str, sb: &ScrollbarSnapshot, body_h: f32) -> El {
        render_scrollbar::<H>(p, ws_key, tab_id, sb, body_h)
    }

    fn attach_scrollbar_island(&self, el: El, region: &RetainedRegion, cfg: ScrollbarIslandCfg) -> El {
        el.retained(region, move |host: &H, cx: &mut Cx<H>| {
            build_scrollbar_island(host, cx, &cfg)
        })
    }

    fn attach_marks_island(&self, el: El, region: &RetainedRegion, cfg: MarksIslandCfg) -> El {
        el.retained(region, move |host: &H, cx: &mut Cx<H>| {
            build_marks_island(host, cx, &cfg)
        })
    }

    fn attach_edge_island(&self, el: El, region: &RetainedRegion, cfg: EdgeIslandCfg) -> El {
        el.retained(region, move |host: &H, _cx: &mut Cx<H>| {
            padding::build_edge_island_dyn(host, &cfg)
        })
    }
}

fn render_viewport<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    ws_key: &str,
    tab: &TerminalTab,
    (snap_gen, snap): (u64, &Arc<TerminalSnapshot>),
    layout: &PaneLayout,
    flags: (bool, bool, bool, bool),
) -> El {
    render_viewport_inner(s, p, ViewportArgs { ws_key, tab, snap_gen, snap, layout, flags }, s)
}

#[inline(never)]
fn render_viewport_inner(
    s: &dyn TerminalSurfaceHost,
    p: &Pal,
    args: ViewportArgs<'_>,
    ops: &dyn ViewportOps,
) -> El {
    let ViewportArgs { ws_key, tab, snap_gen, snap, layout, flags } = args;
    let a11y_active = flags.3;
    let prep = prepare_viewport(s, ws_key, tab, (snap_gen, snap), layout, flags);
    let (clip_w, avail_h) = (prep.screen_cfg.clip_w, prep.screen_cfg.avail_h);

    let canvas_layer = if a11y_active {
        let mut text_input = Some(prep.text_input);
        let mut wrap_grid = |grid_el| match text_input.take() {
            Some(input) => ops.wire_text_target(grid_el, tab, input),
            None => grid_el,
        };
        // Screen reader active: mount focusable `SCREEN_KEY` directly on `rune::grid` outside
        // `RetainedRegion` so AccessKit exposes terminal text runs and caret on the focused node.
        populate_screen_layer(
            prep.canvas_base,
            s,
            p,
            tab,
            (snap_gen, snap),
            &prep.screen_cfg,
            &mut wrap_grid,
        )
    } else {
        let island_cfg = prep.screen_cfg.clone();
        let screen_island = ops.attach_screen_island(
            el().key("terminal-screen-region").w(clip_w).h(avail_h),
            &tab.retained.screen,
            island_cfg,
        );
        // `SCREEN_KEY` sits as the focusable parent of `terminal-screen-region` (never inside it),
        // preserving Tab stop, keyboard/speech routing, and pointer drag while letting Rune splice
        // `terminal-screen-region` via `CommitKind::Retained` without hitting `FocusOrIme`.
        let rows_host =
            ops.wire_text_target(el().w(clip_w).h(avail_h), tab, prep.text_input).child(screen_island);
        prep.canvas_base.child(rows_host)
    };
    let quote = prep.quote_pos.and_then(|pos| {
        ops.render_quote_bar(p, ws_key, &tab.id, (layout.cell_w, layout.cell_h))
            .map(|bar| (pos, bar))
    });
    let canvas_layer = finish_canvas_layer(
        s,
        tab,
        snap,
        &prep.screen_cfg,
        prep.ime_pos,
        quote,
        canvas_layer,
    );

    let outer = ops.attach_viewport_handlers(prep.outer_base, prep.input);
    let scrollbar = if a11y_active {
        if snap.scrollbar.total > snap.scrollbar.len && snap.scrollbar.total > 0 {
            ops.render_scrollbar(p, ws_key, &tab.id, &snap.scrollbar, layout.body_h)
        } else {
            scrollbar_empty_el(layout.body_h)
        }
    } else {
        let sb_cfg = ScrollbarIslandCfg {
            ws_key: ws_key.to_owned(),
            tab_id: tab.id.clone(),
            body_h: layout.body_h,
        };
        ops.attach_scrollbar_island(
            el().key("terminal-scrollbar-region").w(SCROLLBAR_W).h(layout.body_h),
            &tab.retained.scrollbar,
            sb_cfg,
        )
    };
    let marks = if a11y_active {
        marks_a11y_el(p, snap, layout.cell_h, avail_h, layout.pad_y, prep.row_offset)
    } else {
        let marks_cfg = MarksIslandCfg {
            ws_key: ws_key.to_owned(),
            tab_id: tab.id.clone(),
            cell_h: layout.cell_h,
            avail_h,
        };
        ops.attach_marks_island(
            el().key("terminal-marks-region")
                .absolute(0.0, layout.pad_y)
                .w(PAD_X)
                .h(avail_h)
                .clip_soft(0.0),
            &tab.retained.marks,
            marks_cfg,
        )
    };
    let edge_cfg = EdgeIslandCfg {
        ws_key: ws_key.to_owned(),
        tab_id: tab.id.clone(),
        pane_w: layout.pane_w,
        pane_h: layout.pane_h,
        pad_x: PAD_X,
        pad_y: layout.pad_y,
        cell_w: layout.cell_w,
        cell_h: layout.cell_h,
        scale: layout.scale,
        fit_cols: layout.fit_cols,
        vis_rows: prep.screen_cfg.vis_rows,
        shown: flags.1,
    };
    let edge = if a11y_active {
        padding::build_edge_el("terminal-edge-a11y", snap, &edge_cfg, prep.row_offset)
            .absolute(0.0, 0.0)
    } else {
        ops.attach_edge_island(
            el().key("terminal-edge-region")
                .absolute(0.0, 0.0)
                .w(layout.pane_w)
                .h(layout.pane_h)
                .a11y_hidden()
                .inert(),
            &tab.retained.edge,
            edge_cfg,
        )
    };
    finish_viewport(outer, edge, marks, canvas_layer, scrollbar)
}

#[inline(never)]
fn build_screen_island_dyn(host: &dyn TerminalSurfaceHost, p: &Pal, cfg: &ScreenIslandCfg) -> El {
    let pane = host.terminal_untracked();
    let base = el()
        .key("terminal-screen-live")
        .w(cfg.clip_w)
        .h(cfg.avail_h);
    let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    else {
        return base;
    };
    let snap_gen = tab.session.generation();
    let snap = if cfg.shown {
        tab.session.snapshot()
    } else {
        tab.session.peek()
    };
    populate_screen_layer(base, host, p, tab, (snap_gen, &snap), cfg, &mut |grid_el| {
        grid_el.key("terminal-grid")
    })
}

/// Isolated [`rune::RetainedRegion`] builder for the live terminal grid, cursor, find highlights,
/// hovered link underlines, and quote anchor mark. Runs directly during `CommitKind::Retained`
/// without invoking root `App::view()`.
fn build_screen_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &ScreenIslandCfg,
) -> El {
    let p = host.terminal_palette(
        cx.system_dark(),
        cx.system_contrast(),
        cx.system_increased_contrast(),
    );
    build_screen_island_dyn(host, &p, cfg)
}

/// Isolated [`rune::RetainedRegion`] builder for the terminal scrollback scrollbar thumb.
fn build_scrollbar_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &ScrollbarIslandCfg,
) -> El {
    let p = host.terminal_palette(
        cx.system_dark(),
        cx.system_contrast(),
        cx.system_increased_contrast(),
    );
    match scrollbar_island_snapshot(host, cfg) {
        Some(sb) => render_scrollbar::<H>(&p, &cfg.ws_key, &cfg.tab_id, &sb, cfg.body_h),
        None => scrollbar_empty_el(cfg.body_h),
    }
}

/// Isolated [`rune::RetainedRegion`] builder for OSC 133 finished-command margin marks.
fn build_marks_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &MarksIslandCfg,
) -> El {
    let p = host.terminal_palette(
        cx.system_dark(),
        cx.system_contrast(),
        cx.system_increased_contrast(),
    );
    build_marks_island_dyn(host, &p, cfg)
}

/// The selection's last row and the first selected column on it.
pub(crate) fn selection_corner(snap: &TerminalSnapshot) -> Option<(u16, u16)> {
    snap.screen_rows
        .iter()
        .enumerate()
        .rev()
        .find_map(|(r, row)| {
            row.bg_spans
                .iter()
                .find(|s| s.selected)
                .map(|s| (s.start_col, r as u16))
        })
}
