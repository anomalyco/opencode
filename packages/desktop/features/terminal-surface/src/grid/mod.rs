//! High-throughput Rune terminal grid renderer (`120 fps`, per-row `RowId` `memo` + `GlyphCache`,
//! box-drawing vector shapes, selection, interactive scrollback scrollbar, and phase-locked cursor).

mod cell;
mod edge;
mod metrics;
mod paint;
mod pointer;
mod quote;
mod rows;

use rune::{Cursor, Cx, El, PointerButton, TextStyle, col, el, row, spacer, text};
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL};
use terminal::TerminalSnapshot;

pub use self::metrics::{cell_metrics, cell_metrics_at, cell_tracking, set_custom_font, terminal_font_style};
use self::paint::{hovered_link_state, render_cursor, render_hovered_links, render_marks, render_preedit};
pub(crate) use self::pointer::poll_edge_scroll;
pub use self::quote::{QuotePlace, QuoteSource};
pub use self::rows::{clear_idle_rows, trim_hidden_rows};
pub(crate) use self::rows::{
    estimated_bytes as grid_rows_estimated_bytes, evict_expired_rows, evict_tab_rows,
    evict_tab_rows_if_hidden, has_cached_rows, is_tab_active_in_grid, is_tab_narrow_shown,
    mark_tab_narrow_shown, scan_hidden_rows,
};
use self::pointer::{ViewportInput, attach_text_drag, attach_viewport_handlers, render_quote_bar, render_scrollbar};
use self::rows::build_rows;
use crate::mount::TextDrag;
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
    render_terminal_pane_inner(s, p, ws_key, tab_id, pane_size, env_scale, focused, shown, false)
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
    render_terminal_pane_inner(s, p, ws_key, tab_id, pane_size, env_scale, focused, shown, true)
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
    let (font_choice, style) = terminal_font_style(s.knobs());
    // ghostty-web's whole-device-pixel cell, the glyphs spaced one cell apart. `env_scale` is the
    // view's, at the app's zoom.
    let scale = env_scale;
    let (cell_w, cell_h) = cell_metrics_at(font_choice, style, scale);
    let style = style.tracking(cell_tracking(font_choice, style, scale)).lh(cell_h);
    let (pane_w, pane_h) = (pane_size.0.max(200.0), pane_size.1.max(100.0));
    let body_w = (pane_w - PAD_X * 2.0).max(cell_w * 10.0);
    let body_h = (pane_h - PAD_Y * 2.0).max(cell_h * 2.0);
    let fit_cols = ((body_w / cell_w).floor() as u16).clamp(10, 500);
    let fit_rows = ((body_h / cell_h).floor() as u16).clamp(2, 240);
    let cw_px = ((cell_w * scale).round() as u32).max(1);
    let ch_px = ((cell_h * scale).round() as u32).max(1);

    let pane = s.terminal();
    let Some(ws) = pane.workspaces.get(ws_key) else {
        return col()
            .key("terminal-empty")
            .w_full()
            .h_full()
            .fill(p.bg_base)
            .child(notice(p, opencode_i18n::t!("plugin.terminal.loading"), None, None));
    };
    if ws.tabs.is_empty()
        && ws.call == crate::calls::Call::Idle
        && let Some(err) = &ws.failure
    {
        let wk = ws_key.to_owned();
        let retry = opencode_ui::widgets::button(
            opencode_i18n::t!("rune.home.noServer.retryShort"),
            rune_kit::ButtonVariant::Neutral,
        )
        .on_press(move |s: &mut H, tx: &mut rune::Tx| crate::calls::retry(s, &wk, tx))
        .build(&opencode_ui::palette::kit(p))
        .key("terminal-retry");
        return col()
            .key("terminal-failed")
            .w_full()
            .h_full()
            .fill(p.bg_base)
            .child(notice(p, opencode_i18n::t!("plugin.terminal.list.failed"), Some(err), Some(retry)));
    }

    let Some(tab) = tab_id
        .or(ws.active.as_deref())
        .and_then(|id| ws.tabs.iter().find(|t| t.id == id))
        .or_else(|| ws.tabs.first())
    else {
        let base = col().key("terminal-no-active").w_full().h_full().fill(p.bg_base);
        return if ws.call != crate::calls::Call::Idle {
            base.child(notice(p, opencode_i18n::t!("plugin.terminal.loading"), None, None))
        } else {
            base
        };
    };

    // Sync grid fit when the pane's layout dimensions change.
    tab.ensure_fit(fit_cols, fit_rows, cw_px, ch_px);

    // Read generation BEFORE peeking/snapshotting so a concurrent publish never stamps a newer
    // generation onto an older snapshot. When AccessKit is inactive, outer shell peeks structural
    // metadata while the mounted `RetainedRegion` performs the back-pressured `snapshot()` read;
    // when AccessKit is active, the screen renders directly on `SCREEN_KEY` outside `RetainedRegion`.
    let a11y_active = pane.a11y_active.get();
    let snap_gen = tab.session.generation();
    let snap = if a11y_active && shown { tab.session.snapshot() } else { tab.session.peek() };
    let viewport = render_viewport(
        s,
        p,
        ws_key,
        tab,
        snap_gen,
        &snap,
        style,
        font_choice,
        cell_w,
        cell_h,
        scale,
        fit_cols,
        body_h,
        focused,
        shown,
        narrow,
        a11y_active,
    );

    // A stopped attachment keeps its last screen under Desktop's notice (`text-12-regular
    // text-text-danger-base`, `px-6 py-3` on the terminal's background).
    let failure = match tab.session.status() {
        terminal::SessionStatus::Failed(why) => Some(why),
        _ => None,
    };
    let find_bar = find::bar::<H>(p, ws_key, tab, &snap);
    let bell = pane.bell.is_ringing(s.clock());
    pane_shell(p, viewport, find_bar, failure, bell)
}

