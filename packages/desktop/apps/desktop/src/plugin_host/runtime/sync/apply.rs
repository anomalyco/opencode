//! Per-window application of settled and stop-barrier cross-window plugin sync states.

use std::sync::Arc;

use super::super::super::drive;
use super::super::super::super::trust::step_trust_local;
use super::super::super::super::{boot, dormant, poll_state, precompile, sources};
use super::{DirFiles, PluginAuth, TrustSync};
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Origin, Trust, TrustEvent, bump};

fn transition_stopped(app: &mut App, idx: usize, awaiting_trust: bool) -> bool {
    let already = if awaiting_trust {
        matches!(app.plugins.list[idx].life, Life::AwaitingTrust | Life::Refused(_))
    } else {
        matches!(app.plugins.list[idx].life, Life::Disabled | Life::Refused(_))
    };
    if already {
        return false;
    }
    if matches!(app.plugins.list[idx].life, Life::Loading) {
        #[cfg(target_arch = "wasm32")]
        {
            let id = app.plugins.list[idx].manifest.id.clone();
            let reason = if awaiting_trust { "plugin requires trust" } else { "plugin disabled" };
            crate::plugin_host::runtime::psbc_web::cancel_loading(app, &id, reason);
        }
        app.plugins.list[idx].life =
            if awaiting_trust { Life::AwaitingTrust } else { Life::Disabled };
        crate::plugin_host::contrib::bump();
        bump();
        poll_state::mark_dirty(app);
    } else {
        drive(app, idx, if awaiting_trust { LifeEvent::NeedTrust } else { LifeEvent::Disable });
    }
    true
}

fn sync_dir_origin(app: &mut App, idx: usize, files: Option<&DirFiles>) -> bool {
    let Some(new_files) = files else {
        return false;
    };
    let differs = match &app.plugins.list[idx].origin {
        Origin::Dir { files: cur, .. } => !Arc::ptr_eq(cur, new_files),
        Origin::Embedded { .. } => false,
    };
    if differs {
        let id = app.plugins.list[idx].manifest.id.clone();
        if let Err(e) = app.plugins.list[idx].adopt_dir_snapshot(Arc::clone(new_files), None) {
            crate::plugin_host::console::push(&id, rune_psychoscript::LogLevel::Error, &e);
            return false;
        }
        app.plugins.list[idx].precompiled = None;
        precompile::clear(app, &id);
    }
    differs
}

pub(super) fn stop_plugin_in_window(app: &mut App, id: &str, auth: &PluginAuth) -> bool {
    let mut changed = false;
    let invalidated = matches!(auth.trust, TrustSync::Invalidated { .. });
    let rec_key = opencode_plugin_runtime::sources::record_key(id, auth.server.as_deref()).into_owned();
    if auth.disabled {
        changed |= app.plugins.disabled.insert(rec_key.clone());
    }
    if matches!(auth.trust, TrustSync::Revoked | TrustSync::Invalidated { .. }) {
        changed |= app.plugins.trusted.remove(&rec_key).is_some();
    }
    if let Some(idx) = app.plugins.find(id).filter(|&i| app.plugins.list[i].half.server.as_deref() == auth.server.as_deref()) {
        if let TrustSync::Invalidated { hash, files } = &auth.trust {
            changed |= sync_dir_origin(app, idx, files.as_ref());
            if app.plugins.list[idx].tier.needs_trust() {
                step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
            }
        }
        dormant::forget(app, id);
        changed |= transition_stopped(app, idx, invalidated && !auth.disabled);
        if matches!(auth.trust, TrustSync::Revoked) {
            step_trust_local(app, idx, TrustEvent::Revoke);
        }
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
    match &auth.trust {
        TrustSync::Granted { hash, durable, files } => {
            if app.plugins.trusted.get(&rec_key).map(String::as_str) != Some(hash.as_str()) {
                app.plugins.trusted.insert(rec_key.clone(), hash.clone());
                changed = true;
            }
            if auth.server.is_none() && app.plugins.find(id).is_none() {
                changed |= boot::adopt_later_id(app, id);
            }
            if let Some(idx) = app.plugins.find(id).filter(|&i| matches_server(app, i)) {
                if sync_dir_origin(app, idx, files.as_ref()) {
                    step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
                    changed = true;
                }
                if trust_hash(&app.plugins.list[idx].trust) == Some(hash.as_str()) {
                    let next_trust = if *durable {
                        Trust::Granted { hash: hash.clone() }
                    } else {
                        Trust::GrantedThisRun { hash: hash.clone() }
                    };
                    if app.plugins.list[idx].trust != next_trust {
                        app.plugins.list[idx].trust = next_trust;
                        changed = true;
                    }
                    if matches!(
                        app.plugins.list[idx].life,
                        Life::AwaitingTrust | Life::Disabled | Life::Discovered
                    ) {
                        start_or_doze_enabled(app, idx);
                        changed = true;
                    }
                }
            }
        }
        TrustSync::Deferred { hash, owner } => {
            if let Some(idx) = app.plugins.find(id) {
                let p = &app.plugins.list[idx];
                let owner_matches = p.tier == owner.tier && p.origin.dir() == owner.dir.as_deref();
                if owner_matches
                    && matches!(&p.trust, Trust::Unknown { hash: cur } if hash.as_deref().is_none_or(|h| h == cur.as_str()))
                {
                    step_trust_local(app, idx, TrustEvent::Later);
                    changed = true;
                }
            }
        }
        TrustSync::Invalidated { hash, files } => {
            changed |= app.plugins.trusted.remove(&rec_key).is_some();
            if let Some(idx) = app.plugins.find(id).filter(|&i| matches_server(app, i))
                && app.plugins.list[idx].tier.needs_trust()
            {
                changed |= sync_dir_origin(app, idx, files.as_ref());
                step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
                if !app.plugins.list[idx].trust.allows() {
                    dormant::forget(app, id);
                    changed |= transition_stopped(app, idx, true);
                }
            }
        }
        TrustSync::Unchanged | TrustSync::Revoked => {
            if auth.server.is_none() && app.plugins.find(id).is_none() {
                changed |= boot::adopt_later_id(app, id);
            }
            if let Some(idx) = app.plugins.find(id).filter(|&i| matches_server(app, i))
                && app.plugins.list[idx].trust.allows()
                && matches!(
                    app.plugins.list[idx].life,
                    Life::Disabled | Life::AwaitingTrust | Life::Discovered
                )
            {
                start_or_doze_enabled(app, idx);
                changed = true;
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::surfaces::browser::PLUGIN {
        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
    }
    changed
}

fn trust_hash(trust: &Trust) -> Option<&str> {
    match trust {
        Trust::NotNeeded => None,
        Trust::Unknown { hash }
        | Trust::Deferred { hash }
        | Trust::Granting { hash }
        | Trust::Granted { hash }
        | Trust::GrantedThisRun { hash } => Some(hash.as_str()),
    }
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