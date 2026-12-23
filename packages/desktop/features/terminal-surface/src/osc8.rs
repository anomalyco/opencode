//! OSC 8 terminal hyperlink confirmation modal (`packages/gui-plugins/src/terminal/terminal.tsx:325`,
//! `hover-label.ts`). When an OSC 8 hyperlink's target URI differs from the visible cell text shown
//! in the terminal (or uses a non-web scheme), the user confirms the real target before anything
//! opens — preventing ANSI hyperlink spoofing.

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_SMALL};
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, Direction, El, TextStyle, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant};

use crate::{FocusClaimEvent, TerminalSurfaceHost, ops};

/// Kernel overlay ID for the terminal OSC 8 hyperlink confirmation modal.
pub const OSC8_OVERLAY_ID: &str = "terminal.osc8";

const BODY: TextStyle = UI.lh(18.0);
const CODE_TARGET: TextStyle = UI_SMALL.mono().lh(18.0);
const CODE_DOMAIN: TextStyle = TextStyle::new(12.0, 530.0).mono().lh(18.0);

/// An OSC 8 link click waiting on user confirmation.
#[derive(Clone, Debug)]
pub struct Pending {
    pub ws: String,
    pub sid: String,
    pub visible: String,
    pub url: String,
    pub shift: bool,
}

fn matches_routed_server(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    host.is_story_stage()
        || (host.is_checked_out_server_routed()
            && ws.split_once('\0').is_some_and(|(srv, _)| srv == ops::server_id_str(host)))
}

/// Cancels a pending OSC 8 confirmation modal whose server is no longer routed, removing its
/// kernel overlay blocker without reclaiming focus or bumping state when absent.
pub(crate) fn dismiss_stale(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let h: &dyn TerminalSurfaceHost = &*host;
    let stale = h
        .terminal_untracked()
        .pending_osc8
        .as_ref()
        .is_some_and(|p| !matches_routed_server(h, &p.ws));
    if stale {
        answer(host, false, tx);
    }
    stale
}

/// Opens the confirmation modal for an OSC 8 terminal hyperlink.
pub fn ask(host: &mut dyn TerminalSurfaceHost, pending: Pending, _tx: &mut Tx) {
    host.terminal_mut().pending_osc8 = Some(pending);
    host.on_overlay_opened(OSC8_OVERLAY_ID, None);
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::request_overlay();
}

/// Opens the confirmation modal from code already running inside `terminal_overlays` (so no
/// load request is issued and `split_bridge::request_overlay` stays out of `shared.wasm`).
#[cfg(target_arch = "wasm32")]
pub(crate) fn ask_loaded(host: &mut dyn TerminalSurfaceHost, pending: Pending) {
    host.terminal_mut().pending_osc8 = Some(pending);
    host.on_overlay_opened(OSC8_OVERLAY_ID, None);
}

/// Dismisses a pending OSC 8 modal while the `terminal_overlays` chunk is still unloaded.
#[cfg(target_arch = "wasm32")]
pub(crate) fn dismiss_unloaded(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    let Some(p) = host.terminal_mut().pending_osc8.take() else { return };
    tx.animated();
    host.on_overlay_closed(OSC8_OVERLAY_ID);
    if matches_routed_server(host, &p.ws) {
        drop(host.terminal_mut().focus_claim.step(FocusClaimEvent::Request));
    }
}

/// Handles Cancel (`false`) or Open (`true`) on the OSC 8 confirmation modal.
pub fn answer(host: &mut dyn TerminalSurfaceHost, open: bool, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::osc8_answer(host, open, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        answer_impl(host, open, tx);
    }
}

fn is_routed_overlay(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::core_ops::is_routed_server(host, ws)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        matches_routed_server(host, ws)
    }
}

pub(crate) fn answer_impl(host: &mut dyn TerminalSurfaceHost, open: bool, tx: &mut Tx) {
    let Some(p) = host.terminal_mut().pending_osc8.take() else { return };
    tx.animated();
    host.on_overlay_closed(OSC8_OVERLAY_ID);
    if !is_routed_overlay(host, &p.ws) {
        return;
    }
    if open {
        if browser_policy::is_http_with_credentials(&p.url) {
            return;
        }
        let is_file = p.url.trim().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
        if is_file || browser_policy::is_raw_unc_href(&p.url) {
            host.open_link(&p.sid, &p.url, tx);
        } else {
            host.open_web_link(&p.sid, &p.url, p.shift, tx);
        }
    } else {
        drop(host.terminal_mut().focus_claim.step(FocusClaimEvent::Request));
    }
}