fn pane_shell(p: &Pal, viewport: El, find_bar: Option<El>, failure: Option<String>, bell: bool) -> El {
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
        .children(bell.then(|| el().key("terminal-bell").absolute(0.0, 0.0).w_full().h(1.0).fill(p.accent)))
        .child(body)
}

/// Desktop's centred panel notice: a 13 px strong line over a 12 px weak one, with an optional action.
fn notice(p: &Pal, title: &str, detail: Option<&str>, action: Option<El>) -> El {
    col()
        .key("terminal-notice")
        .w_full()
        .grow(1.0)
        .center()
        .gap(4.0)
        .px(16.0)
        .child(text(title.to_owned()).font(UI).color(if detail.is_some() { p.text } else { p.faint }))
        .children(detail.map(|d| text(d.to_owned()).font(UI_SMALL).color(p.faint)))
        .children(action.map(|a| a.mt(8.0)))
}

#[derive(Clone)]
struct ScreenIslandCfg {
    ws_key: String,
    tab_id: String,
    style: TextStyle,
    style_key: (u8, u32, u32, u32, u32),
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    fit_cols: u16,
    clip_w: f32,
    avail_h: f32,
    focused: bool,
    shown: bool,
    narrow: bool,
}

#[derive(Clone)]
struct ScrollbarIslandCfg {
    ws_key: String,
    tab_id: String,
    body_h: f32,
}

#[derive(Clone)]
struct MarksIslandCfg {
    ws_key: String,
    tab_id: String,
    cell_h: f32,
    avail_h: f32,
}

fn screen_a11y_attrs<H: TerminalSurfaceHost + 'static>(target: El, tab: &TerminalTab) -> El {
    target
        .key(SCREEN_KEY)
        .focusable(true)
        // The caret shows focus, never a ring (`packages/gui-plugins/src/terminal/terminal.tsx`: `outline-none`).
        .no_focus_ring()
        .on_focus_change(|s: &mut H, focused: bool, _tx: &mut rune::Tx| {
            let _ = s.terminal_untracked().sync_screen_focus(focused);
            if !focused {
                let _ = crate::touch_keys::reset_ctrl_latch(s);
            }
        })
        // A name that holds while a command runs: a shell retitles its window per command, and
        // each change of the focused element's name is said again. The tab shows the shell's.
        .label(opencode_i18n::t!(
            "rune.a11y.terminal",
            title = if tab.custom_title {
                tab.title.clone()
            } else {
                opencode_i18n::t!("plugin.terminal.title.numbered", number = tab.title_number.max(1))
            }
        ))
        .description_static(opencode_i18n::t!("rune.a11y.terminal.leave"))
}

