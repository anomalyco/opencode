//! CEF render, display, load, request/navigation handlers, and input translation helpers.

use std::sync::mpsc::Sender;

use cef::{Browser, CefString, Frame, ImplBrowser, ImplBrowserHost, ImplFrame};

use crate::output::Output;
use crate::wire::EngineMsg;

mod display_load;
mod input;
mod render;
mod request;

pub use crate::cdp_ledger::{CdpPending, PendingClear, TabCdpObserver};
pub use display_load::{TabDisplayHandler, TabLoadHandler};
pub use input::{ascii_vk, cef_mods, event_flag, mac_key_code, native_key_code, wheel_delta};
#[cfg(target_os = "macos")]
pub use render::lookup_mach_port;
#[cfg(target_os = "macos")]
pub(crate) use render::{
    clear_macos_tab_accepted_frame, note_macos_tab_accepted_frame, reset_macos_accepted_frames,
    seen_macos_tab_accepted_frame, seen_macos_tab_attempted_accel_frame,
};
pub use render::{Failures, FrameRing, TabRenderHandler, ViewRectState};
pub use request::{TabExtPolicy, TabRequestHandler, TabResourceRequestHandler};

fn is_about_blank(url: &str) -> bool {
    url.trim().eq_ignore_ascii_case("about:blank")
}

fn cef_frame_id(frame: &Frame) -> String {
    CefString::from(&frame.identifier()).to_string()
}

fn emit_refused(out_tx: &Output, tab_id: u64, refusal: browser_policy::Refusal) {
    let _ = out_tx.send(EngineMsg::Refused {
        tab_id,
        reason: refusal.code().to_owned(),
    });
}

fn emit_tab_meta(
    events: &Sender<crate::Event>,
    tab_id: u64,
    url: Option<String>,
    title: Option<String>,
    loading: Option<bool>,
    audible: Option<bool>,
) {
    let _ = events.send(crate::Event::TabMeta {
        tab_id,
        url,
        title,
        loading,
        audible,
    });
}

fn block_device_guards_for_browser(browser: Option<&Browser>, url: &str) {
    if let Some(ctx) = browser.and_then(|b| b.host()).and_then(|h| h.request_context()) {
        crate::permissions::block_device_permission_guards_for_origin(&ctx, url);
    }
}

fn emit_web_nav(
    events: &Sender<crate::Event>,
    tab_id: u64,
    frame: Option<&Frame>,
    url: String,
    kind: crate::extensions::web_nav::WebNavKind,
) {
    let Some(f) = frame else { return };
    let is_main = f.is_main() == 1;
    let frame_id = cef_frame_id(f);
    let parent_cef_id = (!is_main)
        .then(|| f.parent().map(|p| cef_frame_id(&p)))
        .flatten();
    let _ = events.send(crate::Event::WebNav(crate::extensions::web_nav::WebNavSignal {
        tab_id,
        cef_frame_id: frame_id,
        parent_cef_id,
        is_main,
        url,
        kind,
    }));
}
