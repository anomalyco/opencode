//! Unpaid free-model picker (`packages/app/src/providers/models/unpaid.tsx`, `#64927`).
//!
//! Shown instead of the full model dialog when the user has no paid provider connected: lists
//! available free models (if any) above a card grid of popular providers (OpenCode, OpenAI,
//! Anthropic, Google, GitHub Copilot) and a link to view all providers in the Connect dialog.

use opencode_i18n::t;
use opencode_kit::model::Model;
use opencode_ui::dialog::DialogSize;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use rune::{
    Color, Cx, El, Key, KeyEvent, Spring, TextStyle, Transition, Tx, col, el, icon, row,
    spacer, text,
};
use rune_theme_opencode::icons as ic;

use crate::catalog;
use crate::ui::{self, BODY, BODY_MED, DIALOG_CLOSE, Fit};
use crate::{ConnectHost, Modal, ModalEvent};

/// Header title (`dialog.tsx` / `unpaid.tsx:87`): `15px`, `530`, `-0.13px`.
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(16.0).tracking(-0.13);

const CONSOLE_URL: &str = "https://opencode.ai/console?utm_source=opencode-desktop&utm_medium=app&utm_campaign=unpaid-picker";

/// Featured provider order (`unpaid.tsx:19`): OpenCode, then top providers. Go connects through
/// the OpenCode connection, so it is not featured (`#65466`).
const FEATURED: [(&str, &str); 5] = [
    ("opencode", "OpenCode"),
    ("openai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("google", "Google"),
    ("github-copilot", "GitHub Copilot"),
];

enum Target {
    Model {
        key: String,
        provider: String,
        id: String,
    },
    Provider(String),
    AllProviders,
}

impl Target {
    fn element_key(&self) -> String {
        match self {
            Self::Model { key, .. } => format!("unpaid-model-{key}"),
            Self::Provider(id) => format!("unpaid-provider-{id}"),
            Self::AllProviders => "unpaid-view-more-providers".to_owned(),
        }
    }

    fn matches_key(&self, focused: &str) -> bool {
        match self {
            Self::Model { key, .. } => focused.strip_prefix("unpaid-model-") == Some(key.as_str()),
            Self::Provider(id) => focused.strip_prefix("unpaid-provider-") == Some(id.as_str()),
            Self::AllProviders => focused == "unpaid-view-more-providers",
        }
    }
}

/// Strips trailing `(free)` / `free` suffix (`unpaid.tsx:21`).
fn display_model_name(name: &str) -> String {
    let trimmed = name.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [" (free)", " free"] {
        if lower.ends_with(suffix) {
            return trimmed[..trimmed.len() - suffix.len()]
                .trim_end()
                .to_owned();
        }
    }
    trimmed.to_owned()
}

fn featured_providers(host: &dyn ConnectHost) -> Vec<(String, String)> {
    let dir = host.active_directory();
    let dir = (!dir.is_empty()).then_some(dir.as_str());
    let listed = catalog::integrations(host, dir);
    let mut out = Vec::new();
    for (id, fallback) in FEATURED {
        let name = match listed {
            Some(list) => match list.iter().find(|i| i.id == id) {
                Some(i) => {
                    if id == "opencode" {
                        t!("provider.connect.opencode.name").to_owned()
                    } else {
                        i.name.clone()
                    }
                }
                None => continue,
            },
            None => {
                if id == "opencode" {
                    t!("provider.connect.opencode.name").to_owned()
                } else {
                    fallback.to_owned()
                }
            }
        };
        out.push((id.to_owned(), name));
    }
    out
}

/// True when `opencode` already has a healthy connection (for example, an unfunded Console
/// workspace with no paid models yet), so the card links to Console instead of looking signed out.
fn opencode_connected(host: &dyn ConnectHost) -> bool {
    let dir = host.active_directory();
    let dir = (!dir.is_empty()).then_some(dir.as_str());
    catalog::integrations(host, dir)
        .and_then(|list| list.iter().find(|i| i.id == "opencode"))
        .is_some_and(|i| {
            !i.connections.is_empty()
                && i.status.is_none()
                && i.connections.first().is_none_or(|c| c.status.is_none())
        })
}

fn free_models(host: &dyn ConnectHost) -> Vec<Model> {
    host.models().iter().filter(|m| m.free()).cloned().collect()
}

fn targets(host: &dyn ConnectHost) -> Vec<Target> {
    let mut out: Vec<Target> = free_models(host)
        .into_iter()
        .map(|m| Target::Model {
            key: m.key.to_string(),
            provider: m.provider().to_owned(),
            id: m.id().to_owned(),
        })
        .collect();
    for (id, _) in featured_providers(host) {
        out.push(Target::Provider(id));
    }
    out.push(Target::AllProviders);
    out
}

fn initial_model_index(models: &[Model], current_key: Option<&str>) -> usize {
    current_key
        .and_then(|k| models.iter().position(|m| m.key.as_ref() == k))
        .unwrap_or(0)
}

fn initial_target_key(host: &dyn ConnectHost) -> String {
    let models = free_models(host);
    let current_key = host.current_model_key();
    if let Some(m) = models.get(initial_model_index(&models, current_key.as_deref())) {
        format!("unpaid-model-{}", m.key)
    } else if let Some((id, _)) = featured_providers(host).into_iter().next() {
        format!("unpaid-provider-{id}")
    } else {
        "unpaid-view-more-providers".to_owned()
    }
}

/// Opens the unpaid free-model picker modal.
pub fn open(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    host.before_dialog_open();
    let dir = host.active_directory();
    let dir = (!dir.is_empty()).then_some(dir);
    catalog::sync_catalogs(host, dir);
    crate::apply_modal(host, ModalEvent::OpenUnpaid, tx);
    tx.scroll_into_view_in("unpaid-models-scroll", initial_target_key(host));
}

/// Opens the unpaid free-model picker directly for scenes/previews.
pub fn preview(host: &mut dyn ConnectHost) {
    host.connect_mut().modal = Modal::Unpaid { active: None };
}

/// Closes the unpaid free-model picker modal and restores composer focus.
pub fn close(host: &mut dyn ConnectHost, tx: &mut Tx) {
    if !host.connect().is_unpaid_open() {
        return;
    }
    tx.instant();
    crate::apply_modal(host, ModalEvent::CloseUnpaid, tx);
}

enum KeyOutcome {
    Ignored,
    Handled,
    OpenConnect(Option<String>),
}

#[inline(never)]
fn key_inner(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> KeyOutcome {
    let Some(active) = host.connect().unpaid_active() else {
        return KeyOutcome::Ignored;
    };
    let list = targets(host);
    if ev.key == Key::Escape {
        close(host, tx);
    } else if !list.is_empty()
        && !tx.key_modifier_state().hyper()
        && !tx.key_modifier_state().xkb_meta()
        && let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx)
    {
        let n = list.len();
        let focused = tx.focused();
        let current = focused
            .and_then(|key| list.iter().position(|t| t.matches_key(key)))
            .or_else(|| {
                (focused != Some("unpaid-models-close"))
                    .then_some(active)
                    .flatten()
            });
        let next = match (current, step > 0) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        tx.instant();
        if let Modal::Unpaid { active } = &mut host.connect_mut().modal {
            *active = Some(next);
        }
        if let Some(next_key) = list.get(next).map(Target::element_key) {
            tx.scroll_into_view_in("unpaid-models-scroll", next_key.clone());
            tx.focus_in("unpaid-models-dialog", next_key, true);
        }
    } else if ev.key == Key::Enter
        && let Some(target) = active.and_then(|i| list.into_iter().nth(i))
    {
        match target {
            Target::Model { provider, id, .. } => {
                host.select_free_model(&provider, &id, tx);
                close(host, tx);
            }
            Target::Provider(id) if id == "opencode" && opencode_connected(host) => {
                let _ = host.open_external(CONSOLE_URL, tx);
            }
            Target::Provider(id) => return KeyOutcome::OpenConnect(Some(id)),
            Target::AllProviders => return KeyOutcome::OpenConnect(None),
        }
    }
    KeyOutcome::Handled
}

/// Esc closes; Up/Down cycle through free models and provider cards; Enter activates.
pub fn key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match key_inner(host, ev, tx) {
        KeyOutcome::Ignored => false,
        KeyOutcome::Handled => true,
        KeyOutcome::OpenConnect(id) => {
            crate::open(host, id.as_deref(), false, tx);
            true
        }
    }
}

