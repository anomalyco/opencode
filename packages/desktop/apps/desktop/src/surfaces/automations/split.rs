//! Lazy WebAssembly code-splitting boundary (`#[rune::split("automations")]`) for
//! `opencode-feature-automations`.
//!
//! Lightweight constants (`CLOCK`, `DELETE_OVERLAY_ID`, `edit::OVERLAY_ID`) remain eager. On split
//! `wasm32` builds, `init_state_impl` registers the `Cron` formatter for [`super::format`] so
//! `describe_cron` stays out of `shared.wasm`, and `AUTOMATIONS`
//! is inserted into `StateSlots` only once this chunk loads so `State`, `State::default`, and its
//! drop glue stay out of `app_bg.wasm`. On native desktop and unsplit `-Dev` web builds,
//! [`ready_module`] returns the eagerly built `Copy` vtable synchronously in zero frames.

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_automations::source::ServerState;
use opencode_feature_automations::{State, cancel_delete, delete_dialog, edit, source, view};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::LazyView;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Tx, Waker};
use session_view::palette::Pal;

#[cfg(target_arch = "wasm32")]
#[path = "edit_split.rs"]
mod edit_split;
#[cfg(target_arch = "wasm32")]
#[path = "inspector_split.rs"]
mod inspector_split;
#[cfg(target_arch = "wasm32")]
#[path = "once_split.rs"]
mod once_split;

use super::adapter::AUTOMATIONS;
use crate::App;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::Route;
use crate::surfaces::split::LoadPhase;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{
    ActionOrigin, failed_pane, loading_pane, slot_failed_stale, toast_load_failure, wake_app,
};

