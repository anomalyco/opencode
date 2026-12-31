//! Lazy `#[rune::split("connect_servers")]` coordination for server management modals (`dialog`, `remove`)
//! and the full-window `connect_screen`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds invoke the `*_impl` entrypoints directly with zero deferral.

use std::sync::Weak;

use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Tracked, Tx};

use super::{CONNECT_SPLIT, ConnectSplit, servers_loader};
use crate::palette::Pal;
use crate::servers::runtime::{same_peer_key, signed_out, with_server_no_snap};
use crate::servers::{connect_screen, dialog, remove};
use crate::{App, Route, Source};

/// `Copy` vtable slice for server dialogs and `connect_screen`, populated inside
/// `servers_loader` (`#[rune::split("connect_servers")]`).
#[derive(Clone, Copy)]
pub(crate) struct ServerSplitVtable {
    pub(crate) dialog_open: fn(&mut App, Option<&str>, &mut Tx),
    pub(crate) dialog_open_page_server: fn(&mut App, &mut Tx),
    pub(crate) dialog_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) dialog_sync: fn(&mut App, &mut Tx),
    pub(crate) dialog_close: fn(&mut App, &mut Tx),
    pub(crate) dialog_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(crate) remove_dispatch: fn(&mut App, remove::Event, &mut Tx),
    pub(crate) remove_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(crate) connect_screen_open: fn(&mut App, Option<String>, &mut Tx),
    pub(crate) connect_screen_view: fn(&App, &Pal, &Cx<App>) -> El,
    pub(crate) stop_camera_scanner: fn(),
    pub(super) on_qr_decoder_failed: fn(&mut App, u64, bool, &mut Tx),
}

pub(super) fn build_vtable() -> ServerSplitVtable {
    ServerSplitVtable {
        dialog_open: dialog::open_impl,
        dialog_open_page_server: dialog::open_page_server_impl,
        dialog_poll: dialog::poll_impl,
        dialog_sync: dialog::sync_impl,
        dialog_close: dialog::close_impl,
        dialog_view: dialog::view_impl,
        remove_dispatch: remove::dispatch_impl,
        remove_view: remove::view_impl,
        connect_screen_open: connect_screen::open_impl,
        connect_screen_view: connect_screen::view_impl,
        stop_camera_scanner: connect_screen::stop_camera_scanner_impl,
        on_qr_decoder_failed: connect_screen::on_qr_decoder_failed,
    }
}

/// Originating window/route/checkout snapshot for deferred server modal replay.
/// Uses exact `ServerKey` equality (never rewriting aliases) and includes the active `Route::Draft`
/// directory after calling [`App::sync_history`].
#[derive(Clone)]
struct UiOrigin {
    live: bool,
    active_server: ServerKey,
    active_base: Option<String>,
    active_token: Weak<()>,
    route: Route,
    draft_dir: Option<String>,
    settings_open: bool,
    window_is_settings: bool,
    nav_index: usize,
}

impl UiOrigin {
    fn capture(s: &mut App) -> Self {
        s.sync_history();
        let (live, active_base) = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => (true, Some(server.base.clone())),
            Source::Fixture => (false, None),
        };
        let active_server = s.checkout.active_untracked().clone();
        let active_token = s.server_jobs_token();
        let route = Tracked::untracked(&s.route).clone();
        let draft_dir = {
            let _paused = rune::tracked::Paused::new();
            matches!(&route, Route::Draft(_)).then(|| s.draft_dir().to_owned())
        };
        let settings_open = settings_open_untracked(s);
        let window_is_settings = Tracked::untracked(&s.window).is_settings();
        let nav_index = s.nav.index();
        Self {
            live,
            active_server,
            active_base,
            active_token,
            route,
            draft_dir,
            settings_open,
            window_is_settings,
            nav_index,
        }
    }

    fn token_alive(&self) -> bool {
        self.active_token.strong_count() > 0
    }

    fn matches(&self, s: &App) -> bool {
        if !self.token_alive()
            || settings_open_untracked(s) != self.settings_open
            || Tracked::untracked(&s.window).is_settings() != self.window_is_settings
            || s.nav.index() != self.nav_index
            || *Tracked::untracked(&s.route) != self.route
        {
            return false;
        }
        let (cur_live, cur_base) = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => (true, Some(server.base.as_str())),
            Source::Fixture => (false, None),
        };
        if cur_live != self.live || cur_base != self.active_base.as_deref() {
            return false;
        }
        if *s.checkout.active_untracked() != self.active_server {
            return false;
        }
        let _paused = rune::tracked::Paused::new();
        matches!(&self.route, Route::Draft(_)).then(|| s.draft_dir()) == self.draft_dir.as_deref()
    }
}