/// Shared live-screen builder (find highlights, `rune::grid`, cursor, hovered link underlines, and
/// quote origin mark), used both inside `terminal-screen-region` (retained 240 Hz path) and
/// directly inside `terminal-canvas` when AccessKit screen-reader mode is active.
fn populate_screen_layer(
    mut container: El,
    host: &dyn TerminalSurfaceHost,
    p: &Pal,
    tab: &TerminalTab,
    (snap_gen, snap): (u64, &std::sync::Arc<TerminalSnapshot>),
    cfg: &ScreenIslandCfg,
    wrap_grid: impl FnOnce(El) -> El,
) -> El {
    let slot_rows = (((cfg.avail_h / cfg.cell_h).ceil() as usize) + 1).max(snap.screen_rows.len());
    let grid_h = (slot_rows as f32) * cfg.cell_h;
    let cols = snap.screen_rows.first().map_or(cfg.fit_cols, |r| r.cells.len() as u16);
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
        cfg.shown,
        cfg.narrow,
    );

    let grid_el = rune::grid(cols, cfg.cell_w, cfg.cell_h, rows)
        .w(cfg.clip_w)
        .h(grid_h);
    let grid_el = if snap.cursor.visible && snap.cursor.in_viewport {
        grid_el.grid_caret(snap.cursor.col, snap.cursor.row)
    } else {
        grid_el
    };
    let grid_el = wrap_grid(grid_el);

    let (hovered, follows) = hovered_link_state(snap, tab.hover.get());

    // Find's matches in view, under the text: the session's Find marks (`hit_bg`'s accent at 0.28), the
    // selected one in the accent at half strength so the terminal's text stays readable.
    container = container
        .cursor(if follows { Cursor::Pointer } else { Cursor::Text })
        .children(snap.find.iter().flat_map(|f| f.hits.iter()).enumerate().map(|(i, hit)| {
            let (x, y) = (f32::from(hit.start) * cfg.cell_w, f32::from(hit.row) * cfg.cell_h);
            let w = f32::from(hit.end.saturating_sub(hit.start) + 1) * cfg.cell_w;
            let fill = if hit.selected { p.accent.alpha(0.5) } else { p.accent.alpha(0.28) };
            el().key(format!("terminal-find-hit-{i}")).absolute(x, y).size(w, cfg.cell_h).fill(fill).inert()
        }))
        .child(grid_el);

    // Phase-locked cursor overlay (kept mounted with transparent fill during off-half).
    if snap.cursor.visible && snap.cursor.in_viewport {
        let lit = if cfg.focused && !host.is_window_blurred() && snap.cursor.blinking {
            host.terminal_untracked().cursor_lit(host.clock())
        } else {
            true
        };
        container = container.child(render_cursor(p, snap, cfg.cell_w, cfg.cell_h, cfg.focused, lit));
    }

    container = container.children(render_hovered_links(p, snap, &hovered, cfg.cell_w, cfg.cell_h));

    // The quote last taken: where its comment editor measures from, while its rows still hold;
    // once they don't, its source is gone for good (`quote-machine.ts:258-270`).
    let mark = tab.quote_source.get().and_then(|source| quote::origin(snap, source, cfg.cell_h));
    if mark.is_none() {
        tab.quote_source.set(None);
    }
    container.children(mark)
}

