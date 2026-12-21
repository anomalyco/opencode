//! The one-time prompt before a plugin from outside the app first runs (one from
//! `plugins-override/`, `<data>/plugins/`, or a local package). Its OK is for the plugin's files
//! as they are: their SHA-256 is remembered, and a changed plugin (including any added capability
//! in `plugin.toml`) asks again. Built-ins and `--plugin-dir` don't ask. What the user chose is
//! the plugin's record in the app's database (`super::boot::save_record`).

use opencode_plugin_runtime::capabilities::{self, CapabilitySet};
use opencode_plugin_spec::Capability;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_SMALL};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, DialogKind, DialogSize, Fit, button};
use rune::{El, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_psychoscript::LogLevel;

use super::sources_host::{self, PluginSourcesHost};
use crate::App;
use crate::plugin_host::{Tier, Trust, TrustEffect, TrustEvent};

const BADGE_TEXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);
const SECTION_TITLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CAP_TOKEN: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).mono();
const PATH_STYLE: TextStyle = UI_SMALL.mono();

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

mod dialog_ops {
    use opencode_ui::palette::Pal;
    use opencode_ui::scroller;
    use rune::{El, Tx};
    use rune_kit::Button;

    use super::super::sources_host::PluginSourcesHost;
    use super::answer;
    use crate::plugin_host::TrustEvent;

    pub(super) trait TrustDialogOps: 'static {
        fn build_scroller(&self, p: &Pal, vp: El, content: El) -> El;
        fn wire_modal(&self, card: El, id: String) -> El;
        fn wire_button(&self, btn: Button, id: String, accept: bool) -> Button;
    }

    const _: Option<&dyn TrustDialogOps> = None;

    impl<H: PluginSourcesHost + 'static> TrustDialogOps for H {
        fn build_scroller(&self, p: &Pal, vp: El, content: El) -> El {
            scroller::scroller("plugin-trust-body-scroll").build::<H>(p, vp, content)
        }

        fn wire_modal(&self, card: El, id: String) -> El {
            card.modal_tx(false, move |s: &mut H, tx: &mut Tx| {
                answer(s, &id, TrustEvent::Later, tx)
            })
        }

        fn wire_button(&self, btn: Button, id: String, accept: bool) -> Button {
            btn.on_press(move |s: &mut H, tx: &mut Tx| {
                let event = if accept { TrustEvent::Accept } else { TrustEvent::Later };
                answer(s, &id, event, tx)
            })
        }
    }
}

