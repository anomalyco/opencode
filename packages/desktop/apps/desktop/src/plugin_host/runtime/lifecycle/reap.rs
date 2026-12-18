//! Plugin surface reaping, transient UI cleanup, card-reload adoption, and dynamic `Tier::Package`
//! plugin removal.

use opencode_plugin_runtime::machines::LiveVm;
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
use super::super::{dormant, poll_state, precompile};
use super::super::plugin;
#[cfg(not(target_arch = "wasm32"))]
use super::drive;
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::{Life, LifeEvent, Tier};
use crate::plugin_host::{Overlay, bump, cx, services};

pub(super) fn reap_plugin_surfaces(
    app: &mut App,
    id: &str,
    half: &plugin::Half,
    keep_vm: Option<u64>,
) {
    services::reap(half, keep_vm);
    services::notifications::reap_window(app, id, keep_vm);
    services::browser_contract::revoke_half(&half.token, keep_vm);
    crate::plugin_host::native::embeds::reap_plugin(app, id, keep_vm);
    crate::plugin_host::aux_windows::reap_plugin(app, id, keep_vm);
    crate::plugin_host::services::composer_state::reap_plugin(app, id, keep_vm);
    crate::plugin_host::native::custom_diff::reap_plugin(app, id, keep_vm);
    services::session::owners::reap_plugin(app, id, keep_vm);
    services::mentions::clear_plugin(app, id);
    crate::plugin_host::native::tree::reap_plugin(app, id, keep_vm);
    if keep_vm.is_none() {
        crate::plugin_host::native::sidebar::reap_plugin(app, id);
    }
}

pub(super) fn clear_transient_ui(
    app: &mut App,
    id: &std::rc::Rc<str>,
    only_prompts: bool,
    tx: Option<&mut Tx>,
) {
    crate::plugin_host::ui::tooltip::clear_plugin(app, id);
    crate::plugin_host::ui::dnd::clear_plugin(app, id);
    crate::plugin_host::ui::split_pane::clear_plugin(app, id);
    cx::cancel_plugin_requests(app, id, only_prompts);
    crate::plugin_host::ui::prompt_dialog::cancel_plugin(app, id, tx);
}

pub(super) fn close_plugin_dialog_if(app: &mut App, pred: impl FnOnce(&str, &str) -> bool) {
    if app.plugins.dialog.as_ref().is_some_and(|d| pred(&d.plugin, &d.id)) {
        app.plugins.dialog = None;
        opencode_kernel::AppOverlays::on_overlay_closed(app, "plugin.dialog");
    }
}

pub(super) fn reap_vm_resources(
    app: &mut App,
    id: &str,
    half: &plugin::Half,
    vm: Option<u64>,
) {
    reap_plugin_surfaces(app, id, half, vm);
    app.plugins.shared.images.borrow_mut().reap_vm(id, vm);
    app.plugins.shared.videos.borrow_mut().reap_vm(id, vm);
    app.plugins.shared.audio.borrow_mut().reap_vm(id, vm);
    services::shaders::reap_plugin(app, id, vm);
    let scope = services::store::window_scope(app);
    services::store::withdraw_owner(id, plugin::Kind::Window, scope, vm);
}

/// Completes host-side cleanup after `half.adopt(vm)` installed a new VM's contributions.
pub(super) fn finish_adopted(app: &mut App, i: usize, vm: Option<u64>, tx: Option<&mut Tx>) {
    let id = app.plugins.list[i].manifest.id.clone();
    let half = app.plugins.list[i].half.clone();
    reap_vm_resources(app, &id, &half, vm);
    app.plugins.clear_model_badges(&id, vm);
    clear_transient_ui(app, &half.id, true, tx);
    close_plugin_dialog_if(app, |plugin, dialog_id| {
        plugin == id && !half.contribs.borrow().dialogs.iter().any(|c| c.spec.id == dialog_id)
    });
    let drop_pill_menu = match &rune::Tracked::untracked(&app.plugins).overlay {
        Overlay::PillMenu { plugin, id: pill_id, .. } => {
            &**plugin == id && !half.contribs.borrow().composer_pills.iter().any(|c| c.spec.id == *pill_id)
        }
        _ => false,
    };
    if drop_pill_menu {
        app.plugins.overlay = Overlay::Closed;
    }
}

/// Adopts a VM swapped in by `rune-psychoscript`'s error-card Reload button (`reload_from_card`),
/// which runs inside `ScriptOptions::around` instead of `lifecycle::reload`. Without this
/// adoption, `half.contribs` keeps the previous VM's `JsFn` handles instead of the new VM's.
pub(in crate::plugin_host::runtime) fn adopt_card_reload(
    app: &mut App,
    half: &std::rc::Rc<plugin::Half>,
    mut tx: Option<&mut Tx>,
) {
    let Some(i) = app.plugins.list.iter().position(|p| std::rc::Rc::ptr_eq(&p.half, half)) else {
        if let Some((failed_vm, _)) = half.made.borrow_mut().take() {
            services::store::withdraw_vm(&half.id, plugin::Kind::Window, failed_vm);
        }
        return;
    };
    let vm = app.plugins.list[i].script().and_then(LiveVm::vm_id);
    let made_vm = half.made.borrow().as_ref().map(|(v, _)| *v);
    if !half.adopt(vm) {
        if made_vm.is_some_and(|v| Some(v) != vm) {
            services::shaders::reap_plugin(app, &half.id, vm);
            services::session::owners::reap_plugin(app, &half.id, vm);
        }
        let scope = services::store::window_scope(app);
        services::store::withdraw_owner(&half.id, plugin::Kind::Window, scope, vm);
        services::composer_state::refresh_composer_text_observers(app);
        return;
    }
    finish_adopted(app, i, vm, tx.as_deref_mut());
    bump();
    rune::Tracked::touch(&app.plugins);
    crate::plugin_host::contrib::sync(app);
    services::composer_state::refresh_composer_text_observers(app);
    if let Some(tx) = tx {
        tx.instant();
    }
}

/// Cleanly stops and removes a `Tier::Package` plugin from this window's plugin list (without
/// touching any higher-priority `Dev`, `Override`, `Bundled`, or `User` plugin).
///
/// Cross-window `app_half::stop` and `server_sources::forget` are coordinated separately through
/// `sync::broadcast_package_removed`.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) fn remove_package_plugin(app: &mut App, id: &str) -> bool {
    let Some(i) = app
        .plugins
        .list
        .iter()
        .position(|p| p.manifest.id == id && p.tier == Tier::Package)
    else {
        return false;
    };
    dormant::forget(app, id);
    if matches!(
        app.plugins.list[i].life,
        Life::Running(_) | Life::Reloading(_) | Life::Errored { .. } | Life::Dormant
    ) {
        drive(app, i, LifeEvent::Disable);
    } else if matches!(app.plugins.list[i].life, Life::Loading) {
        app.plugins.list[i].life = Life::Disabled;
    }
    app.plugins.restarts.due.retain(|(k, _)| k != id);
    app.plugins.clear_model_badges(id, None);
    precompile::clear(app, id);
    app.plugins.list.remove(i);
    crate::plugin_host::contrib::bump();
    bump();
    poll_state::mark_dirty(app);
    services::composer_state::refresh_composer_text_observers(app);
    rune::Tracked::touch(&app.plugins);
    true
}