#[allow(clippy::too_many_arguments)]
fn render_viewport<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    ws_key: &str,
    tab: &TerminalTab,
    snap_gen: u64,
    snap: &std::sync::Arc<TerminalSnapshot>,
    style: TextStyle,
    font_choice: u8,
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    fit_cols: u16,
    body_h: f32,
    focused: bool,
    shown: bool,
    narrow: bool,
    a11y_active: bool,
) -> El {
    let style_key = (font_choice, style.size.to_bits(), cell_w.to_bits(), cell_h.to_bits(), scale.to_bits());
    let avail_h = body_h.max(cell_h);
    let clip_w = f32::from(fit_cols) * cell_w;

    let ime_pos = (focused && !snap.cursor.password_input).then(|| crate::retained::cursor_ime_cell(snap));
    tab.retained.note_outer_rendered(tab, snap_gen, snap, ime_pos, a11y_active);

    let input = ViewportInput {
        ws_key: ws_key.to_owned(),
        tab_id: tab.id.clone(),
        cell_w,
        cell_h,
        cols_cap: snap.cols.max(1),
        rows_cap: snap.rows.max(1),
        reports: snap.mouse_tracking,
        narrow,
        origin: (PAD_X, PAD_Y),
    };
    let text_input = ViewportInput { origin: (0.0, 0.0), ..input.clone() };
    let text_drag = |target: El| attach_text_drag::<H>(target, text_input);

    let screen_cfg = ScreenIslandCfg {
        ws_key: ws_key.to_owned(),
        tab_id: tab.id.clone(),
        style,
        style_key,
        cell_w,
        cell_h,
        scale,
        fit_cols,
        clip_w,
        avail_h,
        focused,
        shown,
        narrow,
    };

    let canvas_base = el()
        .key(format!("terminal-canvas-{}", tab.id))
        .w(clip_w)
        .h(avail_h)
        .clip_soft(0.0);

    let mut canvas_layer = if a11y_active {
        // Screen reader active: mount focusable `SCREEN_KEY` directly on `rune::grid` outside
        // `RetainedRegion` so AccessKit exposes terminal text runs and caret on the focused node.
        populate_screen_layer(canvas_base, s, p, tab, (snap_gen, snap), &screen_cfg, |grid_el| {
            text_drag(screen_a11y_attrs::<H>(grid_el, tab))
        })
    } else {
        let screen_island = el()
            .key("terminal-screen-region")
            .w(clip_w)
            .h(avail_h)
            .retained(&tab.retained.screen, move |host: &H, cx: &mut Cx<H>| {
                build_screen_island(host, cx, &screen_cfg)
            });
        // `SCREEN_KEY` sits as the focusable parent of `terminal-screen-region` (never inside it),
        // preserving Tab stop, keyboard/speech routing, and pointer drag while letting Rune splice
        // `terminal-screen-region` via `CommitKind::Retained` without hitting `FocusOrIme`.
        let rows_host = text_drag(screen_a11y_attrs::<H>(el().w(clip_w).h(avail_h), tab)).child(screen_island);
        canvas_base.child(rows_host)
    };

    // Quote: a settled selection offers to go into the composer, under its last line (above
    // when that's the screen's bottom), as Desktop's `TerminalQuote` does.
    if matches!(tab.drag.get(), TextDrag::Idle)
        && let Some(selected) = tab.session.selected_text()
        && s.can_quote_terminal_selection(&selected)
        && let Some((left, last)) = selection_corner(snap)
    {
        let below = f32::from(last + 1) * cell_h + 6.0;
        let y = if below + 28.0 > avail_h { (f32::from(last) * cell_h - 34.0).max(0.0) } else { below };
        let x = (f32::from(left) * cell_w).min((clip_w - 90.0).max(0.0));
        canvas_layer = canvas_layer.child(
            el().key("terminal-quote").absolute(x, y).unmirrored().paint_contained_self().child(render_quote_bar::<H>(p, ws_key, &tab.id, (cell_w, cell_h))),
        );
    }

    // The input method's caret sits outside `terminal-screen-region` so `ElFlags::IME_CURSOR`
    // never blocks isolated splices; a password prompt keeps the input method off.
    if let Some((col, row)) = ime_pos {
        let (x, y) = (f32::from(col) * cell_w, f32::from(row) * cell_h);
        canvas_layer = canvas_layer
            .child(
                el().key("terminal-ime")
                    .absolute(x, y)
                    .size(cell_w, cell_h)
                    .a11y_hidden()
                    .ime_cursor()
                    .ime_option_as_alt(s.terminal_option_meta()),
            )
            .children(tab.preedit.as_ref().map(|pre| render_preedit(pre, snap, x, y, cell_h, style)));
    }

    let outer = row()
        .key(VIEWPORT_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pl(PAD_X)
        .pr(PAD_X - SCROLLBAR_W)
        .pt(PAD_Y)
        .pb(PAD_Y)
        .cursor(Cursor::Text)
        .pointer_buttons([PointerButton::Middle]);
    let outer = attach_viewport_handlers::<H>(outer, input);

    let scrollbar = if a11y_active {
        if snap.scrollbar.total > snap.scrollbar.len && snap.scrollbar.total > 0 {
            render_scrollbar::<H>(p, ws_key, &tab.id, &snap.scrollbar, body_h)
        } else {
            el().key("terminal-scrollbar-empty").w(SCROLLBAR_W).h(body_h)
        }
    } else {
        let sb_cfg = ScrollbarIslandCfg { ws_key: ws_key.to_owned(), tab_id: tab.id.clone(), body_h };
        el().key("terminal-scrollbar-region")
            .w(SCROLLBAR_W)
            .h(body_h)
            .retained(&tab.retained.scrollbar, move |host: &H, cx: &mut Cx<H>| {
                build_scrollbar_island(host, cx, &sb_cfg)
            })
    };

    let marks = if a11y_active {
        el().key("terminal-marks-a11y")
            .absolute(0.0, PAD_Y)
            .w(PAD_X)
            .h(avail_h)
            .clip_soft(0.0)
            .children(render_marks(p, snap, cell_h))
    } else {
        let marks_cfg = MarksIslandCfg {
            ws_key: ws_key.to_owned(),
            tab_id: tab.id.clone(),
            cell_h,
            avail_h,
        };
        el().key("terminal-marks-region")
            .absolute(0.0, PAD_Y)
            .w(PAD_X)
            .h(avail_h)
            .clip_soft(0.0)
            .retained(&tab.retained.marks, move |host: &H, cx: &mut Cx<H>| {
                build_marks_island(host, cx, &marks_cfg)
            })
    };

    outer
        .child(marks)
        .child(canvas_layer)
        .child(spacer())
        .child(scrollbar)
}

/// Isolated [`rune::RetainedRegion`] builder for the live terminal grid, cursor, find highlights,
/// hovered link underlines, and quote anchor mark. Runs directly during `CommitKind::Retained`
/// without invoking root `App::view()`.
fn build_screen_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &ScreenIslandCfg,
) -> El {
    let p = host.terminal_palette(cx.system_dark(), cx.system_contrast(), cx.system_increased_contrast());
    let pane = host.terminal_untracked();
    let base = el().key("terminal-screen-live").w(cfg.clip_w).h(cfg.avail_h);
    let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    else {
        return base;
    };
    let snap_gen = tab.session.generation();
    let snap = if cfg.shown { tab.session.snapshot() } else { tab.session.peek() };
    populate_screen_layer(base, host, &p, tab, (snap_gen, &snap), cfg, |grid_el| grid_el.key("terminal-grid"))
}