/// Like [`key`], delegating provider-card and "view more providers" activation to `open_connect`
/// so split WebAssembly hosts avoid a direct edge into `crate::open`.
pub fn key_with<H: ConnectHost + 'static>(
    host: &mut H,
    ev: &KeyEvent,
    tx: &mut Tx,
    open_connect: fn(&mut H, Option<&str>, &mut Tx),
) -> bool {
    match key_inner(host, ev, tx) {
        KeyOutcome::Ignored => false,
        KeyOutcome::Handled => true,
        KeyOutcome::OpenConnect(id) => {
            open_connect(host, id.as_deref(), tx);
            true
        }
    }
}

/// Modal overlay layer for the unpaid free-model picker (`DialogSize::Large`, content fit).
pub fn layer<H: ConnectHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !s.connect().is_unpaid_open() {
        return Vec::new();
    }
    let win = ui::dialog_window(s, cx);
    dialog(s, p, win)
}

/// Like [`layer`], delegating provider-card and "view more providers" presses to `open_connect`.
pub fn layer_with<H: ConnectHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    open_connect: fn(&mut H, Option<&str>, &mut Tx),
) -> Vec<El> {
    if !s.connect().is_unpaid_open() {
        return Vec::new();
    }
    let win = ui::dialog_window(s, cx);
    dialog_with(s, p, win, open_connect)
}

