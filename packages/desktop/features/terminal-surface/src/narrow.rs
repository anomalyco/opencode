//! The narrow window's Terminal view (`gui-plugins/src/terminal/panel.tsx` at the `mobile`
//! placement): a 49 pt bar of the session's terminals as panel tabs with `+` after them, over the
//! selected terminal. Shown on a session with none, it starts the first.

#[cfg(target_arch = "wasm32")]
use std::any::Any;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;

use opencode_i18n::t;
use opencode_ui::keymap::TERMINAL_NEW;
use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use opencode_ui::tab::TabExt;
use opencode_ui::virtual_key::with_prefixed_key;

#[cfg(not(target_arch = "wasm32"))]
use crate::side_ops;
use crate::{TerminalSurfaceHost, grid, ops, touch_keys};

/// Plain owned snapshot of the narrow terminal header and workspace state, captured inside
/// `terminal_surface` so `terminal_overlays` never touches `TerminalTab` or workspace maps.
pub(crate) struct NarrowState {
    pub(crate) wk: String,
    pub(crate) tabs: Vec<(String, String)>,
    pub(crate) active: Option<String>,
    pub(crate) failure: Option<String>,
    pub(crate) active_unmounted: bool,
    pub(crate) narrow_width: f32,
}

pub(crate) fn capture_state(s: &dyn TerminalSurfaceHost, sid: &str, dark: bool) -> NarrowState {
    let pane = s.terminal();
    pane.painted_dark.set(Some(dark));
    let wk = ops::terminal_workspace_key_for_session(s, sid);
    let ws = pane.workspaces.get(&wk);
    let active = ws.and_then(|w| w.active.clone().or_else(|| w.tabs.first().map(|t| t.id.clone())));
    let tabs = ws
        .map_or(&[][..], |w| w.tabs.as_slice())
        .iter()
        .map(|t| (t.id.clone(), t.display_title()))
        .collect();
    let failure = ws.and_then(|w| w.failure.clone());
    let active_unmounted = active.as_deref().is_some_and(|id| {
        ws.is_some_and(|w| {
            w.tabs.iter().any(|t| t.id == id && matches!(t.mount, crate::mount::Mount::Unmounted))
        })
    });
    NarrowState { wk, tabs, active, failure, active_unmounted, narrow_width: s.narrow_width() }
}

pub(crate) fn pick_tab_core(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str) {
    if let Some(tab) = ops::terminal_tab_mut(host, wk, id) {
        tab.session.request_reattach();
    }
    ops::select_terminal_tab(host, wk, id);
    ops::focus_terminal_surface(host);
}

pub(crate) fn render_pane_core<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    wk: &str,
    id: &str,
    size: (f32, f32),
    wake: bool,
) -> El {
    let pane = grid::render_narrow_terminal_pane(
        s,
        p,
        wk,
        Some(id),
        size,
        opencode_ui::scroller::device_scale(),
        !s.is_composer_focused(),
        true,
    );
    grid::mark_tab_narrow_shown(id);
    if wake {
        ops::terminal_waker(s)();
    }
    pane
}

fn pick_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::narrow_pick_tab(host, wk, id);
    #[cfg(not(target_arch = "wasm32"))]
    pick_tab_core(host, wk, id);
}

fn close_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::narrow_close_tab(host, wk, id, tx);
    #[cfg(not(target_arch = "wasm32"))]
    ops::close_terminal_tab(host, wk, id, tx);
}

fn new_tab(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::narrow_create_tab(host, tx);
    #[cfg(not(target_arch = "wasm32"))]
    side_ops::create_terminal_tab(host, None, tx);
}

trait NarrowTerminalOps {
    fn wire_close(&self, el: El, wk: String, id: String) -> El;
    fn wire_tab(&self, el: El, wk: String, id: String) -> El;
    fn wire_add(&self, el: El) -> El;
    fn render_pane(&self, p: &Pal, wk: &str, id: &str, size: (f32, f32), wake: bool) -> El;
    fn touch_bar(&self, p: &Pal, wk: &str, id: &str) -> El;
}

const _: Option<&dyn NarrowTerminalOps> = None;

#[cfg(target_arch = "wasm32")]
struct NarrowWasm<'a, H>(&'a dyn Any, PhantomData<fn(&mut H)>);

#[cfg(target_arch = "wasm32")]
impl<H: 'static> NarrowTerminalOps for NarrowWasm<'_, H> {
    fn wire_close(&self, el: El, wk: String, id: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| close_tab(h, &wk, &id, tx));
        })
    }

    fn wire_tab(&self, el: El, wk: String, id: String) -> El {
        let (wk_mid, mid) = (wk.clone(), id.clone());
        el.closable_tab(move |s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| close_tab(h, &wk_mid, &mid, tx));
        })
        .on_press(move |s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| pick_tab(h, &wk, &id, tx));
        })
    }

    fn wire_add(&self, el: El) -> El {
        el.on_press(|s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| new_tab(h, tx));
        })
    }

    fn render_pane(&self, p: &Pal, wk: &str, id: &str, size: (f32, f32), wake: bool) -> El {
        crate::split_bridge::core_ops::render_narrow_pane(self.0, p, wk, id, size, wake)
    }

    fn touch_bar(&self, p: &Pal, wk: &str, id: &str) -> El {
        touch_keys::bar_any::<H>(self.0, p, wk, id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: TerminalSurfaceHost + 'static> NarrowTerminalOps for H {
    fn wire_close(&self, el: El, wk: String, id: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| close_tab(s, &wk, &id, tx))
    }

    fn wire_tab(&self, el: El, wk: String, id: String) -> El {
        let (wk_mid, mid) = (wk.clone(), id.clone());
        el.closable_tab(move |s: &mut H, tx: &mut Tx| close_tab(s, &wk_mid, &mid, tx))
            .on_press(move |s: &mut H, tx: &mut Tx| pick_tab(s, &wk, &id, tx))
    }

    fn wire_add(&self, el: El) -> El {
        el.on_press(|s: &mut H, tx: &mut Tx| new_tab(s, tx))
    }

    fn render_pane(&self, p: &Pal, wk: &str, id: &str, size: (f32, f32), wake: bool) -> El {
        render_pane_core(self, p, wk, id, size, wake)
    }

    fn touch_bar(&self, p: &Pal, wk: &str, id: &str) -> El {
        touch_keys::bar_impl::<H>(self, p, wk, id)
    }
}