/// Route-independent target server identity and checkout generation snapshot for destructive
/// Remove Server confirmation replay (mirroring `session/menu/split/pending.rs`). Preserves both
/// the original requested key and resolved checkout key without rewriting aliases, and rejects
/// signed-out servers, missing checkouts, or expired/replaced checkout tokens.
#[derive(Clone)]
struct ServerOrigin {
    url: String,
    label: String,
    requested: ServerKey,
    resolved: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    fn capture_checked_out(
        s: &App,
        url: String,
        label: String,
        requested: ServerKey,
        resolved: ServerKey,
    ) -> Self {
        let base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        Self { url, label, requested, resolved, base, token: s.server_jobs_token() }
    }

    fn capture(s: &mut App, url: String, label: String, server: &ServerKey) -> Option<Self> {
        // Check sign-out on the original requested key before resolving aliases.
        if signed_out(server) {
            return None;
        }
        let resolved = s.checkout.resolve_server(server)?;
        if signed_out(&resolved) || !same_peer_key(server, &resolved) || *server != resolved {
            return None;
        }
        let requested = server.clone();
        if *s.checkout.active_untracked() == resolved {
            return Some(Self::capture_checked_out(s, url, label, requested, resolved));
        }
        let resolved_copy = resolved.clone();
        with_server_no_snap(s, &resolved, move |app| {
            Self::capture_checked_out(app, url, label, requested, resolved_copy)
        })
    }

    fn token_alive(&self) -> bool {
        self.token.upgrade().is_some()
    }

    fn is_live_and_signed_in(&self) -> bool {
        self.token_alive()
            && !signed_out(&self.requested)
            && !signed_out(&self.resolved)
            && self.requested == self.resolved
            && same_peer_key(&self.requested, &self.resolved)
    }

    fn matches_checked_out(&self, s: &App) -> bool {
        let active = s.checkout.active_untracked();
        if !self.is_live_and_signed_in() || signed_out(active) {
            return false;
        }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *active == self.requested
            && *active == self.resolved
            && same_peer_key(&self.resolved, active)
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }

    fn matches(&self, s: &mut App) -> bool {
        if !self.is_live_and_signed_in()
            || !remove::saved_server_matches(&self.url, &self.requested, &self.label)
        {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else {
            return false;
        };
        if signed_out(&current)
            || current != self.requested
            || current != self.resolved
            || !same_peer_key(&self.requested, &current)
        {
            return false;
        }
        if *s.checkout.active_untracked() == current {
            self.matches_checked_out(s)
        } else {
            with_server_no_snap(s, &current, |app| self.matches_checked_out(app)) == Some(true)
        }
    }
}

enum ServerDialogKind {
    Open { edit: Option<String>, edit_key: Option<ServerKey> },
    PageServer,
}

struct PendingDialog {
    kind: ServerDialogKind,
    ui: UiOrigin,
}

impl PendingDialog {
    fn is_valid(&self, s: &App) -> bool {
        if !self.ui.matches(s) {
            return false;
        }
        match &self.kind {
            ServerDialogKind::Open { edit: Some(url), edit_key: Some(key) } => {
                dialog::saved_server_matches(url, key)
            }
            ServerDialogKind::Open { .. } | ServerDialogKind::PageServer => true,
        }
    }

    fn targets_server(&self, server: &ServerKey) -> bool {
        if !self.ui.token_alive() {
            return true;
        }
        match &self.kind {
            ServerDialogKind::Open { edit_key: Some(key), .. } => key == server,
            ServerDialogKind::Open { .. } => false,
            ServerDialogKind::PageServer => server.is_sidecar() || self.ui.active_server == *server,
        }
    }
}

struct PendingRemove {
    origin: ServerOrigin,
    ui: UiOrigin,
}

impl PendingRemove {
    fn targets_server(&self, server: &ServerKey) -> bool {
        !self.ui.token_alive()
            || !self.origin.is_live_and_signed_in()
            || self.origin.requested == *server
            || self.origin.resolved == *server
            || self.ui.active_server == *server
    }
}

/// Independent pending slots for server surfaces awaiting the `connect_servers` Wasm chunk.
/// Each slot is popped individually on replay so higher-priority items never drop lower ones.
#[derive(Default)]
pub(super) struct PendingServers {
    connect_screen: bool,
    dialog: Option<PendingDialog>,
    remove: Option<PendingRemove>,
}

impl PendingServers {
    pub(super) fn needs_poll(&self) -> bool {
        self.connect_screen || self.dialog.is_some() || self.remove.is_some()
    }

