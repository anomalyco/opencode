//! The one-time prompt before a plugin from outside the app first runs (one from
//! `plugins-override/`, `<data>/plugins/`, or a local package). Its OK is for the plugin's files
//! as they are: their SHA-256 is remembered, and a changed plugin (including any added capability
//! in `plugin.toml`) asks again. Built-ins and `--plugin-dir` don't ask. What the user chose is
//! the plugin's record in the app's database (`super::boot::save_record`).

use opencode_plugin_runtime::capabilities::{self, CapabilitySet};
use opencode_plugin_spec::Capability;
use opencode_ui::palette::kit;
use opencode_ui::widgets::{self, DialogKind, DialogSize, Fit, button};
use rune::{El, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_psychoscript::LogLevel;

use super::boot::save_record;
use super::lifecycle::{drive, sync};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Life, LifeEvent, Origin, Tier, Trust, TrustEffect, TrustEvent, console};
use crate::view::{UI, UI_SMALL};

const BADGE_TEXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);
const SECTION_TITLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CAP_TOKEN: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).mono();
const PATH_STYLE: TextStyle = UI_SMALL.mono();

/// The plugin whose prompt shows now: the first waiting one the user hasn't put off.
fn shown(app: &App) -> Option<usize> {
    app.plugins
        .list
        .iter()
        .position(|p| matches!(p.life, Life::AwaitingTrust) && matches!(p.trust, Trust::Unknown { .. }))
}

fn capability_label(cap: Capability) -> &'static str {
    match cap {
        Capability::Process => opencode_i18n::t!("rune.plugins.trust.capabilities.process"),
        Capability::Network => opencode_i18n::t!("rune.plugins.trust.capabilities.network"),
        Capability::WorkspaceWrite => {
            opencode_i18n::t!("rune.plugins.trust.capabilities.workspaceWrite")
        }
        Capability::Terminal => opencode_i18n::t!("rune.plugins.trust.capabilities.terminal"),
        Capability::ServerWrite => opencode_i18n::t!("rune.plugins.trust.capabilities.serverWrite"),
        Capability::Servers => opencode_i18n::t!("rune.plugins.trust.capabilities.servers"),
        Capability::Secrets => opencode_i18n::t!("rune.plugins.trust.capabilities.secrets"),
        Capability::Embeds => opencode_i18n::t!("rune.plugins.trust.capabilities.embeds"),
        Capability::Windows => opencode_i18n::t!("rune.plugins.trust.capabilities.windows"),
        Capability::Microphone => opencode_i18n::t!("rune.plugins.trust.capabilities.microphone"),
        Capability::ClipboardRead => {
            opencode_i18n::t!("rune.plugins.trust.capabilities.clipboardRead")
        }
        Capability::Power => opencode_i18n::t!("rune.plugins.trust.capabilities.power"),
        Capability::ServerRpc => opencode_i18n::t!("rune.plugins.trust.capabilities.serverRpc"),
        Capability::Shaders => opencode_i18n::t!("rune.plugins.trust.capabilities.shaders"),
    }
}

