//! Cold submodule bindings reachable exclusively through [`super::install_for`].

#![forbid(unsafe_code)]

use std::any::Any;

use opencode_ui::palette::Pal;
use rune::{Cx, El, el};

use super::{OverlayHooks, fallback};
use crate::grid::quote;
use crate::{TerminalSurfaceHost, find, links, menu, narrow, osc8, paste, rename, touch_keys};

fn osc8_dialog_hook<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    cx: &dyn Any,
) -> Vec<El> {
    let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
        return Vec::new();
    };
    osc8::dialog_impl(s, p, cx)
}

fn paste_dialog_hook<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    cx: &dyn Any,
) -> Vec<El> {
    let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
        return Vec::new();
    };
    paste::dialog_impl(s, p, cx)
}

fn touch_keys_bar_hook<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    wk: &str,
    tab_id: &str,
) -> El {
    let Some(s) = host.downcast_ref::<H>() else {
        return fallback::touch_keys(p);
    };
    touch_keys::bar_impl(s, p, wk, tab_id)
}

fn narrow_view_hook<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    sid: &str,
) -> El {
    let Some(s) = host.downcast_ref::<H>() else {
        return el();
    };
    narrow::view_impl(s, p, sid)
}

fn rename_field_hook<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    id: &str,
) -> Option<El> {
    let s = host.downcast_ref::<H>()?;
    rename::field(s, p, id)
}

pub(super) fn build<H: TerminalSurfaceHost + 'static>() -> OverlayHooks {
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
        rename_field: rename_field_hook::<H>,
        rename_menu: rename::menu,
        rename_start: rename::start,
        rename_poll: rename::poll,
        rename_reply: rename::apply_rename_reply,
    }
}