    pub(super) fn has_pending_modal(&self) -> bool {
        self.dialog.is_some() || self.remove.is_some()
    }

    pub(super) fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn has_remove(&self) -> bool {
        self.remove.is_some()
    }

    pub(super) fn has_connect_screen(&self) -> bool {
        self.connect_screen
    }
}

struct Invalidated {
    dialog: bool,
    remove: bool,
}

fn settings_open_untracked(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&crate::settings::SETTINGS_SCREEN)
        .is_some_and(|st| st.is_open())
}

pub(super) fn has_pending_work(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .is_some_and(|st| st.servers.needs_poll())
}

fn has_pending_remove(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .is_some_and(|st| st.servers.remove.is_some())
}

fn has_pending_dialog(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .is_some_and(|st| st.servers.dialog.is_some())
}

/// Temporary popup/overlay eligibility gate (never permanently invalidates queued items).
fn surface_is_clear_for(s: &App, overlay_id: &'static str) -> bool {
    !Tracked::untracked(&s.popup).is_open()
        && (s.kernel.overlays.is_empty()
            || s.kernel.overlays.top().is_some_and(|entry| entry.id == overlay_id))
}

/// Keeps `remove::OVERLAY_ID` directly above `dialog::OVERLAY_ID` in `OverlayStack` (matching
/// `kernel.rs`'s `.above(dialog::OVERLAY_ID)` visual stacking) while preserving `return_focus`.
fn keep_remove_above_dialog(s: &mut App) {
    if s.kernel.overlays.contains(remove::OVERLAY_ID)
        && s.kernel.overlays.top().is_some_and(|entry| entry.id == dialog::OVERLAY_ID)
    {
        AppOverlays::on_overlay_opened(s, remove::OVERLAY_ID, None);
    }
}

fn take_if<T>(s: &mut App, pick: impl FnOnce(&mut PendingServers) -> Option<T>) -> Option<T> {
    let item = {
        let st = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT)?;
        pick(&mut st.servers)
    };
    if item.is_some() {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    item
}

fn schedule_more_if_pending(s: &App, tx: &mut Tx) {
    if has_pending_work(s) {
        tx.instant();
        super::wake_app(s);
    }
}

fn reset_after_cancel(st: &mut ConnectSplit, direct_open: bool) -> bool {
    let has_pending = st.servers.needs_poll();
    let _reset = st.servers_split.maybe_reset_requested(has_pending, direct_open);
    !has_pending && !direct_open && st.servers_split.is_active()
}

fn finish_cancelled(s: &mut App, closed_dialog: bool, closed_remove: bool) -> bool {
    if !closed_dialog && !closed_remove {
        return false;
    }
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if closed_remove {
        remove::clear_loading(s);
        AppOverlays::on_overlay_closed(s, remove::OVERLAY_ID);
    }
    if closed_dialog {
        AppOverlays::on_overlay_closed(s, dialog::OVERLAY_ID);
    }
    true
}

fn check_invalidations(s: &mut App) -> Invalidated {
    let (dialog, remove_origin, remove_ui_invalid) = match s.kernel.slots.try_untracked(&CONNECT_SPLIT) {
        Some(st) => {
            let dialog = st.servers.dialog.as_ref().is_some_and(|p| !p.is_valid(s));
            let (remove_origin, remove_ui_invalid) = match st.servers.remove.as_ref() {
                Some(p) if !p.ui.matches(s) => (None, true),
                Some(p) => (Some(p.origin.clone()), false),
                None => (None, false),
            };
            (dialog, remove_origin, remove_ui_invalid)
        }
        None => return Invalidated { dialog: false, remove: false },
    };
    let remove = remove_ui_invalid || remove_origin.is_some_and(|origin| !origin.matches(s));
    Invalidated { dialog, remove }
}