/// Isolated [`rune::RetainedRegion`] builder for the terminal scrollback scrollbar thumb.
fn build_scrollbar_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &ScrollbarIslandCfg,
) -> El {
    let p = host.terminal_palette(cx.system_dark(), cx.system_contrast(), cx.system_increased_contrast());
    let pane = host.terminal_untracked();
    if let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    {
        let sb = tab.session.peek().scrollbar;
        if sb.total > sb.len && sb.total > 0 {
            return render_scrollbar::<H>(&p, &cfg.ws_key, &cfg.tab_id, &sb, cfg.body_h);
        }
    }
    el().key("terminal-scrollbar-empty").w(SCROLLBAR_W).h(cfg.body_h)
}

/// Isolated [`rune::RetainedRegion`] builder for OSC 133 finished-command margin marks.
fn build_marks_island<H: TerminalSurfaceHost + 'static>(
    host: &H,
    cx: &mut Cx<H>,
    cfg: &MarksIslandCfg,
) -> El {
    let p = host.terminal_palette(cx.system_dark(), cx.system_contrast(), cx.system_increased_contrast());
    let pane = host.terminal_untracked();
    let base = el().key("terminal-marks-live").w(PAD_X).h(cfg.avail_h);
    if let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    {
        let snap = tab.session.peek();
        let marks_hash = crate::retained::hash_marks(&snap);
        tab.retained.last_marks_hash.set(marks_hash);
        if !snap.marks.is_empty() {
            return base.children(render_marks(&p, &snap, cfg.cell_h));
        }
    }
    base
}

/// The selection's last row and the first selected column on it.
pub(crate) fn selection_corner(snap: &TerminalSnapshot) -> Option<(u16, u16)> {
    snap.screen_rows
        .iter()
        .enumerate()
        .rev()
        .find_map(|(r, row)| row.bg_spans.iter().find(|s| s.selected).map(|s| (s.start_col, r as u16)))
}