pub fn dialog(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let Some(i) = shown(s) else { return Vec::new() };
    let plugin = &s.plugins.list[i];
    let (id, name) = (plugin.manifest.id.clone(), plugin.manifest.name.clone());
    let is_override = plugin.tier == Tier::Override;
    let declared = CapabilitySet::declared(&plugin.manifest);
    let provenance = plugin.half.provenance.borrow().clone();

    let title = opencode_i18n::t!("rune.plugins.trust.title", name = &name);
    let description = if is_override {
        opencode_i18n::t!(
            "rune.plugins.trust.description",
            name = &name,
            version = &plugin.manifest.version
        )
    } else if declared.is_empty() {
        opencode_i18n::t!(
            "rune.plugins.trust.descriptionReadOnly",
            name = &name,
            version = &plugin.manifest.version
        )
    } else {
        opencode_i18n::t!(
            "rune.plugins.trust.descriptionScoped",
            name = &name,
            version = &plugin.manifest.version
        )
    };

    let header = row()
        .key("plugin-trust-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(title.clone())
                .font(opencode_ui::dialog::TITLE)
                .color(p.text)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            row()
                .key("plugin-trust-tier-badge")
                .h(20.0)
                .px(7.0)
                .center()
                .radius(999.0)
                .fill(p.layer2)
                .border(0.5, if is_override { p.warning } else { p.border })
                .child(text(plugin.tier.label()).font(BADGE_TEXT).color(if is_override { p.warning } else { p.muted })),
        );

    let source_meta = match provenance {
        Some(ref prov) if !prov.is_empty() => format!("{} · {prov}", plugin.tier.label()),
        _ => format!("{} · v{}", plugin.tier.label(), plugin.manifest.version),
    };
    let source_box = col()
        .key("plugin-trust-source")
        .w_full()
        .mt(4.0)
        .px(12.0)
        .py(10.0)
        .gap(4.0)
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(opencode_i18n::t!("rune.plugins.trust.source"))
                        .font(SECTION_TITLE)
                        .color(p.text),
                )
                .child(spacer())
                .child(text(source_meta).font(UI_SMALL).color(p.muted)),
        )
        .child(
            text(plugin.origin.describe())
                .font(PATH_STYLE)
                .color(p.faint)
                .wrap()
                .selectable(true),
        );

    let mut caps_header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(opencode_i18n::t!("rune.plugins.trust.capabilities.title"))
                .font(SECTION_TITLE)
                .color(p.text),
        );
    if !is_override && !declared.is_empty() {
        caps_header = caps_header
            .child(spacer())
            .child(rune::el::text_fmt(format_args!("{}", declared.len())).font(CAP_TOKEN).color(p.faint));
    }

    let mut caps_box = col()
        .key("plugin-trust-capabilities")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border)
        .child(caps_header);

    if is_override {
        caps_box = caps_box.child(
            row()
                .key("plugin-trust-cap-override")
                .w_full()
                .gap(8.0)
                .child(el().size(6.0, 6.0).mt(5.0).radius(999.0).fill(p.warning))
                .child(
                    col()
                        .gap(4.0)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .child(
                            text(opencode_i18n::t!("rune.plugins.trust.overrideFullAccess"))
                                .font(UI_SMALL)
                                .color(p.text)
                                .wrap(),
                        )
                        .child(
                            text(opencode_i18n::t!("rune.plugins.trust.overrideNotice"))
                                .font(UI_SMALL)
                                .color(p.muted)
                                .wrap(),
                        ),
                ),
        );
    } else if declared.is_empty() {
        caps_box = caps_box.child(
            row()
                .key("plugin-trust-cap-readonly")
                .w_full()
                .gap(8.0)
                .child(el().size(6.0, 6.0).mt(5.0).radius(999.0).fill(p.success))
                .child(
                    text(opencode_i18n::t!("rune.plugins.trust.readOnly"))
                        .font(UI_SMALL)
                        .color(p.muted)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    } else {
        for cap in declared.iter() {
            let dot_color = if capabilities::is_high_impact(cap) { p.warning } else { p.accent };
            caps_box = caps_box.child(
                row()
                    .key(format!("plugin-trust-cap-{}", cap.as_str()))
                    .w_full()
                    .gap(8.0)
                    .child(el().size(6.0, 6.0).mt(5.0).radius(999.0).fill(dot_color))
                    .child(
                        text(capability_label(cap))
                            .font(UI_SMALL)
                            .color(p.text)
                            .wrap()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(
                        row()
                            .h(18.0)
                            .px(6.0)
                            .center()
                            .radius(4.0)
                            .fill(p.layer2)
                            .border(0.5, p.border)
                            .child(text(cap.as_str()).font(CAP_TOKEN).color(p.faint)),
                    ),
            );
        }
    }

    let mut body_content = col()
        .key("plugin-trust-body-content")
        .w_full()
        .gap(8.0)
        .child(text(description).font(UI).color(p.muted).wrap());
    if let Some(d) = plugin.manifest.description.as_ref().filter(|d| !d.is_empty()) {
        body_content = body_content.child(text(d.clone()).font(UI_SMALL).color(p.muted).wrap());
    }
    body_content = body_content.child(source_box).child(caps_box);

    // Keep the header and action buttons pinned while allowing the description, source path, and
    // capability list to scroll cleanly on short windows, high zoom, or 12-capability manifests.
    let body = session_view::scroller::scroller("plugin-trust-body-scroll").build::<App>(
        p,
        col().key("plugin-trust-body-vp").w_full().shrink().min_h(0.0),
        body_content,
    );

    let (later, ok, esc) = (id.clone(), id.clone(), id);
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key("plugin-trust-card")
        .padding(20.0)
        .gap(12.0)
        .role("dialog")
        .label(title)
        .modal_tx(false, move |s: &mut App, tx: &mut Tx| answer(s, &esc, TrustEvent::Later, tx))
        .child(header)
        .child(body)
        .child(
            row()
                .key("plugin-trust-footer")
                .w_full()
                .gap(8.0)
                .child(spacer())
                .child(
                    button(opencode_i18n::t!("rune.plugins.trust.later"), ButtonVariant::Ghost)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            answer(s, &later, TrustEvent::Later, tx)
                        })
                        .build(&kit(p))
                        .key("plugin-trust-later")
                        .autofocus(),
                )
                .child(
                    button(opencode_i18n::t!("rune.plugins.trust.enable"), ButtonVariant::Contrast)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            answer(s, &ok, TrustEvent::Accept, tx)
                        })
                        .build(&kit(p))
                        .key("plugin-trust-enable"),
                ),
        );
    let size = if declared.len() > 6 { DialogSize::Large } else { DialogSize::Normal };
    widgets::sized_modal(
        "plugin-trust",
        p,
        size,
        Fit::Content,
        widgets::dialog_window(cx, s.effective_zoom()),
        card,
    )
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
    let deferred = match &trust {
        Trust::Deferred { hash } if was_unknown => Some((
            hash.clone(),
            app.plugins.list[i].tier,
            app.plugins.list[i].origin.dir().map(std::path::Path::to_path_buf),
        )),
        _ => None,
    };
    app.plugins.list[i].trust = trust;
    let id = app.plugins.list[i].manifest.id.clone();
    if broadcast && let Some((hash, tier, dir)) = deferred {
        sync::broadcast_trust_deferred(app, &id, Some(hash), tier, dir);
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