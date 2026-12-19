//! Plugin surface reaping, transient UI cleanup, card-reload adoption, and dynamic `Tier::Package`
//! plugin removal, operating exclusively through [`PluginLifecycleHost`] / [`PluginLifecycleVmHost`].

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::machines::LifeEvent;
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
use super::drive_host;
#[cfg(not(target_arch = "wasm32"))]
use super::host::{FindPlugin, PluginLifeKind, PluginLifecycleHost};
use super::host::{
    HostAction as A, PluginLifecycleVmHost, RoAction as R, VmAction as VA, VmOptU64, VmQuery as VQ,
    VmRoAction as VR,
};

pub(super) fn reap_plugin_surfaces(
    host: &mut dyn PluginLifecycleVmHost,
    index: usize,
    id: &str,
    keep_vm: Option<u64>,
) {
    host.vm_run(VA::ReapPluginSurfaces { index, id, keep_vm });
}

pub(super) fn clear_transient_ui(
    host: &mut dyn PluginLifecycleVmHost,
    index: usize,
    only_prompts: bool,
    tx: Option<&mut Tx>,
) {
    host.vm_run(VA::ClearTransientUi { index, only_prompts, tx });
}

pub(super) fn close_plugin_dialog_if(
    host: &mut dyn PluginLifecycleVmHost,
    pred: impl FnOnce(&dyn PluginLifecycleVmHost, &str, &str) -> bool,
) {
    let close = {
        let ro: &dyn PluginLifecycleVmHost = &*host;
        ro.open_dialog_key().is_some_and(|(plugin, dialog_id)| pred(ro, plugin, dialog_id))
    };
    if close {
        host.vm_run(VA::ClosePluginDialog);
    }
}

pub(super) fn reap_vm_resources(
    host: &mut dyn PluginLifecycleVmHost,
    index: usize,
    id: &str,
    vm: Option<u64>,
) {
    reap_plugin_surfaces(host, index, id, vm);
    host.vm_run_ro(VR::ReapMediaVm { id, keep_vm: vm });
    host.vm_run(VA::ReapShaders { id, keep_vm: vm });
    host.vm_run_ro(VR::WithdrawWindowStoreOwner { id, keep_vm: vm });
}

/// Completes host-side cleanup after `half.adopt(vm)` installed a new VM's contributions.
pub(super) fn finish_adopted(
    host: &mut dyn PluginLifecycleVmHost,
    i: usize,
    vm: Option<u64>,
    tx: Option<&mut Tx>,
) {
    let id = host.plugin_id(i).to_owned();
    reap_vm_resources(host, i, &id, vm);
    host.run(A::ClearModelBadges { id: &id, keep_vm: vm });
    clear_transient_ui(host, i, true, tx);
    close_plugin_dialog_if(host, |ro, plugin, dialog_id| {
        plugin == id && !ro.vm_query(VQ::HalfHasDialog(i, dialog_id))
    });
    let drop_pill_menu = {
        let ro: &dyn PluginLifecycleVmHost = &*host;
        ro.open_pill_menu_key_untracked().is_some_and(|(plugin, pill_id)| {
            plugin == id && !ro.vm_query(VQ::HalfHasComposerPill(i, pill_id))
        })
    };
    if drop_pill_menu {
        host.vm_run(VA::CloseOverlay);
    }
}

/// Adopts a VM swapped in by `rune-psychoscript`'s error-card Reload button (`reload_from_card`),
/// which runs inside `ScriptOptions::around` instead of `lifecycle::reload`. Without this
/// adoption, `half.contribs` keeps the previous VM's `JsFn` handles instead of the new VM's.
pub(super) fn adopt_card_reload_at(
    host: &mut dyn PluginLifecycleVmHost,
    i: usize,
    mut tx: Option<&mut Tx>,
) {
    let vm = host.vm_opt_u64(VmOptU64::ScriptVmId(i));
    let made_vm = host.vm_opt_u64(VmOptU64::PeekMadeVm(i));
    if !host.adopt_half(i, vm) {
        let half_id = host.half_id(i).to_owned();
        if made_vm.is_some_and(|v| Some(v) != vm) {
            host.vm_run(VA::ReapShadersAndSessionOwners { id: &half_id, keep_vm: vm });
        }
        host.vm_run_ro(VR::WithdrawWindowStoreOwner { id: &half_id, keep_vm: vm });
        host.run(A::RefreshComposerTextObservers);
        return;
    }
    finish_adopted(host, i, vm, tx.as_deref_mut());
    host.run_ro(R::BumpEpoch);
    host.run_ro(R::TouchPlugins);
    host.run(A::SyncContrib);
    host.run(A::RefreshComposerTextObservers);
    if let Some(tx) = tx {
        tx.instant();
    }
}

/// Cleanly stops and removes a `Tier::Package` plugin from this window's plugin list (without
/// touching any higher-priority `Dev`, `Override`, `Bundled`, or `User` plugin).
///
/// Cross-window `app_half::stop` and `server_sources::forget` are coordinated separately through
/// `sync::broadcast_package_teardown`.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) fn remove_package_plugin(
    host: &mut dyn PluginLifecycleHost,
    id: &str,
) -> bool {
    let Some(i) = host.find_plugin_by(FindPlugin::Package(id)) else {
        return false;
    };
    host.run(A::DormantForget(id));
    match host.plugin_summary(i).map(|s| s.life) {
        Some(
            PluginLifeKind::Running
            | PluginLifeKind::Reloading
            | PluginLifeKind::Errored { .. }
            | PluginLifeKind::Dormant,
        ) => drive_host(host, i, LifeEvent::Disable),
        Some(PluginLifeKind::Loading) => host.run(A::SetLifeDisabled(i)),
        _ => {}
    }
    host.run(A::CancelRestart(id));
    host.run(A::ClearModelBadges { id, keep_vm: None });
    host.run_ro(R::ClearPrecompile(id));
    host.run(A::RemovePlugin(i));
    host.run(A::MarkLifecycleDirty);
    host.run(A::RefreshComposerTextObservers);
    host.run_ro(R::TouchPlugins);
    true
}
