//! Lazy WebAssembly code-splitting boundary (`#[rune::split("subagent_shells")]`) for
//! `opencode-feature-subagents`' shell view, wire execution, capsule hold tracker, output
//! followers, tail state machine, and activity state machine. Unsplit `wasm32` calls
//! [`install_eager`] before Frame 0; split `wasm32` drives loads via `HookSplitSpec` (`0` new
//! `App` fields, `0` new scheduled systems, piggybacking on `subagents.shells` while pending).

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_subagents::shells::split_bridge::install_core_for::<crate::App>();
    opencode_feature_subagents::shells::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{ANCHOR_SENTINEL, anchor_capsule, cancel_for_server, dismiss_pending, drain_list_probes, forget_lists, has_pending_for, is_pending_open, on_activity_open_changed, on_close, poll_if_pending, render_pending_overlay, setup_waker, spawn_request, suppress_synthetic_close, visual_tag};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::{Cell, RefCell};
    use opencode_feature_subagents::{SubagentRequest, shells::{execute_shell_request, split_bridge::{self, LoadState, PendingUi}}};
    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use opencode_search::query::percent_encode;
    use opencode_ui::popover::{self, MENU};
    use rune::{Align, Cx, El, Side, Tracked, Transition, Tx, WakeKey, Waker, col, el, row, text, tracked::Paused};
    use rune_kit::ButtonVariant;
    use serde_json::Value;
    use session_view::{palette::Pal, style::{UI, activity_ring_sized, activity_ring_static}};
    use super::super::{POLL_STAMP, SHELLS, server_scope_of};
    use crate::{App, Route, Source, jobs::Apply, palette::kit, pill_menu::PillMenu, send_failed::ledger::ServerOrigin, servers::runtime::{same_peer_key, with_server}, widgets};
    use crate::surfaces::split::{ActionOrigin, MAX_PENDING_ACTIONS, reload_browser_page, skeleton_bar, toast_load_failure, hook_driver::{HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast}};

    /// Unique even ASCII `WakeKey` (`b"sub_shl0"`, LSB `0`, disjoint from all other split keys).
    const SUBAGENT_SHELLS_WAKE_KEY: WakeKey = WakeKey::new(0x7375_625f_7368_6c30);
    const SURFACE_NAME: &str = "background shells";
    pub(in super::super) const ANCHOR_SENTINEL: (usize, usize, usize) = (usize::MAX, 0, 0);

    #[derive(Clone)]
    struct PendingOrigin { origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool, restore_composer: bool }
    struct InFlightProbe { key: ServerKey, scope: String, dir: String, origin: ServerOrigin, epoch: u64 }

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static EXEC_HOOK: Cell<Option<fn(&App, SubagentRequest)>> = const { Cell::new(None) };
        static CLOSED: Cell<bool> = const { Cell::new(false) };
        static SUBAGENTS_SEEN_READY: Cell<bool> = const { Cell::new(false) };
        static SUPPRESS_NEXT_CLOSE: Cell<bool> = const { Cell::new(false) };
        static PENDING_ORIGIN: RefCell<Option<PendingOrigin>> = const { RefCell::new(None) };
        static IN_FLIGHT_PROBES: RefCell<Vec<InFlightProbe>> = const { RefCell::new(Vec::new()) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER, local: &LOCAL, wake_key: SUBAGENT_SHELLS_WAKE_KEY, load: load_boxed, poll_fn: drive_poll,
        register_host: || split_bridge::register_host(|| SPEC.wake()), has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests, set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }), on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME, stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                split_bridge::clear_pending_follow();
                if split_bridge::has_pending_ui() { if changed { touch_shells(s); tx.instant(); } } else if split_bridge::take_driver_reset() { reset_unsettled_driver(s); }
            }),
            on_retry_pending: Some(|s, tx| { if split_bridge::has_pending_ui() { touch_shells(s); tx.instant(); } }),
        },
    };

    fn same_scope(a: &str, b: &str) -> bool { if a.is_empty() || b.is_empty() { a.is_empty() && b.is_empty() } else { a == b || same_peer_key(&ServerKey::new(a), &ServerKey::new(b)) } }
    fn server_key_for_scope(s: &App, scope: &str) -> Option<ServerKey> {
        if scope.is_empty() { return None; }
        let (target, active) = (ServerKey::new(scope), s.checkout.active_untracked());
        if same_peer_key(active, &target) { Some(active.clone()) } else { s.checkout.keys_untracked_ref().find(|k| same_peer_key(k, &target)).cloned() }
    }
    fn touch_shells(s: &App) { if s.kernel.slots.contains(&SHELLS) { s.kernel.slots.touch(&SHELLS); } }
    fn activity_open_untracked(s: &App) -> bool { s.kernel.slots.try_untracked(&SHELLS).is_some_and(|sh| sh.activity.is_open()) }
    fn pill_menu_untracked(s: &App) -> PillMenu { let _p = Paused::new(); crate::pill_menu::current(s) }
    fn reset_unsettled_driver(s: &mut App) {
        if matches!(split_bridge::load_state(), LoadState::Ready | LoadState::Failed { stale: true }) { return; }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) { driver.disarm(); *driver = HookSplitDriver::default(); }
    }
    fn cancel_reset(s: &mut App, tx: Option<&mut Tx>) {
        if !split_bridge::take_driver_reset() { return; }
        reset_unsettled_driver(s);
        if let Some(tx) = tx { tx.cancel_wake(SUBAGENT_SHELLS_WAKE_KEY); return; }
        let _p = Paused::new();
        s.later(Box::new(|_, tx| { if split_bridge::load_state() != LoadState::Loading { tx.cancel_wake(SUBAGENT_SHELLS_WAKE_KEY); } }));
    }

    fn pending_origin_valid(s: &App, tracked: bool) -> bool {
        let Some(ctx) = PENDING_ORIGIN.with(|c| c.borrow().clone()) else { return false };
        let bg_on = if tracked { s.settings.background_activity != crate::settings::BackgroundActivity::Off } else { Tracked::untracked(&s.settings).background_activity != crate::settings::BackgroundActivity::Off };
        let same_route = if tracked { *s.route == ctx.route } else { *Tracked::untracked(&s.route) == ctx.route };
        let nav = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
        let settings = if tracked { s.settings_open() } else { s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open()) };
        if !bg_on || !ctx.origin.matches_server(s) || !same_route || nav != ctx.nav_index || settings != ctx.settings_open { return false; }
        if let Some(sid) = ctx.origin.session.as_deref() && (!ctx.origin.matches_target_session(s, sid) || s.session_untracked(sid).is_some_and(|i| i.parent.is_some())) { return false; }
        let loc_ok = if tracked { !crate::location_missing::replaces_composer(s) } else { let _p = Paused::new(); !crate::location_missing::replaces_composer(s) };
        loc_ok && (!tracked || (matches!(&*s.source, Source::Live { .. }) == ctx.origin.server.is_some()
            && ctx.origin.server.as_ref().is_none_or(|k| same_peer_key(k, crate::servers::runtime::active(s)))))
    }

    fn dismiss_pending_inner(s: &mut App, restore: bool, mut tx: Option<&mut Tx>) -> bool {
        if !split_bridge::cancel_pending_ui() { PENDING_ORIGIN.with(|c| *c.borrow_mut() = None); return false; }
        let (was_valid, ctx) = (pending_origin_valid(s, false), PENDING_ORIGIN.with(|c| c.borrow_mut().take()));
        SUPPRESS_NEXT_CLOSE.set(false); touch_shells(s); crate::pill_menu::close(s, PillMenu::Activity); cancel_reset(s, tx.as_deref_mut());
        if super::super::split::dismiss_for_shells(s, restore, tx) { return true; }
        if restore && was_valid && let Some(c) = ctx && c.restore_composer && s.has_composer() && !crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none() { s.composer.focused = true; }
        true
    }

    fn finish_list_probe(app: &mut App, key: &ServerKey, scope: &str, dir: &str, origin: &ServerOrigin, epoch: u64, res: Option<Value>) {
        IN_FLIGHT_PROBES.with(|c| c.borrow_mut().retain(|p| !(same_peer_key(&p.key, key) && p.dir == dir && p.epoch == epoch)));
        if CLOSED.get() || split_bridge::is_ready() || !origin.token_alive() || split_bridge::list_epoch(scope) != epoch { return; }
        let Some(val) = res else { return };
        let _applied = with_server(app, key, |app| {
            if origin.matches_checkout(app) && split_bridge::list_epoch(scope) == epoch && app.kernel.slots.try_untracked(&SHELLS).is_some() {
                split_bridge::apply_listed_probe(app.kernel.slots.get_mut(&SHELLS), scope, dir, &val, same_scope);
            }
        });
    }

    pub(in super::super) fn drain_list_probes(s: &mut App) {
        if CLOSED.get() || split_bridge::is_ready() { return; }
        for (scope, dir) in split_bridge::take_pending_list_probes() {
            let Some(key) = server_key_for_scope(s, &scope).filter(|_| !dir.is_empty()) else { continue };
            if IN_FLIGHT_PROBES.with(|c| c.borrow().iter().any(|p| same_peer_key(&p.key, &key) && p.dir == dir)) { continue; }
            let epoch = split_bridge::list_epoch(&scope);
            let _spawned = with_server(s, &key, |s| {
                if !s.live() { return; }
                let (origin, path) = (ServerOrigin::capture(s), format!("/api/shell?location%5Bdirectory%5D={}", percent_encode(&dir)));
                IN_FLIGHT_PROBES.with(|c| { let mut l = c.borrow_mut(); if l.len() >= MAX_PENDING_ACTIONS { l.remove(0); } l.push(InFlightProbe { key: key.clone(), scope: scope.clone(), dir: dir.clone(), origin: origin.clone(), epoch }); });
                let (rk, rs, rd, ro) = (key.clone(), scope.clone(), dir.clone(), origin);
                s.job_async(move |srv| async move { let res = srv.get(&path).await.ok(); Box::new(move |app: &mut App, _tx: &mut Tx| finish_list_probe(app, &rk, &rs, &rd, &ro, epoch, res)) as Apply });
            });
        }
    }

    fn spawn_request_impl(s: &App, request: SubagentRequest) {
        s.job_async(move |srv| async move { let reply = execute_shell_request(&srv, request).await; Box::new(move |app: &mut App, _tx: &mut Tx| split_bridge::apply_shell_reply_host(app, reply)) as Apply });
    }

    fn replay_pending_ui(s: &mut App, tx: &mut Tx, ui: PendingUi) -> (bool, bool) {
        let (scope, session) = ui.scope_and_session();
        if !same_scope(scope, server_scope_of(s)) || !matches!(Tracked::untracked(&s.route), Route::Session { id, .. } if id.as_str() == session) {
            crate::pill_menu::close(s, PillMenu::Activity); return (false, false);
        }
        let animate = matches!(ui, PendingUi::OpenList { .. });
        split_bridge::replay_ui_host(s, tx, ui);
        let opened = activity_open_untracked(s);
        if opened { crate::pill_menu::set(s, PillMenu::Activity, true); } else { crate::pill_menu::close(s, PillMenu::Activity); }
        (opened, animate)
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        EXEC_HOOK.set(Some(spawn_request_impl));
        split_bridge::install_for::<App>();
        if let Some(cell) = s.kernel.slots.try_untracked(&POLL_STAMP) { cell.0.set(None); }
        for probe in IN_FLIGHT_PROBES.with(|c| std::mem::take(&mut *c.borrow_mut())) {
            if probe.origin.token_alive() && split_bridge::list_epoch(&probe.scope) == probe.epoch {
                let _listed = with_server(s, &probe.key, |s| if probe.origin.matches_checkout(s) { split_bridge::list_if_ready_host(s, &probe.dir); });
            }
        }
        for (scope, dir) in split_bridge::take_pending_list_probes() {
            if let Some(key) = server_key_for_scope(s, &scope) { let _listed = with_server(s, &key, |s| split_bridge::list_if_ready_host(s, &dir)); }
        }
        split_bridge::clear_list_epochs();
        let pending_ui = split_bridge::take_pending_ui();
        let valid = pending_ui.is_some() && pending_origin_valid(s, false);
        PENDING_ORIGIN.with(|c| *c.borrow_mut() = None);
        let (opened, animate) = match pending_ui {
            Some(ui) if valid => replay_pending_ui(s, tx, ui),
            Some(_) => { crate::pill_menu::close(s, PillMenu::Activity); (false, false) }
            None => (false, false),
        };
        touch_shells(s);
        if opened && animate { session_view::popover::motion::toggled(&s.diag.knobs, tx, true); } else { tx.instant(); }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;
        #[rune::split("subagent_shells")]
        pub(super) async fn load_subagent_shells_module() -> HookModule { HookModule(install_hooks) }
    }
    fn load_boxed() -> HookFuture { Box::pin(loader::load_subagent_shells_module()) }
    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool { if split_bridge::is_ready() || !split_bridge::is_core_installed() { return false; } drain_list_probes(s); sync_pending(s, tx) && SPEC.poll(s, tx) }

    fn sync_pending(s: &mut App, tx: &mut Tx) -> bool {
        SUBAGENTS_SEEN_READY.set(true); SUPPRESS_NEXT_CLOSE.set(false); cancel_reset(s, Some(tx));
        if split_bridge::has_pending_ui() && !pending_origin_valid(s, false) { let _d = dismiss_pending_inner(s, false, Some(tx)); }
        let active = match Tracked::untracked(&s.route) { Route::Session { id, server } if same_peer_key(server, s.checkout.active_untracked()) => Some(id.as_str()), _ => None };
        split_bridge::prune_follow_if_mismatch(server_scope_of(s), active, same_scope);
        let want = split_bridge::has_pending_load() || activity_open_untracked(s);
        if !want && split_bridge::load_state() == LoadState::Loading { split_bridge::cancel_all_pending(); }
        cancel_reset(s, Some(tx)); want
    }

    fn failed(p: &Pal, stale: bool) -> El {
        let (title, detail) = if stale { ("A new version is available", "Reload the page to open background activity with the latest build.") }
            else { ("Couldn't load background activity", "Check your connection and try again.") };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); } }).build(k).key("subagent-shells-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast).on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant(); if !pending_origin_valid(s, false) { let _d = dismiss_pending_inner(s, false, Some(tx)); return; }
                split_bridge::request_retry(); touch_shells(s); let _polled = drive_poll(s, tx);
            }).build(k).key("subagent-shells-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _d = dismiss_pending(s, true, tx); }).build(k).key("subagent-shells-split-close");
        col().key("subagent-shells-split-failed").w_full().padding(14.0).gap(10.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(2.0).child(primary).child(close))
    }

    pub(in super::super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let _tracked = s.kernel.slots.get(&SHELLS);
        let Route::Session { id, server } = &*s.route else { SPEC.wake(); return Vec::new() };
        if split_bridge::is_ready() || !split_bridge::has_pending_ui() || !pending_origin_valid(s, true) || !same_peer_key(server, crate::servers::runtime::active(s)) { SPEC.wake(); return Vec::new(); }
        let (p, title) = (&crate::palette::pal(s.dark(cx)), t!("session.activity.section.subagents"));
        let body = match split_bridge::load_state() {
            LoadState::Failed { stale } => failed(p, stale),
            _ => col().key("subagent-shells-split-skeleton").w_full().padding(14.0).gap(10.0)
                .child(skeleton_bar(p, 150.0, 12.0, 0.8)).child(skeleton_bar(p, 210.0, 10.0, 0.5)).child(skeleton_bar(p, 170.0, 10.0, 0.4)),
        };
        let surface = popover::surface::<App>(p, MENU, "subagent-shells-split-surface", title).w(280.0).child(body);
        let scrim = el().key("activity-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full().transition(Transition::none())
            .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _d = dismiss_pending(s, false, tx); });
        vec![scrim, popover::place(&s.diag.knobs, surface, &format!("activity-chip-{id}"), Side::Top, Align::Start, 8.0)]
    }

    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) { CLOSED.set(false); SPEC.setup_waker(s, waker); }
    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool { !split_bridge::is_ready() && split_bridge::is_core_installed() && { SUBAGENTS_SEEN_READY.set(true); SUPPRESS_NEXT_CLOSE.set(false); split_bridge::needs_poll() } && drive_poll(s, tx) }
    pub(in super::super) fn is_pending_open(s: &App) -> bool { !split_bridge::is_ready() && split_bridge::has_pending_ui() && pending_origin_valid(s, true) }
    pub(in super::super) fn dismiss_pending(s: &mut App, restore: bool, tx: &mut Tx) -> bool { !split_bridge::is_ready() && dismiss_pending_inner(s, restore, Some(tx)) }
    pub(in super::super) fn spawn_request(s: &App, request: SubagentRequest) { if let Some(exec) = EXEC_HOOK.get() { exec(s, request); } }
    pub(in super::super) fn forget_lists(s: &App) { if !split_bridge::is_ready() { let a = s.checkout.active_untracked(); IN_FLIGHT_PROBES.with(|c| c.borrow_mut().retain(|p| !same_peer_key(&p.key, a))); } }
    pub(in super::super) fn has_pending_for(s: &App, id: &str) -> bool { !split_bridge::is_ready() && split_bridge::has_pending_ui_for(id) && pending_origin_valid(s, false) }
    pub(in super::super) fn visual_tag(s: &App, id: &str) -> u8 {
        if !has_pending_for(s, id) { return 0; }
        let (f, st) = match split_bridge::load_state() { LoadState::Failed { stale } => (1u8, u8::from(stale)), _ => (0, 0) };
        32 | (f << 6) | (st << 7)
    }
    pub(in super::super) fn anchor_capsule(s: &App, p: &Pal, id: &str) -> Option<El> {
        if !has_pending_for(s, id) { return None; }
        let failed = matches!(split_bridge::load_state(), LoadState::Failed { .. });
        let glyph = if failed || session_view::TimelineHost::software_decorative_reduced(s) { activity_ring_static(p, 16.0) } else { activity_ring_sized(p, 16.0) };
        Some(super::super::chip(s, p, &format!("activity-chip-{id}"), "Background activity".to_owned(), true)
            .pl(8.0).gap(6.0).child(glyph).child(text("Background activity").font(UI).color(p.text))
            .on_press(|app: &mut App, tx: &mut Tx| { tx.instant(); let _d = dismiss_pending(app, true, tx); }))
    }
    pub(in super::super) fn on_activity_open_changed(s: &mut App, open: bool) {
        if split_bridge::is_ready() { return; }
        if !open { PENDING_ORIGIN.with(|c| *c.borrow_mut() = None); SUPPRESS_NEXT_CLOSE.set(false); touch_shells(s); cancel_reset(s, None); return; }
        if split_bridge::take_fresh_pending_ui() && pill_menu_untracked(s) == PillMenu::Activity && !SUBAGENTS_SEEN_READY.get() { SUPPRESS_NEXT_CLOSE.set(true); }
        let restore_composer = Tracked::untracked(&s.composer).focused;
        s.sync_history();
        let origin = { let _p = Paused::new(); ActionOrigin::capture(s) };
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        PENDING_ORIGIN.with(|c| *c.borrow_mut() = Some(PendingOrigin { origin, route, nav_index, settings_open, restore_composer }));
        touch_shells(s);
    }
    pub(in super::super) fn suppress_synthetic_close(s: &mut App) -> bool {
        if !SUPPRESS_NEXT_CLOSE.replace(false) { return false; }
        SUBAGENTS_SEEN_READY.set(true);
        if pill_menu_untracked(s) != PillMenu::Closed || split_bridge::is_ready() || !split_bridge::has_pending_ui() { return false; }
        crate::pill_menu::set(s, PillMenu::Activity, true); touch_shells(s); true
    }
    pub(in super::super) fn cancel_for_server(s: &mut App, key: &ServerKey) {
        if split_bridge::is_ready() { return; }
        IN_FLIGHT_PROBES.with(|c| c.borrow_mut().retain(|p| !same_peer_key(&p.key, key)));
        split_bridge::forget_server(key.as_str(), same_scope);
        if PENDING_ORIGIN.with(|c| c.borrow().as_ref().is_some_and(|o| o.origin.belongs_to_server(key))) { let _d = dismiss_pending_inner(s, false, None); }
        cancel_reset(s, None);
    }
    pub(in super::super) fn on_close(s: &mut App) {
        CLOSED.set(true); PENDING_ORIGIN.with(|c| *c.borrow_mut() = None); IN_FLIGHT_PROBES.with(|c| c.borrow_mut().clear());
        SPEC.on_close(s); if split_bridge::take_driver_reset() { reset_unsettled_driver(s); }
    }
}