pub fn view<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, sid: &str) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::narrow_view(s, p, sid)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view_impl(s, p, sid)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn view_any<H: 'static>(host: &dyn Any, p: &Pal, sid: &str) -> El {
    let Some(state) = crate::split_bridge::core_ops::narrow_state(host, sid, p.dark) else {
        return el();
    };
    view_from_state(p, state, &NarrowWasm::<H>(host, PhantomData))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn view_impl<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, sid: &str) -> El {
    view_from_state(p, capture_state(s, sid, p.dark), s)
}

#[inline(never)]
fn view_from_state(p: &Pal, state: NarrowState, ops: &dyn NarrowTerminalOps) -> El {
    let has_failure = state.failure.is_some();
    let tabs = state.tabs.into_iter().fold(
        row().key("narrow-terminal-tabs").gap(8.0).center_y().min_w(0.0).scroll_x(),
        |strip, (id, title)| {
            let on = state.active.as_deref() == Some(id.as_str());
            let close_btn = ops.wire_close(close_button_shell(p), state.wk.clone(), id.clone());
            let tab = ops.wire_tab(tab_shell(p, &id, title, on, close_btn), state.wk.clone(), id);
            strip.child(tab)
        },
    );
    let add = ops.wire_add(add_button_shell(p));
    let size = rune::memo::layout_with("narrow-terminal-body", |r| (r[2], r[3]))
        .unwrap_or((state.narrow_width - 2.0, 600.0));
    let body = match (state.failure, state.active.as_deref()) {
        (Some(why), _) => col()
            .key("narrow-terminal-failed")
            .grow(1.0)
            .w_full()
            .center()
            .px(16.0)
            .child(text(why).font(UI).color(p.muted)),
        (None, Some(id)) => ops.render_pane(p, &state.wk, id, size, state.active_unmounted),
        (None, None) => col()
            .key("narrow-terminal-loading")
            .grow(1.0)
            .w_full()
            .center()
            .child(text(t!("plugin.terminal.loading")).font(UI).color(p.muted)),
    };
    let touch_bar = (opencode_ui::style::touch_controls() && !has_failure)
        .then(|| state.active.as_deref().map(|id| ops.touch_bar(p, &state.wk, id)))
        .flatten();
    frame_shell(p, bar_shell(p, tabs, add), body, touch_bar)
}

fn tab_shell(p: &Pal, id: &str, title: String, on: bool, close_btn: El) -> El {
    let h = if opencode_ui::style::touch_controls() { 36.0 } else { 28.0 };
    with_prefixed_key("narrow-terminal-tab-", id, |k| row().key(k))
        .role("tab")
        .label(title.clone())
        .focus_selected(on)
        .h(h)
        .pl(10.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if on { p.layer2 } else { Color::TRANSPARENT })
        .hover(if on { p.layer2 } else { p.hover })
        .child(text(title).font(UI).color(if on { p.text } else { p.muted }).truncate().max_w(160.0))
        .child(close_btn)
}

fn close_button_shell(p: &Pal) -> El {
    let sz = if opencode_ui::style::touch_controls() { 32.0 } else { 20.0 };
    row()
        .key("close")
        .role("button")
        .label_static(t!("common.closeTab"))
        .size(sz, sz)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.faint))
}

fn add_button_shell(p: &Pal) -> El {
    let sz = if opencode_ui::style::touch_controls() { 40.0 } else { 28.0 };
    row()
        .key("narrow-terminal-new")
        .role("button")
        .label_static(t!("plugin.terminal.command.new"))
        .help(t!("plugin.terminal.command.new"))
        .help_keys(TERMINAL_NEW.keycaps())
        .size(sz, sz)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::PLUS_SMALL, 20.0).color(p.icon))
}

fn bar_shell(p: &Pal, tabs: El, add: El) -> El {
    row()
        .key("narrow-terminal-bar")
        .w_full()
        .h(49.0)
        .min_h(49.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(tabs)
        .child(add)
}

fn frame_shell(p: &Pal, bar: El, body: El, touch_bar: Option<El>) -> El {
    col()
        .key("narrow-terminal")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .child(bar)
        .child(el().key("narrow-terminal-body").w_full().grow(1.0).min_h(0.0).clip_soft(0.0).child(body))
        .children(touch_bar)
}
