//! The one-time prompt before a plugin from outside the app first runs (one from
//! `plugins-override/` or `<data>/plugins/`). Its OK is for the plugin's files as they are: their
//! SHA-256 is remembered, and a changed plugin asks again. Built-ins and `--plugin-dir` don't ask.
//! What the user chose is the plugin's record in the app's database (`super::boot::save_record`).

use rune::{El, Tx, row, spacer, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Life, Trust, TrustEvent, step_trust};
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
