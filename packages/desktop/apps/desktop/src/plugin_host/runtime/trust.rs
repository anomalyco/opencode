//! The one-time prompt before a plugin from outside the app first runs (one from
//! `plugins-override/` or `<data>/plugins/`). Its OK is for the plugin's files as they are: their
//! SHA-256 is remembered, and a changed plugin asks again. Built-ins and `--plugin-dir` don't ask.
//! What the user chose is the plugin's record in the app's database (`super::boot::save_record`).

use rune::{El, Tx, row, spacer, text};
use rune_psychoscript::LogLevel;

use super::boot::save_record;
use super::lifecycle::{drive, sync};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Life, LifeEvent, Origin, Trust, TrustEffect, TrustEvent, console};
use crate::view::UI;
use opencode_ui::widgets::{self, DialogKind, DialogSize, Fit, button};
use rune_kit::ButtonVariant;
use opencode_ui::palette::kit;

/// The plugin whose prompt shows now: the first waiting one the user hasn't put off.
fn shown(app: &App) -> Option<usize> {
    app.plugins.list.iter().position(|p| matches!(p.life, Life::AwaitingTrust) && matches!(p.trust, Trust::Unknown { .. }))
}

pub fn dialog(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let Some(i) = shown(s) else { return Vec::new() };
    let plugin = &s.plugins.list[i];
    let (id, name) = (plugin.manifest.id.clone(), plugin.manifest.name.clone());
    let title = opencode_i18n::t!("rune.plugins.trust.title", name = &name);
    let description = opencode_i18n::t!("rune.plugins.trust.description", name = &name, version = &plugin.manifest.version);
    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key("plugin-trust-card")
        .padding(20.0)
        .gap(6.0)
        .child(text(title.clone()).font(opencode_ui::dialog::TITLE).color(p.text))
        .child(text(description).font(UI).color(p.muted).wrap());
    if let Some(d) = plugin.manifest.description.as_ref().filter(|d| !d.is_empty()) {
        card = card.child(text(d.clone()).font(UI).color(p.muted).wrap().mt(6.0));
    }
    card = card.child(text(plugin.origin.describe()).font(crate::view::UI_SMALL).color(p.faint).wrap().selectable(true).mt(6.0));
    let (later, ok, esc) = (id.clone(), id.clone(), id);
    card = card
        .role("dialog")
        .label(title)
        .modal_tx(false, move |s: &mut App, tx: &mut Tx| answer(s, &esc, TrustEvent::Later, tx))
        .child(
            row()
                .key("plugin-trust-footer")
                .gap(8.0)
                .mt(14.0)
                .child(spacer())
                .child(button(opencode_i18n::t!("rune.plugins.trust.later"), ButtonVariant::Ghost).on_press(move |s: &mut App, tx: &mut Tx| answer(s, &later, TrustEvent::Later, tx)).build(&kit(p)).key("plugin-trust-later").autofocus())
                .child(button(opencode_i18n::t!("rune.plugins.trust.enable"), ButtonVariant::Contrast).on_press(move |s: &mut App, tx: &mut Tx| answer(s, &ok, TrustEvent::Accept, tx)).build(&kit(p)).key("plugin-trust-enable")),
        );
    // No Desktop counterpart: a confirmation, so the normal size.
    widgets::sized_modal("plugin-trust", p, DialogSize::Normal, Fit::Content, widgets::dialog_window(cx, s.effective_zoom()), card)
}

fn answer(app: &mut App, id: &str, event: TrustEvent, tx: &mut Tx) {
    tx.animated();
    if let Some(i) = app.plugins.find(id) {
        step_trust(app, i, event);
    }
}

/// Steps plugin `i`'s trust with `event` and carries out what the step asks for, broadcasting
/// trust acceptance or deferral to sibling live windows.
pub(super) fn step_trust(app: &mut App, i: usize, event: TrustEvent) {
    step_trust_inner(app, i, event, true);
}

/// Steps plugin `i`'s trust locally without broadcasting back to sibling windows (used when
/// applying a cross-window sync event or when the caller broadcasts a combined transition).
pub(super) fn step_trust_local(app: &mut App, i: usize, event: TrustEvent) {
    step_trust_inner(app, i, event, false);
}

fn step_trust_inner(app: &mut App, i: usize, event: TrustEvent, broadcast: bool) {
    let was_unknown = matches!(app.plugins.list[i].trust, Trust::Unknown { .. });
    let trust = std::mem::replace(&mut app.plugins.list[i].trust, Trust::NotNeeded);
    let (trust, effects) = trust.step(event);
    let deferred_hash = match &trust {
        Trust::Deferred { hash } if was_unknown => Some(hash.clone()),
        _ => None,
    };
    app.plugins.list[i].trust = trust;
    let id = app.plugins.list[i].manifest.id.clone();
    if broadcast && deferred_hash.is_some() {
        sync::broadcast_trust_deferred(app, &id, deferred_hash);
    }
    for effect in effects {
        match effect {
            TrustEffect::Save(hash) => {
                app.plugins.disabled.remove(&id);
                app.plugins.trusted.insert(id.clone(), hash);
                let who = id.clone();
                save_record(
                    app,
                    &id,
                    Some(Box::new(move |app: &mut App, tx: &mut Tx, result| {
                        if let Some(i) = app.plugins.find(&who) {
                            step_trust(app, i, TrustEvent::Saved(result));
                        }
                        tx.instant();
                    })),
                );
            }
            // The caller writes the record (with the switch it changed).
            TrustEffect::Forget => {
                app.plugins.trusted.remove(&id);
            }
            TrustEffect::Load => {
                let start_now = if broadcast {
                    let files = match &app.plugins.list[i].origin {
                        Origin::Dir { files, .. } => Some(files.clone()),
                        Origin::Embedded { .. } => None,
                    };
                    match &app.plugins.list[i].trust {
                        Trust::Granted { hash } => {
                            let hash = hash.clone();
                            sync::broadcast_trust_granted(app, &id, hash, true, files)
                        }
                        Trust::GrantedThisRun { hash } => {
                            let hash = hash.clone();
                            sync::broadcast_trust_granted(app, &id, hash, false, files)
                        }
                        _ => true,
                    }
                } else {
                    true
                };
                if start_now {
                    drive(app, i, LifeEvent::Load);
                }
            }
            TrustEffect::Report(e) => console::push(&id, LogLevel::Error, &e),
        }
    }
}