#[inline(never)]
fn dialog_inner(
    ops: &dyn dialog_ops::TrustDialogOps,
    p: &Pal,
    prompt: sources_host::TrustPrompt<'_>,
    window: [f32; 2],
) -> Vec<El> {
    let (id, name) = (prompt.manifest.id.clone(), prompt.manifest.name.clone());
    let is_override = prompt.tier == Tier::Override;
    let declared = CapabilitySet::declared(prompt.manifest);
    let provenance = prompt.provenance;

    let title = opencode_i18n::t!("rune.plugins.trust.title", name = &name);
    let description = if is_override {
        opencode_i18n::t!(
            "rune.plugins.trust.description",
            name = &name,
            version = &prompt.manifest.version
        )
    } else if let Some(ref server) = prompt.remote_server {
        if declared.is_empty() {
            opencode_i18n::t!("rune.plugins.trust.descriptionRemoteReadOnly", name = &name, version = &prompt.manifest.version, server = server)
        } else {
            opencode_i18n::t!("rune.plugins.trust.descriptionRemoteScoped", name = &name, version = &prompt.manifest.version, server = server)
        }
    } else if declared.is_empty() {
        opencode_i18n::t!("rune.plugins.trust.descriptionReadOnly", name = &name, version = &prompt.manifest.version)
    } else {
        opencode_i18n::t!("rune.plugins.trust.descriptionScoped", name = &name, version = &prompt.manifest.version)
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
                .child(text(prompt.tier.label()).font(BADGE_TEXT).color(if is_override { p.warning } else { p.muted })),
        );

    let source_meta = match provenance {
        Some(ref prov) if !prov.is_empty() => format!("{} · {prov}", prompt.tier.label()),
        _ => format!("{} · v{}", prompt.tier.label(), prompt.manifest.version),
    };
    let origin_text = {
        let raw = prompt.origin.describe();
        match prompt.remote_server.as_deref() {
            Some(srv) => match raw.strip_prefix(srv.trim_end_matches('/')) {
                Some(rest) if rest.starts_with('/') => {
                    let b = rest.as_bytes();
                    if b.get(1).is_some_and(u8::is_ascii_alphabetic) && b.get(2) == Some(&b':') {
                        rest[1..].to_owned()
                    } else {
                        rest.to_owned()
                    }
                }
                _ => raw,
            },
            None => raw,
        }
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
            col()
                .w_full()
                .gap(2.0)
                .child(
                    text(opencode_i18n::t!("rune.plugins.trust.source"))
                        .font(SECTION_TITLE)
                        .color(p.text),
                )
                .child(text(source_meta).font(UI_SMALL).color(p.muted).wrap()),
        )
        .child(
            text(origin_text)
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
                with_prefixed_key("plugin-trust-cap-", cap.as_str(), |k| row().key(k))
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
    if let Some(d) = prompt.manifest.description.as_ref().filter(|d| !d.is_empty()) {
        body_content = body_content.child(text(d.clone()).font(UI_SMALL).color(p.muted).wrap());
    }
    body_content = body_content.child(source_box).child(caps_box);

    // Keep the header and action buttons pinned while allowing the description, source path, and
    // capability list to scroll cleanly on short windows, high zoom, or 12-capability manifests.
    let body = ops.build_scroller(
        p,
        col().key("plugin-trust-body-vp").w_full().shrink().min_h(0.0),
        body_content,
    );

    let (later, ok, esc) = (id.clone(), id.clone(), id);
    let card = ops
        .wire_modal(
            widgets::dialog_card(p, DialogKind::Form)
                .key("plugin-trust-card")
                .padding(20.0)
                .gap(12.0)
                .role("dialog")
                .label(title),
            esc,
        )
        .child(header)
        .child(body)
        .child(
            row()
                .key("plugin-trust-footer")
                .w_full()
                .gap(8.0)
                .child(spacer())
                .child(
                    ops.wire_button(
                        button(opencode_i18n::t!("rune.plugins.trust.later"), ButtonVariant::Ghost),
                        later,
                        false,
                    )
                    .build(&kit(p))
                    .key("plugin-trust-later")
                    .autofocus(),
                )
                .child(
                    ops.wire_button(
                        button(opencode_i18n::t!("rune.plugins.trust.enable"), ButtonVariant::Contrast),
                        ok,
                        true,
                    )
                    .build(&kit(p))
                    .key("plugin-trust-enable"),
                ),
        );
    let size = if declared.len() > 6 { DialogSize::Large } else { DialogSize::Normal };
    widgets::sized_modal("plugin-trust", p, size, Fit::Content, window, card)
}

#[inline]
pub(super) fn dialog_host<H: PluginSourcesHost + 'static>(
    host: &H,
    p: &Pal,
    cx: &rune::Cx<H>,
) -> Vec<El> {
    let Some(prompt) = host.pending_trust_prompt() else { return Vec::new() };
    dialog_inner(host, p, prompt, widgets::dialog_window(cx, host.effective_zoom()))
}

fn answer(host: &mut dyn PluginSourcesHost, id: &str, event: TrustEvent, tx: &mut Tx) {
    tx.animated();
    if let Some(i) = host.find_plugin(id) {
        step_trust_host(host, i, event);
    }
}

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

pub fn dialog(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    dialog_host(s, p, cx)
}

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