trait Osc8DialogOps {
    fn window(&self, zoom: f32) -> [f32; 2];
    fn wire_answer_btn(&self, btn: Button, open: bool) -> Button;
    fn wire_modal(&self, card: El) -> El;
}

const _: Option<&dyn Osc8DialogOps> = None;

struct HostOsc8<'a, H>(&'a Cx<H>);

#[cfg(target_arch = "wasm32")]
impl<H: 'static> Osc8DialogOps for HostOsc8<'_, H> {
    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }

    fn wire_answer_btn(&self, btn: Button, open: bool) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| answer_impl(h, open, tx));
        })
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| {
            crate::split_bridge::core_ops::with_host_mut(s, |h| answer_impl(h, false, tx));
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: TerminalSurfaceHost + 'static> Osc8DialogOps for HostOsc8<'_, H> {
    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }

    fn wire_answer_btn(&self, btn: Button, open: bool) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| answer(s, open, tx))
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| answer(s, false, tx))
    }
}

/// Renders the OSC 8 confirmation modal while open (`DialogSize::Normal`, `Fit::Content`).
pub fn dialog<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    #[cfg(target_arch = "wasm32")]
    {
        let Some(pending) = &s.terminal().pending_osc8 else { return Vec::new() };
        if !matches_routed_server(s, &pending.ws) {
            return Vec::new();
        }
        crate::split_bridge::osc8_dialog(s, p, cx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        dialog_impl(s, p, cx)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn dialog_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = crate::split_bridge::core_ops::as_host(host) else {
        return Vec::new();
    };
    dialog_inner(s, p, &HostOsc8(cx))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dialog_impl<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    dialog_inner(s, p, &HostOsc8(cx))
}

#[inline(never)]
fn dialog_inner(s: &dyn TerminalSurfaceHost, p: &Pal, ops: &dyn Osc8DialogOps) -> Vec<El> {
    let Some(pending) = &s.terminal().pending_osc8 else { return Vec::new() };
    if !is_routed_overlay(s, &pending.ws) {
        return Vec::new();
    }
    let win = ops.window(s.zoom());
    let k = &kit(p);
    let cancel = ops
        .wire_answer_btn(button(t!("common.cancel"), ButtonVariant::Ghost), false)
        .build(k)
        .key("terminal-osc8-cancel")
        .focus_default(p)
        .autofocus();
    let confirm = ops
        .wire_answer_btn(button(t!("rune.terminal.link.open"), ButtonVariant::Contrast), true)
        .build(k)
        .key("terminal-osc8-confirm")
        .focus_default(p);

    let display = browser_policy::format_osc8_target(&pending.url);
    let mut target_box = col()
        .key("terminal-osc8-target")
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(6.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border_muted))
        .clip_soft(0.0);
    let has_domain = !display.registrable.is_empty();
    if has_domain {
        let mut host_row = row().key("terminal-osc8-host").dir(Direction::Ltr).w_full().min_w(0.0);
        if !display.host_prefix.is_empty() {
            host_row = host_row.child(text(display.host_prefix).font(CODE_TARGET).color(p.muted));
        }
        host_row = host_row.child(
            text(display.registrable)
                .key("terminal-osc8-domain")
                .font(CODE_DOMAIN)
                .color(p.text),
        );
        if !display.host_suffix.is_empty() {
            host_row = host_row.child(text(display.host_suffix).font(CODE_TARGET).color(p.muted));
        }
        target_box = target_box.child(host_row);
    }
    target_box = target_box.child(
        text(display.url_display)
            .key("terminal-osc8-url")
            .font(CODE_TARGET)
            .color(if has_domain { p.muted } else { p.text })
            .dir(Direction::Ltr)
            .wrap(),
    );

    let card = dialog_card(p, DialogKind::Form)
        .key("terminal-osc8-dialog")
        .label_static(t!("rune.terminal.link.confirm"))
        .w_full()
        .padding(20.0)
        .gap(12.0)
        .child(text(t!("rune.terminal.link.confirm")).font(TITLE).color(p.text))
        .child(text(t!("rune.terminal.link.description")).font(BODY).color(p.muted).wrap())
        .child(target_box)
        .child(row().w_full().justify_end().gap(8.0).pt(4.0).child(cancel).child(confirm));
    let card = ops.wire_modal(card);
    sized_modal("terminal-osc8", p, DialogSize::Normal, Fit::Content, win, card)
}
