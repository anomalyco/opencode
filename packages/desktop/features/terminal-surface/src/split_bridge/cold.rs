//! Cold submodule bindings reachable exclusively through [`super::install_for`].
//!
//! Every entry point bounds `H: 'static` only (never `TerminalSurfaceHost`) so `terminal_overlays`
//! cannot emit an `<App as TerminalSurfaceHost>` vtable relocation into `shared.wasm`.

#![forbid(unsafe_code)]

use std::any::Any;

use opencode_ui::palette::Pal;
use rune::{Cx, El};

use super::{OverlayHooks, core_ops, fallback};
use crate::grid::quote;
use crate::{find, links, menu, narrow, osc8, paste, touch_keys};

fn osc8_dialog_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
    let Some(cx) = cx.downcast_ref::<Cx<H>>() else {
        return Vec::new();
    };
    osc8::dialog_any::<H>(host, p, cx)
}

fn paste_dialog_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
    let Some(cx) = cx.downcast_ref::<Cx<H>>() else {
        return Vec::new();
    };
    paste::dialog_any::<H>(host, p, cx)
}

fn touch_keys_bar_hook<H: 'static>(host: &dyn Any, p: &Pal, wk: &str, tab_id: &str) -> El {
    if core_ops::as_host(host).is_none() {
        return fallback::touch_keys(p);
    }
    touch_keys::bar_any::<H>(host, p, wk, tab_id)
}

fn narrow_view_hook<H: 'static>(host: &dyn Any, p: &Pal, sid: &str) -> El {
    narrow::view_any::<H>(host, p, sid)
}

pub(super) fn build<H: 'static>() -> OverlayHooks {
    OverlayHooks {
        find_open: find::open_impl,
        find_bar: find::bar_impl::<H>,
        menu_open: menu::open_impl,
        osc8_dialog: osc8_dialog_hook::<H>,
        osc8_answer: osc8::answer_impl,
        paste_dialog: paste_dialog_hook::<H>,
        paste_answer: paste::answer_paste_impl,
        touch_keys_bar: touch_keys_bar_hook::<H>,
        narrow_view: narrow_view_hook::<H>,
        quote_bar: quote::render_bar_impl::<H>,
        quote_origin: quote::origin_impl,
        links_follow: links::follow_with_flags,
    }
}
