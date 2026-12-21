//! `Notifications` service: actionable deduplicated OS notifications that follow the user's
//! Agent / Errors notification and sound settings, with `onClick` callbacks cleaned up on
//! plugin reload or stop.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{
    RecordWithRaw, records::notification_spec as notif_keys, services::notifications as binding,
};
use opencode_plugin_spec as spec;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;
use rustc_hash::FxHashMap;

use super::{HostCtx, JsFn, JsResult, Val, spec_half};
use crate::App;
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::plugin;
use crate::plugin_host::vm::Vmx;

/// Maximum pending `onClick` callbacks kept per window (or app half) before oldest eviction.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CALLBACKS: usize = 64;

/// Process-wide monotonic callback ID so notifications posted from different windows never
/// share an ID even if one window closes before a click arrives.
#[cfg(not(target_arch = "wasm32"))]
static NEXT_CALLBACK_ID: AtomicU64 = AtomicU64::new(1);

/// Queued `Notifications.Notify` request from either a window or app plugin half.
pub struct NotifyRequest {
    pub id: Option<String>,
    pub title: String,
    pub body: String,
    pub session: Option<String>,
    pub server: Option<String>,
    pub variant: spec::NotificationVariant,
    pub sound: bool,
    pub on_click: Option<JsFn>,
    pub half_kind: plugin::Kind,
    pub vm_id: Option<u64>,
}

struct ClickCallback {
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    window_id: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    func: JsFn,
}

impl ClickCallback {
    fn matches_reap(&self, plugin_id: &str, keep_vm: Option<u64>) -> bool {
        &*self.plugin_id == plugin_id && (keep_vm.is_none() || self.vm_id != keep_vm)
    }
}

/// Per-window kernel slot holding window-half notification `onClick` callbacks.
#[derive(Default)]
pub struct PluginNotifications {
    callbacks: FxHashMap<u64, ClickCallback>,
    order: VecDeque<u64>,
}

