//! Lazy WebAssembly code-splitting boundary (`#[rune::split("inbox_ui")]`) for the rendered prompt
//! queue tray, row launch/descent animations, and per-message send-status footer.
//!
//! `opencode-feature-inbox` has no `build.rs` check-cfg for `rune_wasm_split`, so
//! `ui_split_bridge` compiles strictly under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install both `InboxUiCoreOps` and live hooks synchronously via [`install_eager`] before Frame 0;
//! split `wasm32` builds install `InboxUiCoreOps` synchronously from the already-loaded `inbox`
//! chunk (`inbox_ui_core_ops`), drive loads through `HookSplitSpec` (`HookMode::Retryable`,
//! `StaleToast::Once`) with `0` new `App` fields, and reuse `send_failed::fallback::{panel_el,
//! footer_el}` so `inbox_ui` is never fetched during idle single-turn chat without queued rows or
//! failed/slow/waiting footers. Hosted via `#[path = "ui_split.rs"]` from `queue/split.rs`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_inbox::ui_split_bridge;
    ui_split_bridge::install_core_ops(ui_split_bridge::build_core_ops::<crate::App>());
    ui_split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    cancel_for_server, cancel_for_sessions, dismiss_row, enqueue_card, enqueue_target,
    flush_descents, footer, launch_row_steer, on_close, on_inbox_ready, panel, poll_if_pending,
    setup_waker,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::RefCell;

    use opencode_feature_inbox::send_failed::{Phase, SlowSend, State};
    use opencode_feature_inbox::ui_split_bridge::{self, EnqueueTarget, LoadState};
    use opencode_kernel::Slot;
    use opencode_kit::async_task::try_block_on_ready;
    use opencode_kit::servers::ServerKey;
    use opencode_ui::palette::Pal;
    use rune::tracked::Paused;
    use rune::{El, Tracked, Tx, WakeKey, Waker};

    use crate::queue::QUEUE_OPS;
    use crate::queue::split::INBOX_SPLIT;
    use crate::send_failed::fallback::{footer_el, panel_el};
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant,
    };
    use crate::surfaces::split::{ActionOrigin, LoadPhase, reload_browser_page, toast_load_failure};
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"inb_ui_0"`, LSB `0`, disjoint from all other split keys).
    const INBOX_UI_WAKE_KEY: WakeKey = WakeKey::new(0x696e_625f_7569_5f30);
    const SURFACE_NAME: &str = "queued messages";

    struct Demand {
        panel: Option<(ActionOrigin, String)>,
        footer: Option<(ActionOrigin, String, String)>,
    }

    #[derive(Clone, Copy)]
    enum FooterKind { None, Sending, NeedUi { sending_ok: bool } }

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static DEMAND: RefCell<Demand> = const { RefCell::new(Demand { panel: None, footer: None }) };
    }

    #[allow(unused_braces)]
    mod core_loader {
        use opencode_feature_inbox::ui_split_bridge::{self, InboxUiCoreOps};
        use crate::App;

        #[rune::split("inbox", symbol = "inbox_ui_core_ops")]
        pub(super) async fn load_inbox_ui_core_ops() -> InboxUiCoreOps {
            ui_split_bridge::build_core_ops::<App>()
        }
    }

    #[allow(unused_braces)]
    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("inbox_ui")]
        pub(super) async fn load_inbox_ui_module() -> HookModule { HookModule(install_hooks) }
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: INBOX_UI_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || ui_split_bridge::register_host(|| SPEC.wake()),
        has_request: ui_split_bridge::has_request,
        take_requests: ui_split_bridge::take_requests,
        set_loading: || ui_split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| ui_split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(|| { ui_split_bridge::reset_on_close(); clear_demand(); }),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed && ui_split_bridge::has_deferred() { touch_for_demand(s, tx); }
            }),
            on_retry_pending: Some(|s, tx| {
                if ui_split_bridge::has_deferred() { touch_for_demand(s, tx); }
            }),
        },
    };

    fn load_boxed() -> HookFuture { Box::pin(loader::load_inbox_ui_module()) }
    fn clear_demand() { DEMAND.with(|c| { let mut d = c.borrow_mut(); d.panel = None; d.footer = None; }); }
    fn demand_flags() -> (bool, bool) { DEMAND.with(|c| { let d = c.borrow(); (d.panel.is_some(), d.footer.is_some()) }) }
    fn has_recorded_demand() -> bool { let (hp, hf) = demand_flags(); hp || hf }

    fn load_phase() -> LoadPhase {
        match ui_split_bridge::load_state() {
            LoadState::Idle if ui_split_bridge::has_request() => LoadPhase::Requested { retry: false },
            LoadState::Idle => LoadPhase::Idle,
            LoadState::Loading => LoadPhase::Requested { retry: false },
            LoadState::Ready => LoadPhase::Initialized,
            LoadState::Failed { stale } => LoadPhase::Failed { stale },
        }
    }

    fn touch_for_demand(s: &App, tx: &mut Tx) {
        let (hp, hf) = demand_flags();
        if hp || !hf {
            if s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some() { s.kernel.slots.touch(&INBOX_SPLIT); }
            if s.kernel.slots.try_untracked(&QUEUE_OPS).is_some() { s.kernel.slots.touch(&QUEUE_OPS); }
        }
        if hf || !hp { Tracked::touch(&s.unsent); }
        invalidate_instant(tx);
    }

    fn install_core_when_loaded() -> bool {
        if ui_split_bridge::has_core_ops() { return true; }
        if rune::split::is_chunk_loaded("inbox")
            && let Some(Ok(ops)) = try_block_on_ready(core_loader::load_inbox_ui_core_ops())
        {
            ui_split_bridge::install_core_ops(ops);
            return true;
        }
        false
    }

    fn has_panel_rows_untracked(s: &App, sid: &str) -> bool {
        let _paused = Paused::new();
        if s.dock_shown() { return false; }
        let inbox = Tracked::untracked(&s.inboxes).get(sid);
        match s.kernel.slots.try_untracked(&QUEUE_OPS).and_then(|ops| ops.for_server(s.checkout.active_untracked()).get(sid)) {
            Some(q) => q.has_rows(inbox),
            None => inbox.is_some_and(|i| i.queued().next().is_some()),
        }
    }

    fn footer_kind(s: &App, id: &str, tracked: bool) -> (FooterKind, Option<String>) {
        let sent = if tracked { s.unsent.get(id) } else { Tracked::untracked(&s.unsent).get(id) };
        let Some(sent) = sent else { return (FooterKind::None, None) };
        if sent.journaled && sent.phase != Phase::Accepted {
            let in_inbox = || {
                let ib = if tracked { s.inboxes.get(&sent.session) } else { Tracked::untracked(&s.inboxes).get(&sent.session) };
                ib.is_some_and(|i| !i.items.is_empty() && i.item_revision(&sent.id).is_some())
            };
            let kind = match &sent.phase {
                Phase::Accepted | Phase::Preparing => FooterKind::None,
                Phase::Sending { then: None, slow, .. } if *slow != SlowSend::Slow => {
                    if sent.creates() || in_inbox() { FooterKind::None } else { FooterKind::Sending }
                }
                Phase::Waiting { why } if why.is_empty() && (in_inbox() || (sent.creates() && s.queue.starts.has(&sent.session))) => FooterKind::None,
                _ => FooterKind::NeedUi { sending_ok: !sent.creates() && matches!(sent.phase, Phase::Sending { .. }) },
            };
            return (kind, matches!(kind, FooterKind::NeedUi { .. }).then(|| sent.session.clone()));
        }
        match sent.state() {
            State::Unconfirmed | State::Failed => (FooterKind::NeedUi { sending_ok: false }, Some(sent.session.clone())),
            _ => (FooterKind::None, None),
        }
    }

    fn footer_needs_ui_untracked(s: &App, id: &str) -> bool {
        let _paused = Paused::new();
        matches!(footer_kind(s, id, false).0, FooterKind::NeedUi { .. })
    }

    fn record_panel_demand(s: &App, sid: &str) {
        let _paused = Paused::new();
        if DEMAND.with(|c| c.borrow().panel.as_ref().is_some_and(|(o, prev)| prev.as_str() == sid && o.matches_foreground(s))) {
            return;
        }
        let origin = ActionOrigin::capture_for_session(s, Some(sid));
        DEMAND.with(|c| c.borrow_mut().panel = Some((origin, sid.to_owned())));
    }

    fn record_footer_demand(s: &App, sid: String, id: &str) {
        let _paused = Paused::new();
        if DEMAND.with(|c| c.borrow().footer.as_ref().is_some_and(|(o, ps, pi)| ps.as_str() == sid.as_str() && pi.as_str() == id && o.matches_foreground(s))) {
            return;
        }
        let origin = ActionOrigin::capture_for_session(s, Some(&sid));
        DEMAND.with(|c| c.borrow_mut().footer = Some((origin, sid, id.to_owned())));
    }

    fn prune_and_has_demand(s: &App) -> bool {
        DEMAND.with(|cell| {
            let mut d = cell.borrow_mut();
            if let Some((origin, sid)) = &d.panel && (!origin.matches_foreground(s) || !has_panel_rows_untracked(s, sid)) { d.panel = None; }
            if let Some((origin, _, id)) = &d.footer && (!origin.matches_foreground(s) || !footer_needs_ui_untracked(s, id)) { d.footer = None; }
            d.panel.is_some() || d.footer.is_some()
        })
    }

    fn reset_unsettled_driver(s: &mut App) {
        if matches!(ui_split_bridge::load_state(), LoadState::Ready | LoadState::Failed { stale: true }) { return; }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }

    fn drain_driver_reset(s: &mut App, tx: &mut Tx) {
        if ui_split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
            tx.cancel_wake(INBOX_UI_WAKE_KEY);
        }
    }

    fn cancel_if_unsettled(s: &mut App, tx: Option<&mut Tx>) {
        if ui_split_bridge::is_ready() { return; }
        clear_demand();
        ui_split_bridge::cancel_pending();
        if !ui_split_bridge::take_driver_reset() { return; }
        reset_unsettled_driver(s);
        if let Some(tx) = tx { tx.cancel_wake(INBOX_UI_WAKE_KEY); return; }
        let _paused = Paused::new();
        s.later(Box::new(|_, tx| {
            if ui_split_bridge::load_state() != LoadState::Loading { tx.cancel_wake(INBOX_UI_WAKE_KEY); }
        }));
    }

    fn retry_load(s: &mut App, tx: &mut Tx) {
        tx.instant();
        if ui_split_bridge::is_ready() { return; }
        if !prune_and_has_demand(s) && let Route::Session { id, .. } = Tracked::untracked(&s.route).clone() {
            if has_panel_rows_untracked(s, &id) {
                record_panel_demand(s, &id);
            } else if let Some(fid) = Tracked::untracked(&s.unsent).latest_for_session(&id).map(str::to_owned)
                && footer_needs_ui_untracked(s, &fid)
            {
                record_footer_demand(s, id, &fid);
            }
        }
        if !has_recorded_demand() { cancel_if_unsettled(s, Some(tx)); return; }
        ui_split_bridge::request_retry();
        let _ = drive_poll(s, tx);
    }

    fn reload_or_toast(s: &mut App, tx: &mut Tx) {
        tx.instant();
        if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        ui_split_bridge::install_for::<App>();
        let deferred = ui_split_bridge::take_deferred();
        let (hp, hf) = demand_flags();
        if deferred || hp || hf { touch_for_demand(s, tx); } else { tx.instant(); }
        clear_demand();
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if ui_split_bridge::is_ready() { return false; }
        drain_driver_reset(s, tx);
        if !prune_and_has_demand(s) { cancel_if_unsettled(s, Some(tx)); return false; }
        let (hp, hf) = demand_flags();
        let panel_ready = hp && install_core_when_loaded();
        let footer_ready = hf && opencode_feature_inbox::send_failed::split_bridge::is_ready();
        if !panel_ready && !footer_ready { return false; }
        SPEC.poll(s, tx)
    }

    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }

    pub(in super::super) fn on_inbox_ready() {
        if ui_split_bridge::is_ready() || ui_split_bridge::needs_poll() || has_recorded_demand() {
            let _ok = install_core_when_loaded();
        }
    }

    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        clear_demand();
        if ui_split_bridge::take_driver_reset() { reset_unsettled_driver(s); }
    }

    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        if ui_split_bridge::is_ready() || (!ui_split_bridge::needs_poll() && !has_recorded_demand()) { return false; }
        drain_driver_reset(s, tx);
        if !prune_and_has_demand(s) { cancel_if_unsettled(s, Some(tx)); return false; }
        if ui_split_bridge::has_request() { return drive_poll(s, tx); }
        false
    }

    fn cancel_matching(s: &mut App, server: &ServerKey, ids: Option<&[String]>) {
        if ui_split_bridge::is_ready() || !has_recorded_demand() { return; }
        let active = same_peer_key(s.checkout.active_untracked(), server);
        let drop_entry = |o: &ActionOrigin, sid: &str| {
            (o.belongs_to_server(server) || (active && o.server.is_none()))
                && ids.is_none_or(|l| l.iter().any(|x| x.as_str() == sid))
        };
        let empty = DEMAND.with(|cell| {
            let mut d = cell.borrow_mut();
            if d.panel.as_ref().is_some_and(|(o, sid)| drop_entry(o, sid)) { d.panel = None; }
            if d.footer.as_ref().is_some_and(|(o, sid, _)| drop_entry(o, sid)) { d.footer = None; }
            d.panel.is_none() && d.footer.is_none()
        });
        if empty { cancel_if_unsettled(s, None); }
    }

    pub(in super::super) fn cancel_for_server(s: &mut App, server: &ServerKey) { cancel_matching(s, server, None); }
    pub(in super::super) fn cancel_for_sessions(s: &mut App, server: &ServerKey, ids: &[String]) { cancel_matching(s, server, Some(ids)); }

    pub(in super::super) fn panel(s: &App, p: &Pal, sid: &str, busy: bool) -> El {
        if ui_split_bridge::is_ready() { return ui_split_bridge::panel_any(s, p, sid, busy); }
        if s.dock_shown() || !crate::queue::has_rows(s, sid) {
            return panel_el(p, LoadPhase::Idle, false, retry_load, reload_or_toast);
        }
        ui_split_bridge::subscribe_ready();
        record_panel_demand(s, sid);
        ui_split_bridge::request_load_if_idle();
        panel_el(p, load_phase(), true, retry_load, reload_or_toast)
    }

    pub(in super::super) fn footer(s: &App, p: &Pal, id: &str) -> Option<El> {
        if ui_split_bridge::is_ready() { return ui_split_bridge::footer_any(s, p, id); }
        match footer_kind(s, id, true) {
            (FooterKind::None, _) => None,
            (FooterKind::Sending, _) => footer_el(p, id, LoadPhase::Requested { retry: false }, true, retry_load, reload_or_toast),
            (FooterKind::NeedUi { sending_ok }, session) => {
                ui_split_bridge::subscribe_ready();
                if let Some(sid) = session { record_footer_demand(s, sid, id); }
                ui_split_bridge::request_load_if_idle();
                footer_el(p, id, load_phase(), sending_ok, retry_load, reload_or_toast)
            }
        }
    }

    pub(in super::super) fn dismiss_row(s: &App, sid: &str, tx: Option<&mut Tx>) {
        if ui_split_bridge::is_ready() { ui_split_bridge::dismiss_row_any(s, sid, tx); }
    }
    pub(in super::super) fn flush_descents(s: &mut App, tx: &mut Tx) -> bool {
        ui_split_bridge::is_ready() && ui_split_bridge::flush_descents_any(s, tx)
    }
    pub(in super::super) fn launch_row_steer(s: &App, sid: &str, from: &str, id: &str, target: &str, tx: &mut Tx) {
        if ui_split_bridge::is_ready() { ui_split_bridge::launch_row_steer_any(s, sid, from, id, target, tx); } else { tx.instant(); }
    }
    pub(in super::super) fn enqueue_target(s: &mut App, sid: &str, id: &str, tx: &mut Tx) -> EnqueueTarget {
        if ui_split_bridge::is_ready() { ui_split_bridge::enqueue_target_any(s, sid, id, tx) } else { None }
    }
    pub(in super::super) fn enqueue_card(s: &mut App, sid: &str, prompt: &str, file: &str, caption: impl Fn(&Pal) -> El + 'static, tx: &mut Tx) {
        if ui_split_bridge::is_ready() { ui_split_bridge::enqueue_card_any(s, sid, prompt, file, Box::new(caption), tx); }
    }
}
