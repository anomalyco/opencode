//! Persistent SHA-256 trust grants for plugins from outside the app (`plugins-override/`,
//! `<data>/plugins/`, or a package). Built-ins and `--plugin-dir` run automatically; third-party
//! plugins stay off until the user enables them in Settings › Extensions › Plugins, which records
//! the SHA-256 of their current files (`super::boot::save_record`). If the files change later,
//! the plugin stops and returns to off until enabled again.

use rune_psychoscript::LogLevel;

use super::sources_host::{self, PluginSourcesHost};
use crate::App;
use crate::plugin_host::{Trust, TrustEffect, TrustEvent};

pub(super) fn step_trust_host(host: &mut dyn PluginSourcesHost, i: usize, event: TrustEvent) {
    step_trust_inner(host, i, event, true);
}

pub(super) fn step_trust_local_host(host: &mut dyn PluginSourcesHost, i: usize, event: TrustEvent) {
    step_trust_inner(host, i, event, false);
}

fn step_trust_inner(
    host: &mut dyn PluginSourcesHost,
    i: usize,
    event: TrustEvent,
    broadcast: bool,
) {
    let prev = host.take_trust(i);
    let was_unknown = matches!(prev, Trust::Unknown { .. });
    let (trust, effects) = prev.step(event);
    let deferred = match &trust {
        Trust::Deferred { hash } if was_unknown => Some(hash.clone()),
        _ => None,
    };
    host.set_trust(i, trust);
    let id = host.plugin_id(i).to_owned();
    if broadcast && let Some(hash) = deferred {
        host.broadcast_trust_deferred(i, &id, hash);
    }
    for effect in effects {
        match effect {
            TrustEffect::Save(hash) => {
                let who = id.clone();
                host.save_trust_grant(
                    &id,
                    hash,
                    Box::new(move |host, tx, result| {
                        if let Some(i) = host.find_plugin(&who) {
                            step_trust_host(host, i, TrustEvent::Saved(result));
                        }
                        tx.instant();
                    }),
                );
            }
            // The caller writes the record (with the switch it changed).
            TrustEffect::Forget => {
                host.forget_trust(&id);
            }
            TrustEffect::Load => {
                let start_now = if broadcast {
                    host.broadcast_trust_granted(i, &id)
                } else {
                    true
                };
                if start_now {
                    host.drive_load(i);
                }
            }
            TrustEffect::Report(e) => {
                (sources_host::env().console_push)(&id, LogLevel::Error, &e);
            }
        }
    }
}

// ── Desktop facade (preserves concrete `&App` / `&mut App` signatures) ──

/// Steps plugin `i`'s trust with `event` and carries out what the step asks for, broadcasting
/// trust acceptance or deferral to sibling live windows.
pub(super) fn step_trust(app: &mut App, i: usize, event: TrustEvent) {
    step_trust_host(app, i, event);
}

/// Steps plugin `i`'s trust locally without broadcasting back to sibling windows (used when
/// applying a cross-window sync event or when the caller broadcasts a combined transition).
pub(super) fn step_trust_local(app: &mut App, i: usize, event: TrustEvent) {
    step_trust_local_host(app, i, event);
}