/// Per-window split slot and load state for the `automations` Wasm chunk (`0` new `App` fields).
pub(crate) static AUTOMATIONS_SPLIT: Slot<AutomationsSplit> = Slot::new_untracked_mut();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingSelect {
    origin: ActionOrigin,
    id: String,
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("automations")]`.
#[derive(Clone, Copy)]
pub(crate) struct AutomationsModule {
    init_state: fn(&mut App),
    poll_source: fn(&mut App, f64, &mut Tx) -> bool,
    render_page: fn(&App, &Pal, [f32; 2]) -> El,
    render_delete_dialog: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    render_edit_dialog: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    cancel_delete: fn(&mut App, &mut Tx),
    close_edit: fn(&mut App, &mut Tx),
    delete_modal_open: fn(&App) -> bool,
    edit_modal_open: fn(&App) -> bool,
    toggle: fn(&mut App, &mut Tx),
    open: fn(&mut App, &mut Tx),
    open_by_id: fn(&mut App, &str, &mut Tx),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    select_by_id: fn(&mut App, &str),
    forget_server: fn(&mut App, &ServerKey, bool),
    invalidate_commands: fn(&mut App, &ServerKey, Option<&str>, bool),
    #[cfg(target_arch = "wasm32")]
    blur_query: fn(&mut App) -> bool,
}

/// Per-window loader slot and pending selection stored in [`AUTOMATIONS_SPLIT`].
pub(crate) struct AutomationsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<AutomationsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pending_select: Option<PendingSelect>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    explicit_request: bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    failure_toast_shown: bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    waker: Option<Waker>,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for AutomationsSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_automations_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            pending_select: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            explicit_request: false,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            failure_toast_shown: false,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            waker: None,
            phase: LoadPhase::Idle,
        }
    }
}

impl AutomationsSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            self.waker = Some(waker.clone());
        }
        self.slot.set_waker(waker);
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.phase.is_requested()
    }
}

#[rune::split("automations")]
pub(crate) async fn load_automations_module() -> AutomationsModule {
    build_module()
}

fn build_module() -> AutomationsModule {
    AutomationsModule {
        init_state: init_state_impl,
        poll_source: |s, now, tx| source::poll(s, now, tx),
        render_page: view::page::<App>,
        render_delete_dialog: delete_dialog::view::<App>,
        render_edit_dialog: edit::view::<App>,
        cancel_delete: |s, tx| {
            cancel_delete(s, tx);
        },
        close_edit: |s, tx| {
            edit::close(s, tx);
        },
        delete_modal_open: |s| opencode_feature_automations::delete_modal_open(s),
        edit_modal_open: |s| opencode_feature_automations::edit_modal_open(s),
        toggle: |s, tx| opencode_feature_automations::toggle(s, tx),
        open: |s, tx| opencode_feature_automations::open(s, tx),
        open_by_id: |s, id, tx| opencode_feature_automations::open_by_id(s, id, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        select_by_id: select_by_id_impl,
        forget_server: |s, server, permanent| source::forget_server(s, server, permanent),
        invalidate_commands: |s, server, dir, refresh| {
            source::invalidate_commands(s, server, dir, refresh);
        },
        #[cfg(target_arch = "wasm32")]
        blur_query: blur_query_impl,
    }
}

fn init_state_impl(s: &mut App) {
    #[cfg(target_arch = "wasm32")]
    edit::split_bridge::install_core_for::<App>();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::format::install_cron_label(opencode_feature_automations::format::pending_trigger_label);
    if s.kernel.slots.try_untracked(&AUTOMATIONS).is_none() {
        s.kernel.slots.insert(&AUTOMATIONS, State::default());
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn select_by_id_impl(s: &mut App, id: &str) {
    if id.is_empty() {
        return;
    }
    let active = crate::servers::runtime::active(s).clone();
    let server = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let has = |srv: &ServerState| srv.rows.iter().any(|r| r.id == id);
        if st.servers.get(&active).is_some_and(has) {
            active
        } else {
            st.servers
                .iter()
                .find(|(_, srv)| has(srv))
                .map_or(active, |(k, _)| k.clone())
        }
    };
    s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(source::entry_key(&server, id));
}

#[cfg(target_arch = "wasm32")]
fn blur_query_impl(s: &mut App) -> bool {
    let has = s
        .kernel
        .slots
        .try_untracked(&AUTOMATIONS)
        .is_some_and(|a| a.query.focused);
    if !has {
        return false;
    }
    if let Some(a) = s.kernel.slots.try_get_mut(&AUTOMATIONS) {
        a.query.focused = false;
        return true;
    }
    false
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> AutomationsModule {
    static MOD: OnceLock<AutomationsModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

/// Synchronously initializes `AUTOMATIONS` state on native desktop and unsplit `-Dev` builds.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn init_eager(s: &mut App) {
    (eager_module().init_state)(s);
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    {
        edit_split::install_eager();
        once_split::install_eager();
        inspector_split::install_eager();
    }
    s.kernel
        .slots
        .get_or_default_mut_untracked(&AUTOMATIONS_SPLIT)
        .phase = LoadPhase::Initialized;
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<AutomationsModule> {
    let st = s.kernel.slots.try_untracked(&AUTOMATIONS_SPLIT)?;
    (st.phase == LoadPhase::Initialized)
        .then(|| st.slot.value().copied())
        .flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<AutomationsModule> {
    Some(eager_module())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn request_load_inner(
    s: &mut App,
    select: Option<PendingSelect>,
    allow_retry: bool,
    explicit: bool,
    tx: &mut Tx,
) {
    let keep_existing = select.is_none()
        && *rune::Tracked::untracked(&s.route) == Route::Automations
        && s.kernel
            .slots
            .try_untracked(&AUTOMATIONS_SPLIT)
            .and_then(|st| st.pending_select.as_ref())
            .is_some_and(|sel| sel.origin.matches_server(s));
    let changed = {
        let st = s
            .kernel
            .slots
            .get_or_default_mut_untracked(&AUTOMATIONS_SPLIT);
        if let Some(sel) = select {
            st.pending_select = Some(sel);
        } else if !keep_existing {
            st.pending_select = None;
        }
        st.explicit_request |= explicit;
        let mut changed = false;
        match st.phase {
            LoadPhase::Idle => {
                st.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { .. } if allow_retry => {
                st.failure_toast_shown = false;
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        if let LoadPhase::Requested { retry } = st.phase {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        changed
    };
    if changed {
        s.kernel.slots.touch(&AUTOMATIONS_SPLIT);
    }
    let settled = s
        .kernel
        .slots
        .try_untracked(&AUTOMATIONS_SPLIT)
        .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
    if settled {
        poll(s, tx);
    } else if changed {
        wake_app(s);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_none() {
        request_load_inner(s, None, false, false, tx);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn request_load_from_render(s: &App) {
    if ready_module(s).is_some() {
        return;
    }
    let should = s
        .kernel
        .slots
        .try_untracked(&AUTOMATIONS_SPLIT)
        .is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle());
    if should {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| ensure_loaded(app, tx)));
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    // Pass `None` so `request_load_inner` preserves a still-valid `pending_select` across retry.
    request_load_inner(s, None, true, true, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn enter_route(s: &mut App, tx: &mut Tx) {
    if *rune::Tracked::untracked(&s.route) != Route::Automations
        && let Some(st) = s.kernel.slots.try_get_mut_untracked(&AUTOMATIONS_SPLIT)
    {
        st.pending_select = None;
    }
    if let Some(cur) = s.current_tab() {
        *s.gestures.home_return_tab = Some(cur);
    }
    crate::start_location::cancel_pending_new_session(s);
    *s.route = Route::Automations;
    tx.instant();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn cancel_pending(s: &mut App) {
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&AUTOMATIONS_SPLIT) else {
            return;
        };
        let had_select = st.pending_select.take().is_some();
        let reset_phase = st.phase.is_requested() && !st.slot.is_loading();
        if reset_phase {
            st.phase = LoadPhase::Idle;
        }
        had_select || reset_phase
    };
    if changed {
        s.kernel.slots.touch(&AUTOMATIONS_SPLIT);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn leave_route(s: &mut App, tx: &mut Tx) {
    cancel_pending(s);
    if let Some(uid) = s.gestures.home_return_tab.take()
        && s.tabs
            .iter()
            .any(|tab| tab.uid() == uid && s.tab_visible(tab))
    {
        s.select_tab(&uid, tx);
        return;
    }
    s.go_home(tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let on_route = *rune::Tracked::untracked(&s.route) == Route::Automations;
    let (needs_step, drop_pending) = match s.kernel.slots.try_untracked(&AUTOMATIONS_SPLIT) {
        Some(st) => {
            let drop_pending = st
                .pending_select
                .as_ref()
                .is_some_and(|sel| !on_route || !sel.origin.matches_server(s));
            let needs_step = st.needs_poll() || (on_route && st.phase == LoadPhase::Idle);
            (needs_step, drop_pending)
        }
        None => (false, false),
    };
    if !needs_step {
        if drop_pending
            && let Some(st) = s.kernel.slots.try_get_mut_untracked(&AUTOMATIONS_SPLIT)
        {
            st.pending_select = None;
        }
        return false;
    }
    enum Outcome {
        Pending,
        Failed {
            stale: bool,
            show_toast: bool,
        },
        Ready {
            became_ready: bool,
            module: AutomationsModule,
            pending_select: Option<PendingSelect>,
        },
    }
    let (changed, outcome) = {
        let st = s
            .kernel
            .slots
            .get_or_default_mut_untracked(&AUTOMATIONS_SPLIT);
        let mut changed = false;
        if on_route && st.phase == LoadPhase::Idle && st.slot.is_idle() {
            st.phase = LoadPhase::Requested { retry: false };
            changed = true;
        }
        if let LoadPhase::Requested { retry } = st.phase {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.explicit_request = false;
                st.failure_toast_shown = false;
            }
            let pending_select = st.pending_select.take();
            (
                changed || became_ready,
                Outcome::Ready {
                    became_ready,
                    module,
                    pending_select,
                },
            )
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            // Preserve `pending_select` across retryable failures while the user stays on the
            // Automations route and originating server so clicking Retry still selects it.
            if drop_pending || stale {
                st.pending_select = None;
            }
            let same_failure = st.phase == LoadPhase::Failed { stale };
            if same_failure {
                (changed, Outcome::Pending)
            } else {
                st.phase = LoadPhase::Failed { stale };
                let show_toast = on_route && st.explicit_request && !st.failure_toast_shown;
                if show_toast {
                    st.failure_toast_shown = true;
                }
                st.explicit_request = false;
                (true, Outcome::Failed { stale, show_toast })
            }
        } else {
            if drop_pending {
                st.pending_select = None;
            }
            (changed, Outcome::Pending)
        }
    };
    if changed {
        s.kernel.slots.touch(&AUTOMATIONS_SPLIT);
    }
    match outcome {
        Outcome::Pending => changed,
        Outcome::Failed { stale, show_toast } => {
            if show_toast {
                toast_load_failure(s, "Automations", stale);
            }
            true
        }
        Outcome::Ready {
            became_ready,
            module,
            pending_select,
        } => {
            if became_ready {
                (module.init_state)(s);
                if let Some(waker) = s
                    .kernel
                    .slots
                    .try_get_mut_untracked(&AUTOMATIONS_SPLIT)
                    .and_then(|st| st.waker.take())
                    .or_else(|| rune::Tracked::untracked(&s.waker).clone())
                {
                    edit_split::setup_waker(s, waker.clone());
                    once_split::setup_waker(s, waker.clone());
                    inspector_split::setup_waker(s, waker);
                }
            }
            let selected = if let Some(sel) = pending_select
                && on_route
                && sel.origin.matches_server(s)
            {
                (module.select_by_id)(s, &sel.id);
                true
            } else {
                false
            };
            changed || became_ready || selected
        }
    }
}

/// Combined tick handler for `"automations.poll"`.
pub(crate) fn poll_system(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().poll_source)(s, now, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = poll(s, tx);
        if let Some(m) = ready_module(s) {
            changed |= edit_split::poll_if_requested(s, tx);
            changed |= (m.poll_source)(s, now, tx);
            changed |= inspector_split::poll_if_requested(s, tx);
            if edit::split_bridge::picker_needs_poll() {
                let edit_open = (m.edit_modal_open)(s);
                changed |= once_split::poll_if_requested(s, tx, edit_open);
            }
        }
        changed
    }
}

/// Renders the Automations screen directly on native/`-Dev`, or through [`LazyView`] on split web.
pub(crate) fn render_page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().render_page)(s, p, panel_sz)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        request_load_from_render(s);
        let split = s.kernel.slots.get(&AUTOMATIONS_SPLIT);
        let initialized = split.phase == LoadPhase::Initialized;
        let mut lazy = LazyView::new(&split.slot)
            .placeholder(|| loading_pane(p, "automations-split-loading", false))
            .failed(|err| failed_pane(p, "automations-split", "Automations", err, retry_load))
            .ready(|m| {
                if initialized {
                    (m.render_page)(s, p, panel_sz)
                } else {
                    loading_pane(p, "automations-split-loading", false)
                }
            });
        if !initialized {
            lazy = lazy
                .region("automations-split-region", t!("automations.title"))
                .region_role("group");
        }
        let out = lazy.finish();
        if initialized {
            out
        } else {
            out.w_full().h_full().grow(1.0).shrink().min_h(0.0)
        }
    }
}

pub(crate) fn render_delete_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    ready_module(s).map_or_else(Vec::new, |m| {
        (m.render_delete_dialog)(s, &crate::palette::pal(s.dark(cx)), cx)
    })
}

pub(crate) fn render_edit_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    ready_module(s).map_or_else(Vec::new, |m| {
        (m.render_edit_dialog)(s, &crate::palette::pal(s.dark(cx)), cx)
    })
}

pub(crate) fn dismiss_delete_overlay(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.cancel_delete)(s, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    inspector_split::reset_if_needed(s, Some(tx));
}

pub(crate) fn dismiss_edit_overlay(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        edit_split::on_close(s, Some(tx));
        once_split::on_close(s, Some(tx));
    }
    if let Some(m) = ready_module(s) {
        (m.close_edit)(s, tx);
    }
}

pub(crate) fn delete_modal_open(s: &App) -> bool {
    ready_module(s).is_some_and(|m| (m.delete_modal_open)(s))
}

pub(crate) fn edit_modal_open(s: &App) -> bool {
    ready_module(s).is_some_and(|m| (m.edit_modal_open)(s))
}

pub(crate) fn toggle(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().toggle)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.toggle)(s, tx);
        if *rune::Tracked::untracked(&s.route) != Route::Automations {
            edit_split::on_close(s, Some(tx));
            once_split::on_close(s, Some(tx));
            inspector_split::on_close(s, Some(tx));
        }
    } else {
        s.close_settings();
        if *rune::Tracked::untracked(&s.route) == Route::Automations {
            leave_route(s, tx);
            return;
        }
        enter_route(s, tx);
        request_load_inner(s, None, true, true, tx);
    }
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.open)(s, tx);
    } else {
        s.close_settings();
        enter_route(s, tx);
        request_load_inner(s, None, true, true, tx);
    }
}

pub(crate) fn open_by_id(s: &mut App, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_by_id)(s, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.open_by_id)(s, id, tx);
    } else {
        s.close_settings();
        enter_route(s, tx);
        let pending = (!id.is_empty()).then(|| PendingSelect {
            origin: ActionOrigin::capture(s),
            id: id.to_owned(),
        });
        request_load_inner(s, pending, true, true, tx);
    }
}

pub(crate) fn forget_server(s: &mut App, server: &ServerKey, permanent: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().forget_server)(s, server, permanent);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        edit_split::cancel_for_server(s, server);
        (m.forget_server)(s, server, permanent);
        inspector_split::reset_if_needed(s, None);
        if !(m.edit_modal_open)(s) {
            once_split::on_close(s, None);
        }
    } else if let Some(st) = s.kernel.slots.try_get_mut_untracked(&AUTOMATIONS_SPLIT)
        && st
            .pending_select
            .as_ref()
            .is_some_and(|sel| sel.origin.belongs_to_server(server))
    {
        st.pending_select = None;
    }
}

pub(crate) fn invalidate_commands(
    s: &mut App,
    server: &ServerKey,
    directory: Option<&str>,
    refresh_list: bool,
) {
    if let Some(m) = ready_module(s) {
        (m.invalidate_commands)(s, server, directory, refresh_list);
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn blur_query(s: &mut App) -> bool {
    ready_module(s).is_some_and(|m| (m.blur_query)(s))
}
