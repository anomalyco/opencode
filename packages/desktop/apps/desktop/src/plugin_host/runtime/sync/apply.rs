//! Per-window application of settled and stop-barrier cross-window plugin sync states.

use super::super::super::drive;
use super::super::super::super::{boot, dormant, poll_state, sources};
use super::PluginAuth;
use crate::App;
use crate::plugin_host::{Life, LifeEvent, bump};

fn transition_stopped(app: &mut App, idx: usize) -> bool {
    if matches!(app.plugins.list[idx].life, Life::Disabled | Life::Refused(_)) {
        return false;
    }
    if matches!(app.plugins.list[idx].life, Life::Loading) {
        #[cfg(target_arch = "wasm32")]
        {
            let id = app.plugins.list[idx].manifest.id.clone();
            crate::plugin_host::runtime::psbc_web::cancel_loading(app, &id, "plugin disabled");
        }
        app.plugins.list[idx].life = Life::Disabled;
        crate::plugin_host::contrib::bump();
        bump();
        poll_state::mark_dirty(app);
    } else {
        drive(app, idx, LifeEvent::Disable);
    }
    true
}

pub(super) fn stop_plugin_in_window(app: &mut App, id: &str, auth: &PluginAuth) -> bool {
    let mut changed = false;
    let rec_key = opencode_plugin_runtime::sources::record_key(id, auth.server.as_deref()).into_owned();
    if auth.disabled {
        changed |= app.plugins.disabled.insert(rec_key);
    }
    if let Some(idx) = app.plugins.find(id).filter(|&i| app.plugins.list[i].half.server.as_deref() == auth.server.as_deref()) {
        dormant::forget(app, id);
        changed |= transition_stopped(app, idx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::surfaces::browser::PLUGIN {
        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
    }
    changed
}

pub(super) fn apply_settled_state(app: &mut App, id: &str, auth: &PluginAuth) -> bool {
    if auth.disabled {
        return stop_plugin_in_window(app, id, auth);
    }
    let rec_key = opencode_plugin_runtime::sources::record_key(id, auth.server.as_deref()).into_owned();
    let mut changed = app.plugins.disabled.remove(&rec_key);
    let matches_server = |app: &App, i: usize| app.plugins.list[i].half.server.as_deref() == auth.server.as_deref();
    if auth.server.is_none() && app.plugins.find(id).is_none() {
        changed |= boot::adopt_later_id(app, id);
    }
    if let Some(idx) = app.plugins.find(id).filter(|&i| matches_server(app, i))
        && matches!(app.plugins.list[idx].life, Life::Disabled | Life::Discovered)
    {
        start_or_doze_enabled(app, idx);
        changed = true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::surfaces::browser::PLUGIN {
        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
    }
    changed
}

fn start_or_doze_enabled(other: &mut App, idx: usize) {
    if other.window.is_settings() {
        let (id, hash) = {
            let p = &other.plugins.list[idx];
            let hash = sources::files_hash(&p.manifest.id, &p.origin, p.tier);
            (p.manifest.id.clone(), hash)
        };
        if let Some(record) = hash.and_then(|h| other.plugins.dormant.record(&id, &h)) {
            other.plugins.list[idx].life = Life::Discovered;
            dormant::doze(other, idx, record, false);
            return;
        }
    }
    drive(other, idx, LifeEvent::Load);
}