pub(super) fn any_direct_open_untracked(s: &App) -> bool {
    dialog::is_open_direct_untracked(s)
        || remove::is_confirming_untracked(s)
        || connect_screen::is_open_direct_untracked(s)
}

pub(super) fn prune_invalid(s: &mut App, direct_open: bool) -> bool {
    let inv = check_invalidations(s);
    if !inv.dialog && !inv.remove {
        return false;
    }
    let (closed_dialog, closed_remove) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return false;
        };
        let closed_dialog = inv.dialog && st.servers.dialog.take().is_some();
        let closed_remove = inv.remove && st.servers.remove.take().is_some();
        if closed_dialog || closed_remove {
            let _reset = st.servers_split.maybe_reset_requested(st.servers.needs_poll(), direct_open);
        }
        (closed_dialog, closed_remove)
    };
    finish_cancelled(s, closed_dialog, closed_remove)
}

pub(super) fn cancel_for_server(s: &mut App, server: &ServerKey) {
    let direct_open = any_direct_open_untracked(s);
    let (closed_dialog, closed_remove, wake_reset) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return;
        };
        let drop_dialog = st.servers.dialog.as_ref().is_some_and(|p| p.targets_server(server));
        let drop_remove = st.servers.remove.as_ref().is_some_and(|p| p.targets_server(server));
        let closed_dialog = drop_dialog && st.servers.dialog.take().is_some();
        let closed_remove = drop_remove && st.servers.remove.take().is_some();
        let wake_reset = (closed_dialog || closed_remove) && reset_after_cancel(st, direct_open);
        (closed_dialog, closed_remove, wake_reset)
    };
    let _cancelled = finish_cancelled(s, closed_dialog, closed_remove);
    if wake_reset {
        servers_loader::schedule_poll(s);
    }
}

/// Replays the highest-priority eligible pending server surface without discarding lower-priority
/// entries or entries temporarily gated by an open popup/overlay.
pub(super) fn drain_ready(s: &mut App, m: ServerSplitVtable, tx: &mut Tx) -> bool {
    let pruned = prune_invalid(s, any_direct_open_untracked(s));
    if take_if(s, |srv| std::mem::take(&mut srv.connect_screen).then_some(())).is_some() {
        if !connect_screen::is_open_direct_untracked(s)
            && let Some(url) = connect_screen::needs_screen_now(s)
        {
            (m.connect_screen_open)(s, url, tx);
        }
        schedule_more_if_pending(s, tx);
        return true;
    }
    keep_remove_above_dialog(s);
    if has_pending_remove(s)
        && surface_is_clear_for(s, remove::OVERLAY_ID)
        && let Some(pending) = take_if(s, |srv| srv.remove.take())
    {
        tx.instant();
        (m.remove_dispatch)(
            s,
            remove::Event::Asked { url: pending.origin.url, label: pending.origin.label },
            tx,
        );
        schedule_more_if_pending(s, tx);
        return true;
    }
    if has_pending_dialog(s)
        && surface_is_clear_for(s, dialog::OVERLAY_ID)
        && let Some(pending) = take_if(s, |srv| srv.dialog.take())
    {
        match pending.kind {
            ServerDialogKind::Open { edit, .. } => (m.dialog_open)(s, edit.as_deref(), tx),
            ServerDialogKind::PageServer => (m.dialog_open_page_server)(s, tx),
        }
        keep_remove_above_dialog(s);
        schedule_more_if_pending(s, tx);
        return true;
    }
    pruned
}

pub(crate) fn ready_or_loaded(s: &App) -> Option<ServerSplitVtable> {
    servers_loader::ready_or_loaded(s)
}

pub(crate) fn stop_camera_scanner_if_loaded() {
    if let Some(m) = servers_loader::loaded_module() {
        (m.stop_camera_scanner)();
    }
}

pub(crate) fn is_dialog_pending(s: &App) -> bool {
    s.kernel.slots.get(&CONNECT_SPLIT).servers.dialog.is_some()
}

fn enqueue_dialog(s: &mut App, kind: ServerDialogKind, tx: &mut Tx) {
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    let ui = UiOrigin::capture(s);
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        st.servers.dialog = Some(PendingDialog { kind, ui });
    }
    s.kernel.slots.touch(&CONNECT_SPLIT);
    AppOverlays::on_overlay_opened(s, dialog::OVERLAY_ID, return_focus);
    keep_remove_above_dialog(s);
    servers_loader::request_load(s, tx);
}