struct DialogHooks<'a> {
    close_btn: &'a dyn Fn(El) -> El,
    model_row: &'a dyn Fn(El, String, String) -> El,
    provider_card: &'a dyn Fn(El, String, bool) -> El,
    more_btn: &'a dyn Fn(El) -> El,
    scroll: &'a dyn Fn(El, El) -> El,
    modal: &'a dyn Fn(El) -> El,
}

#[inline(never)]
fn dialog_inner(s: &dyn ConnectHost, p: &Pal, win: [f32; 2], hooks: &DialogHooks<'_>) -> Vec<El> {
    let Some(active) = s.connect().unpaid_active() else {
        return Vec::new();
    };
    let models = free_models(s);
    let providers = featured_providers(s);
    let current_key = s.current_model_key();
    let two_col = win[0] >= 640.0;

    let close_btn = (hooks.close_btn)(
        el().key("unpaid-models-close")
            .role("button")
            .label_static(t!("common.close"))
            .size(20.0, 20.0)
            .radius(4.0)
            .center()
            .hover(p.hover)
            .press(p.pressed)
            .child(icon(&DIALOG_CLOSE, 16.0).color(p.icon_muted)),
    );

    // `unpaid.tsx:87` (`#64927`): `px-5 pb-1` header with 15px 530 title.
    let header = row()
        .key("unpaid-models-header")
        .w_full()
        .pt(16.0)
        .px(20.0)
        .pb(4.0)
        .center_y()
        .child(
            text(t!("dialog.model.select.title"))
                .font(TITLE)
                .color(p.text)
                .grow(1.0)
                .shrink(),
        )
        .child(close_btn);

    let free_section = (!models.is_empty()).then(|| {
        let mut free_section = col().key("unpaid-free-models").w_full().pb(12.0).child(
            row().w_full().h(32.0).px(12.0).pb(8.0).center_y().child(
                text(t!("dialog.model.unpaid.freeModels.title"))
                    .font(BODY.features("\"tnum\""))
                    .color(p.muted),
            ),
        );

        let autofocus_idx = initial_model_index(&models, current_key.as_deref());
        for (idx, m) in models.iter().enumerate() {
            let display = display_model_name(&m.name);
            let is_current = current_key.as_deref() == Some(m.key.as_ref());
            let is_active = active == Some(idx);
            let (provider, id) = (m.provider().to_owned(), m.id().to_owned());
            let mut r = (hooks.model_row)(
                row()
                    .key(format!("unpaid-model-{}", m.key))
                    .role("button")
                    .label(display.clone())
                    .checked(is_current)
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if is_active {
                        p.hover
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(p.hover)
                    .press(p.pressed)
                    .focus_inset(p),
                provider,
                id,
            )
            .child(
                text(display)
                    .font(BODY_MED)
                    .color(p.text)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(ui::badge(p, t!("model.tag.free")));
            if m.latest() {
                r = r.child(ui::badge(p, t!("model.tag.latest")));
            }
            if is_current {
                r = r
                    .child(spacer())
                    .child(icon(&ic::CHECK_SMALL, 16.0).color(p.icon));
            }
            if idx == autofocus_idx {
                r = r.autofocus();
            }
            free_section = free_section.child(r);
        }
        free_section
    });

    // `unpaid.tsx:138-190` (`#64927`): light uses `layer2` container + elevated `bg_base` cards;
    // dark uses `layer1` container + `bg_base` cards with `inset 0 0 0 0.5px border-strong`.
    let console_connected = opencode_connected(s);
    let card_index_base = models.len();
    let provider_card = |idx: usize, id: String, name: String| -> El {
        let is_active = active == Some(card_index_base + idx);
        let is_opencode = id == "opencode";
        let open_console = is_opencode && console_connected;
        let note = is_opencode.then(|| {
            if open_console {
                t!("rune.connect.unpaid.opencode.connectedNote")
            } else {
                t!("dialog.provider.opencode.note")
            }
        });
        let pick_id = id.clone();
        let mut title_row = row()
            .gap(6.0)
            .center_y()
            .min_w(0.0)
            .child(text(name.clone()).font(BODY_MED).color(p.text).truncate());
        if open_console {
            title_row = title_row.child(ui::badge(p, t!("dialog.provider.connected")));
        }
        let mut label_col = col().grow(1.0).shrink().min_w(0.0).child(title_row);
        if let Some(tagline) = note {
            label_col = label_col.child(text(tagline).font(BODY).color(p.muted).wrap());
        }
        let mut card = (hooks.provider_card)(
            row()
                .key(format!("unpaid-provider-{id}"))
                .role("button")
                .label(name)
                .w_full()
                .min_h(44.0)
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(6.0)
                .fill(if is_active { p.layer1 } else { p.bg_base })
                .hover(p.layer1)
                .press(p.pressed)
                .focus_inset(p),
            pick_id,
            open_console,
        )
        .child(el().mt(2.0).child(ui::provider_mark(&id, p.icon)))
        .child(label_col);
        if open_console {
            card = card.center_y().child(
                row()
                    .gap(4.0)
                    .center_y()
                    .child(text(t!("provider.connect.console.key.console")).font(BODY_MED).color(p.muted))
                    .child(icon(&ic::ARROW_UP_RIGHT, 14.0).color(p.icon_muted)),
            );
        }
        let card = if models.is_empty() && idx == 0 {
            card.autofocus()
        } else {
            card
        };
        if p.dark {
            card.box_shadow(Pal::ring_in(p.q.border_strong))
        } else {
            card.elevate(p.raised)
        }
    };

    let mut grid = col().w_full().gap(6.0);
    if two_col {
        // Feature OpenCode full-width on top so its subtitle reads without clipping and the
        // remaining four providers form a balanced 2x2 grid below.
        let (rest, offset) = match providers.split_first() {
            Some(((id, name), tail)) if id == "opencode" => {
                grid = grid.child(provider_card(0, id.clone(), name.clone()));
                (tail, 1)
            }
            _ => (providers.as_slice(), 0),
        };
        for (row_idx, pair) in rest.chunks(2).enumerate() {
            let mut r = row().w_full().gap(8.0);
            for (col_idx, (id, name)) in pair.iter().enumerate() {
                r = r.child(col().grow(1.0).shrink().min_w(0.0).child(provider_card(
                    offset + row_idx * 2 + col_idx,
                    id.clone(),
                    name.clone(),
                )));
            }
            if pair.len() == 1 {
                r = r.child(col().grow(1.0).shrink().min_w(0.0));
            }
            grid = grid.child(r);
        }
    } else {
        for (idx, (id, name)) in providers.iter().enumerate() {
            grid = grid.child(provider_card(idx, id.clone(), name.clone()));
        }
    }

    let more_idx = card_index_base + providers.len();
    let more_btn = (hooks.more_btn)(
        row()
            .key("unpaid-view-more-providers")
            .role("button")
            .label_static(t!("dialog.model.unpaid.viewMoreProviders"))
            .w_full()
            .h(32.0)
            .px(12.0)
            .center_y()
            .radius(6.0)
            .fill(if active == Some(more_idx) {
                p.hover
            } else {
                Color::TRANSPARENT
            })
            .hover(p.hover)
            .press(p.pressed)
            .focus_inset(p)
            .child(
                text(t!("dialog.model.unpaid.viewMoreProviders"))
                    .font(BODY)
                    .color(p.muted),
            ),
    );

    let more_btn = if models.is_empty() && providers.is_empty() {
        more_btn.autofocus()
    } else {
        more_btn
    };

    let add_more = col()
        .key("unpaid-add-more")
        .w_full()
        .radius(8.0)
        .fill(if p.dark { p.layer1 } else { p.layer2 })
        .box_shadow(Pal::ring_in(p.border_muted))
        .px(10.0)
        .pt(8.0)
        .pb(10.0)
        .child(
            row().w_full().h(32.0).px(2.0).pb(8.0).center_y().child(
                text(t!("dialog.model.unpaid.addMore.title"))
                    .font(BODY.features("\"tnum\""))
                    .color(p.muted),
            ),
        )
        .child(grid.child(more_btn));

    let body_content = col()
        .w_full()
        .px(8.0)
        .pb(8.0)
        .children(free_section)
        .child(add_more);
    let body = (hooks.scroll)(col().w_full().shrink().min_h(0.0), body_content);

    let surface = (hooks.modal)(
        ui::overlay(p, col())
            .key("unpaid-models-dialog")
            .role("dialog")
            .label_static(t!("dialog.model.select.title"))
            .radius(12.0)
            .fill(p.bg_base)
            .clip_soft(0.0)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .child(header)
            .child(body),
    );

    ui::sized_modal(
        "unpaid-models",
        p,
        DialogSize::Large,
        Fit::Content,
        win,
        surface,
    )
}

pub fn dialog<H: ConnectHost + 'static>(s: &H, p: &Pal, win: [f32; 2]) -> Vec<El> {
    dialog_with(s, p, win, |s, id, tx| crate::open(s, id, false, tx))
}

/// Like [`dialog`], delegating provider-card and "view more providers" presses to `open_connect`
/// so split WebAssembly hosts avoid a direct edge into `crate::open`.
pub fn dialog_with<H: ConnectHost + 'static>(
    s: &H,
    p: &Pal,
    win: [f32; 2],
    open_connect: fn(&mut H, Option<&str>, &mut Tx),
) -> Vec<El> {
    let close_btn = |btn: El| btn.on_press(|s: &mut H, tx: &mut Tx| close(s, tx));
    let model_row = |r: El, provider: String, id: String| {
        r.on_press(move |s: &mut H, tx: &mut Tx| {
            s.select_free_model(&provider, &id, tx);
            close(s, tx);
        })
    };
    let provider_card = |card: El, pick_id: String, open_console: bool| {
        card.on_press(move |s: &mut H, tx: &mut Tx| {
            if open_console {
                let _ = s.open_external(CONSOLE_URL, tx);
            } else {
                open_connect(s, Some(&pick_id), tx);
            }
        })
    };
    let more_btn = |btn: El| btn.on_press(move |s: &mut H, tx: &mut Tx| open_connect(s, None, tx));
    let scroll = |outer: El, inner: El| {
        opencode_ui::scroller::scroller("unpaid-models-scroll").build::<H>(p, outer, inner)
    };
    let modal = |surface: El| surface.modal_tx(true, |s: &mut H, tx: &mut Tx| close(s, tx));
    dialog_inner(
        s,
        p,
        win,
        &DialogHooks {
            close_btn: &close_btn,
            model_row: &model_row,
            provider_card: &provider_card,
            more_btn: &more_btn,
            scroll: &scroll,
            modal: &modal,
        },
    )
}