impl PluginNotifications {
    #[cfg(not(target_arch = "wasm32"))]
    fn insert(&mut self, cb: ClickCallback) -> u64 {
        while self.callbacks.len() >= MAX_CALLBACKS
            && let Some(oldest) = self.order.pop_front()
        {
            self.callbacks.remove(&oldest);
        }
        let id = NEXT_CALLBACK_ID.fetch_add(1, Ordering::Relaxed);
        self.callbacks.insert(id, cb);
        self.order.push_back(id);
        id
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn contains(&self, id: u64) -> bool {
        self.callbacks.contains_key(&id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn remove(&mut self, id: u64) -> Option<ClickCallback> {
        self.order.retain(|&k| k != id);
        self.callbacks.remove(&id)
    }

    fn has_reapable(&self, plugin_id: &str, keep_vm: Option<u64>) -> bool {
        self.callbacks.values().any(|cb| cb.matches_reap(plugin_id, keep_vm))
    }

    fn reap(&mut self, plugin_id: &str, keep_vm: Option<u64>) {
        self.callbacks.retain(|_, cb| !cb.matches_reap(plugin_id, keep_vm));
        self.order.retain(|id| self.callbacks.contains_key(id));
    }
}

/// Per-window kernel state slot for plugin notification `onClick` callbacks.
pub static PLUGIN_NOTIFICATIONS: opencode_kernel::Slot<PluginNotifications> =
    opencode_kernel::Slot::new();

thread_local! {
    /// Process-wide app-half notification `onClick` callbacks (pruned on `app_half::stop`).
    static APP_CALLBACKS: RefCell<PluginNotifications> = RefCell::new(PluginNotifications::default());
    /// Fallback dedup ring on `wasm32` where `features/notifications` is omitted.
    #[cfg(target_arch = "wasm32")]
    static WASM_CLAIMED: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

struct NotificationsHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for NotificationsHost {
    fn notify(
        &self,
        ctx: &mut HostCtx<'_>,
        req: RecordWithRaw<spec::NotificationSpec>,
    ) -> JsResult<()> {
        let on_click = if ctx.is_object(req.raw) {
            match ctx.obj_get(req.raw, notif_keys::KEY_ON_CLICK) {
                Some(v) if !v.is_nullish() => JsFn::pin(ctx, v),
                _ => None,
            }
        } else {
            None
        };
        let s = req.data;
        let Some(scoped_srv) = super::session_peer::scoped_server_key(self.vmx.half.server.as_deref(), s.server.as_deref().filter(|sv| !sv.is_empty())) else {
            return Err(super::JsError::runtime("Remote plugin cannot target another server"));
        };
        let vm = self.vmx.vm.get();
        cx::ask(
            &self.vmx.half.id,
            Request::Notify(NotifyRequest {
                id: s.id.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()),
                title: s.title,
                body: s.body.unwrap_or_default(),
                session: s.session_id.filter(|id| !id.is_empty()),
                server: scoped_srv.map(|k| k.as_str().to_owned()),
                variant: s.variant.unwrap_or_default(),
                sound: s.sound == Some(true),
                on_click,
                half_kind: self.vmx.half.kind,
                vm_id: (vm != 0).then_some(vm),
            }),
        );
        Ok(())
    }
}

/// Builds the `Notifications` JS service object.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(NotificationsHost { vmx: vmx.clone() }))
}

fn resolve_server_key(app: &App, requested: Option<&str>) -> ServerKey {
    if let Some(raw) = requested {
        let candidate = ServerKey::new(raw);
        let known = candidate == ServerKey::sidecar()
            || crate::servers::runtime::listed().iter().any(|s| s.key == candidate);
        if known && !crate::servers::runtime::signed_out(&candidate) {
            return candidate;
        }
    }
    crate::servers::runtime::active(app).clone()
}

/// Carries out a queued `Notifications.Notify` request against `app`.
pub fn deliver(app: &mut App, plugin: &Rc<str>, req: NotifyRequest) {
    let server_key = resolve_server_key(app, req.server.as_deref());
    if let Some(sid) = req.session.as_deref()
        && crate::session_menu::preferences::silenced(app, &server_key, sid)
    {
        return;
    }
    // Check user notification preference BEFORE claiming dedup, playing sound, or posting.
    let is_error = matches!(req.variant, spec::NotificationVariant::Error);
    let allowed =
        if is_error { app.settings.notify.errors } else { app.settings.notify.agent };
    if !allowed {
        return;
    }
    if let Some(dedup_id) = req.id.as_deref()
        && !claim_dedup(plugin, dedup_id)
    {
        return;
    }
    if req.sound && app.persists() {
        let clip = if is_error {
            app.settings.sounds.errors.as_deref()
        } else {
            app.settings.sounds.agent.as_deref()
        };
        if let Some(clip) = clip {
            crate::sounds::play(clip);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let window_id = app.window.id.clone();
        let registered = req.on_click.map(|func| {
            let cb = ClickCallback {
                plugin_id: plugin.clone(),
                vm_id: req.vm_id,
                window_id: (req.half_kind == plugin::Kind::Window).then(|| window_id.clone()),
                func,
            };
            let id = match req.half_kind {
                plugin::Kind::Window => {
                    app.kernel.slots.get_mut(&PLUGIN_NOTIFICATIONS).insert(cb)
                }
                plugin::Kind::App => APP_CALLBACKS.with_borrow_mut(|s| s.insert(cb)),
            };
            let token = match req.half_kind {
                plugin::Kind::Window => format!("w:{window_id}:{id}"),
                plugin::Kind::App => format!("a:{id}"),
            };
            (req.half_kind, id, token)
        });
        let cb_ref = registered.as_ref().map(|(_, _, s)| s.as_str());
        let posted = crate::notifications::post_plugin_os(
            app,
            &crate::notifications::PluginNotice {
                plugin_id: plugin,
                dedup_id: req.id.as_deref(),
                title: &req.title,
                body: &req.body,
                session: req.session.as_deref(),
                server: server_key.as_str(),
                is_error,
                callback_id: cb_ref,
            },
        );
        if !posted {
            if let Some((kind, id, _)) = registered {
                match kind {
                    plugin::Kind::Window => {
                        if app
                            .kernel
                            .slots
                            .try_untracked(&PLUGIN_NOTIFICATIONS)
                            .is_some_and(|s| s.contains(id))
                        {
                            app.kernel.slots.get_mut(&PLUGIN_NOTIFICATIONS).remove(id);
                        }
                    }
                    plugin::Kind::App => {
                        APP_CALLBACKS.with_borrow_mut(|s| s.remove(id));
                    }
                }
            }
            // Fall back to an in-app toast when the window is focused or OS notifications are unavailable.
            crate::status_toast::say(app, req.title, req.body);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (req.half_kind, req.vm_id);
        if let Some(run) = req.on_click {
            let desc = (!req.body.trim().is_empty()).then_some(req.body);
            let mut entry = crate::status_toast::Entry::new(req.title, desc, true);
            entry.buttons = crate::status_toast::plugin_buttons(vec![crate::status_toast::PluginButton {
                label: opencode_i18n::t!("common.open").to_owned(),
                secondary: false,
                plugin: plugin.clone(),
                run: Some(run),
                url: None,
            }]);
            crate::status_toast::show(app, entry, Some(crate::status_toast::DURATION));
        } else {
            crate::status_toast::say(app, req.title, req.body);
        }
    }
}

fn claim_dedup(plugin: &str, dedup_id: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::notifications::claim_plugin_notice(plugin, dedup_id)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let key = format!("plugin:{plugin}\0{dedup_id}");
        WASM_CLAIMED.with_borrow_mut(|c| {
            if c.iter().any(|k| k == &key) {
                return false;
            }
            if c.len() >= 500 {
                c.pop_front();
            }
            c.push_back(key);
            true
        })
    }
}

/// Invokes a registered plugin `onClick` callback after the user clicked its OS notification.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_clicked(app: &mut App, plugin_id: &str, callback_id: &str, tx: &mut Tx) {
    if let Some(rest) = callback_id.strip_prefix("w:") {
        let Some((win_id, raw_id)) = rest.rsplit_once(':') else { return };
        if win_id != app.window.id {
            return;
        }
        let Ok(id) = raw_id.parse::<u64>() else { return };
        if !app
            .kernel
            .slots
            .try_untracked(&PLUGIN_NOTIFICATIONS)
            .is_some_and(|s| s.contains(id))
        {
            return;
        }
        let Some(cb) = app.kernel.slots.get_mut(&PLUGIN_NOTIFICATIONS).remove(id) else {
            return;
        };
        if &*cb.plugin_id != plugin_id || cb.window_id.as_deref() != Some(app.window.id.as_str()) {
            return;
        }
        let script_idx = app.plugins.list.iter().position(|pl| {
            pl.half.id == cb.plugin_id
                && pl.running()
                && pl.script().and_then(|sc| sc.vm_id()) == cb.vm_id
        });
        if let Some(i) = script_idx {
            crate::plugin_host::commands::spawn(app, i, &cb.func, &[], tx);
        }
    } else if let Some(raw_id) = callback_id.strip_prefix("a:") {
        let Ok(id) = raw_id.parse::<u64>() else { return };
        let Some(cb) = APP_CALLBACKS.with_borrow_mut(|s| s.remove(id)) else { return };
        if &*cb.plugin_id != plugin_id {
            return;
        }
        // Release the `HALVES` borrow BEFORE invoking JS so re-entrant calls cannot panic.
        if let Some(target) = crate::plugin_host::runtime::app_half::find(&cb.plugin_id)
            && target.script.vm_id() == cb.vm_id
        {
            if let Some(eng) = crate::plugin_host::runtime::engine::ready(app) {
                cx::enter(app, || (eng.spawn_fn)(&*target.script, &cb.func, &[], Some(&mut *tx)));
            }
            crate::plugin_host::bridge::requests::carry_out(app, tx);
        }
    }
}

/// Reaps window-half notification callbacks (and OS toasts on full stop) for `plugin_id`.
pub fn reap_window(app: &mut App, plugin_id: &str, keep_vm: Option<u64>) {
    if app
        .kernel
        .slots
        .try_untracked(&PLUGIN_NOTIFICATIONS)
        .is_some_and(|n| n.has_reapable(plugin_id, keep_vm))
    {
        app.kernel.slots.get_mut(&PLUGIN_NOTIFICATIONS).reap(plugin_id, keep_vm);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if keep_vm.is_none() {
        crate::notifications::clear_plugin_notifications(app, plugin_id);
    }
}

/// Reaps app-half notification callbacks when a plugin's app half stops.
pub fn reap_app(plugin_id: &str) {
    APP_CALLBACKS.with_borrow_mut(|s| s.reap(plugin_id, None));
}