pub(crate) fn open_dialog(s: &mut App, edit: Option<&str>, edit_key: Option<ServerKey>, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_module(s)
        && !has_pending_work(s)
    {
        (m.dialog_open)(s, edit, tx);
        keep_remove_above_dialog(s);
        return;
    }
    enqueue_dialog(s, ServerDialogKind::Open { edit: edit.map(str::to_owned), edit_key }, tx);
}

pub(crate) fn open_page_server(s: &mut App, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_module(s)
        && !has_pending_work(s)
    {
        (m.dialog_open_page_server)(s, tx);
        keep_remove_above_dialog(s);
        return;
    }
    enqueue_dialog(s, ServerDialogKind::PageServer, tx);
}

pub(crate) fn cancel_dialog(s: &mut App) -> bool {
    let direct_open = any_direct_open_untracked(s);
    let (cleared, wake_reset) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return false;
        };
        let removed = st.servers.dialog.take().is_some();
        let wake_reset = removed && reset_after_cancel(st, direct_open);
        (removed, wake_reset)
    };
    if cleared {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    if wake_reset {
        servers_loader::schedule_poll(s);
    }
    cleared
}

pub(crate) fn poll_dialog(s: &mut App, tx: &mut Tx) -> bool {
    servers_loader::ready_or_loaded(s).is_some_and(|m| (m.dialog_poll)(s, tx))
}

pub(crate) fn sync_dialog(s: &mut App, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_or_loaded(s) {
        (m.dialog_sync)(s, tx);
    }
}

pub(crate) fn ask_remove(s: &mut App, url: String, label: String, key: ServerKey, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_module(s)
        && !has_pending_work(s)
    {
        (m.remove_dispatch)(s, remove::Event::Asked { url, label }, tx);
        return;
    }
    let Some(origin) = ServerOrigin::capture(s, url, label, &key)
        .filter(ServerOrigin::is_live_and_signed_in)
    else {
        return;
    };
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    let ui = UiOrigin::capture(s);
    remove::set_loading(s);
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        st.servers.remove = Some(PendingRemove { origin, ui });
    }
    s.kernel.slots.touch(&CONNECT_SPLIT);
    AppOverlays::on_overlay_opened(s, remove::OVERLAY_ID, return_focus);
    servers_loader::request_load(s, tx);
}

pub(crate) fn cancel_remove(s: &mut App) -> bool {
    let direct_open = any_direct_open_untracked(s);
    let (cleared, wake_reset) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return false;
        };
        let removed = st.servers.remove.take().is_some();
        let wake_reset = removed && reset_after_cancel(st, direct_open);
        (removed, wake_reset)
    };
    if cleared {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    if wake_reset {
        servers_loader::schedule_poll(s);
    }
    cleared
}

pub(crate) fn confirm_remove(s: &mut App, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_or_loaded(s) {
        (m.remove_dispatch)(s, remove::Event::Confirmed, tx);
    }
}

pub(crate) fn is_connect_screen_pending(s: &App) -> bool {
    s.kernel.slots.get(&CONNECT_SPLIT).servers.connect_screen
}

pub(crate) fn is_connect_screen_pending_untracked(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .is_some_and(|st| st.servers.connect_screen)
}

pub(crate) fn request_connect_screen(s: &mut App, url: Option<String>, tx: &mut Tx) {
    if let Some(m) = servers_loader::ready_module(s)
        && !has_pending_work(s)
    {
        (m.connect_screen_open)(s, url, tx);
        return;
    }
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let was = st.servers.connect_screen;
        st.servers.connect_screen = true;
        !was
    };
    if changed {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    tx.instant();
    servers_loader::request_load(s, tx);
}

pub(crate) fn cancel_connect_screen(s: &mut App) {
    let direct_open = any_direct_open_untracked(s);
    let wake_reset = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return;
        };
        if !st.servers.connect_screen {
            return;
        }
        st.servers.connect_screen = false;
        reset_after_cancel(st, direct_open)
    };
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if wake_reset {
        servers_loader::schedule_poll(s);
    }
}

pub(crate) use super::views::{render_connect_screen_view, render_dialog_view, render_remove_view};
