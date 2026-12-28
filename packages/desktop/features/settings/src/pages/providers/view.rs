//! View builders, removal confirmation modal, and account-action effects for Settings › Providers.
//!
//! On `wasm32`, every entry point reachable from [`super::split_bridge::install_for`] bounds `H`
//! strictly by `H: 'static` so `settings_providers` never coerces `App` to `dyn SettingsHost` or
//! `dyn PopupHost` and hoists `settings`-owned vtables into shared modules.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use std::any::Any;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;

use opencode_i18n::t;
use opencode_kit::integration::{ConnectionStatus, Integration};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::popup::{self, MenuButton as _, PopupHost};
use opencode_ui::popup::{Item, Menu, dots_menu_button_face};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, DialogSize, Fit, badge, button, dialog_window, sized_modal};
use rune::machine::Effects;
use rune::{Align, Color, Cursor, Cx, El, Key, KeyEvent, Link, LinkPaint, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant};
use rune_theme_opencode::icons as ic;

#[cfg(target_arch = "wasm32")]
use super::split_bridge;
use super::{Accounts, Effect, Event, Removal};
use crate::PROVIDER_REMOVAL_OVERLAY_ID;
use crate::host::{ProviderRow, SettingsHost};
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::pages::models::ConsoleGroup;
use crate::pages::{BODY, NAME, NAME_REGULAR, catalog, header_with, page, section};

/// `dialog-title`: 15 on 20 at 530, -0.13 tracking.
const DIALOG_TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const CONSOLE_URL: &str = "https://opencode.ai/console?utm_source=opencode-desktop&utm_medium=app&utm_campaign=settings-providers";

#[cfg(not(target_arch = "wasm32"))]
fn console_group(s: &dyn SettingsHost) -> Option<ConsoleGroup> { crate::pages::models::console_group(s) }
#[cfg(target_arch = "wasm32")]
fn console_group(s: &dyn SettingsHost) -> Option<ConsoleGroup> { split_bridge::console_group(s) }

#[cfg(not(target_arch = "wasm32"))]
fn open_for_provider(s: &mut dyn SettingsHost, provider: &str, tx: &mut Tx) { crate::pages::models::open_for_provider(s, provider, tx); }
#[cfg(target_arch = "wasm32")]
fn open_for_provider(s: &mut dyn SettingsHost, provider: &str, tx: &mut Tx) { split_bridge::open_for_provider(s, provider, tx); }

#[cfg(not(target_arch = "wasm32"))]
fn popular_ids() -> &'static [&'static str] { &crate::pages::models::POPULAR }
#[cfg(target_arch = "wasm32")]
fn popular_ids() -> &'static [&'static str] { split_bridge::popular() }

#[cfg(not(target_arch = "wasm32"))]
fn step_machine(accounts: &mut Accounts, event: Event) -> Effects<Effect> { accounts.step(event) }
#[cfg(target_arch = "wasm32")]
fn step_machine(accounts: &mut Accounts, event: Event) -> Effects<Effect> { split_bridge::step_machine(accounts, event) }

fn note(id: &str) -> Option<&'static str> {
    Some(match id {
        "opencode" => t!("dialog.provider.opencode.note"),
        "opencode-go" => t!("dialog.provider.opencodeGo.tagline"),
        "anthropic" => t!("dialog.provider.anthropic.note"),
        "claude-agent" => t!("dialog.provider.claudeAgent.note"),
        "openai" => t!("dialog.provider.openai.note"),
        "google" => t!("dialog.provider.google.note"),
        "openrouter" => t!("dialog.provider.openrouter.note"),
        "vercel" => t!("dialog.provider.vercel.note"),
        _ if id.starts_with("github-copilot") => t!("dialog.provider.copilot.note"),
        _ => return None,
    })
}

/// Steps the Connected rows' account state machine and executes resulting server effects.
pub(super) fn step_accounts_impl(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    tx.instant();
    let was_confirm = matches!(s.settings_pages().accounts, Accounts::Confirm(_));
    let effects = step_machine(&mut s.settings_pages_mut().accounts, event);
    let is_confirm = matches!(s.settings_pages().accounts, Accounts::Confirm(_));
    if !was_confirm && is_confirm {
        let return_focus = tx.focused().map(str::to_owned);
        s.on_overlay_opened(PROVIDER_REMOVAL_OVERLAY_ID, return_focus);
    } else if was_confirm && !is_confirm {
        s.on_overlay_closed(PROVIDER_REMOVAL_OVERLAY_ID);
    }
    for effect in effects {
        match effect {
            Effect::Remove(Removal::Provider { id, name, .. }) => disconnect_provider(s, &id, &name),
            Effect::Remove(Removal::Account { credential, provider, last, .. }) => remove_account(s, &credential, &provider, last, tx),
            Effect::Rename { credential, label } => rename_account(s, credential, label),
        }
    }
}

fn ask_disconnect_provider(s: &mut dyn SettingsHost, id: &str, name: &str, tx: &mut Tx) {
    let providers = s.provider_rows(None);
    let count = providers.iter().filter(|pi| pi.integration.as_deref().unwrap_or(&pi.id) == id).count();
    let description = if id == "opencode" && count > 1 {
        let workspace = s
            .integrations(None)
            .unwrap_or_default()
            .iter()
            .find(|i| i.id == id)
            .and_then(|i| i.connections.iter().find(|c| c.credential))
            .map_or(t!("usage.workspace.fallback"), |c| c.label.as_str());
        opencode_i18n::plural!("settings.providers.disconnect.consoleDescription", count, workspace = workspace)
    } else {
        t!("settings.providers.disconnect.description").to_owned()
    };
    step_accounts_impl(s, Event::Ask(Removal::Provider { id: id.to_owned(), name: name.to_owned(), description }), tx);
}

fn open_connect_from_settings(s: &mut dyn SettingsHost, provider: Option<&str>, tx: &mut Tx) {
    s.open_connect(provider, true, tx);
}

fn add_account(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    step_accounts_impl(s, Event::Close, tx);
    s.open_connect(Some(id), true, tx);
}

fn rename_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift {
        return false;
    }
    step_accounts_impl(s, Event::Cancel, tx);
    true
}

#[inline(never)]
fn removal_copy(target: &Removal) -> (String, String, &'static str) {
    match target {
        Removal::Provider { name, description, .. } => (t!("settings.providers.disconnect.title", provider = name), description.clone(), t!("common.disconnect")),
        Removal::Account { label, provider, last, identity, .. } => {
            // An identity's sign-in is shared, so removing it signs out everything that uses the identity.
            let description = if let Some(identity) = identity.as_deref().filter(|id| !id.is_empty()) {
                t!("settings.providers.account.remove.identityDescription", identity = identity)
            } else if *last {
                t!("settings.providers.account.remove.finalDescription", provider = provider)
            } else {
                t!("settings.providers.account.remove.description", provider = provider)
            };
            (t!("settings.providers.account.remove.title", account = label), description, t!("dialog.provider.accounts.remove"))
        }
    }
}

#[inline(never)]
fn confirmation_card(p: &Pal, title: String, description: String, cancel_btn: El, confirm_btn: El) -> El {
    let inner = col().w_full().clip_rounded(12.0)
        .child(col().padding(16.0).gap(4.0).child(text(title.clone()).font(DIALOG_TITLE).color(p.text).wrap()).child(text(description).key("provider-removal-desc").font(BODY).color(p.muted).wrap()))
        .child(row().padding(16.0).gap(8.0).child(spacer()).child(cancel_btn).child(confirm_btn));
    widgets::overlay(p, col()).key("provider-removal").role("alertdialog").label(title).described_by("provider-removal-desc").radius(12.0).fill(p.layer1).child(inner)
}

#[inline(never)]
fn confirmation_inner(target: &Removal, p: &Pal, window: [f32; 2], wire_press: fn(Button, bool) -> Button, wire_modal: fn(El) -> El) -> Vec<El> {
    let (title, description, action) = removal_copy(target);
    let cancel_btn = wire_press(button(t!("common.cancel"), ButtonVariant::Ghost), false).build(&kit(p)).autofocus();
    let confirm_btn = wire_press(button(action, ButtonVariant::Danger), true).build(&kit(p));
    let card = wire_modal(confirmation_card(p, title, description, cancel_btn, confirm_btn));
    sized_modal("provider-removal-modal", p, DialogSize::Normal, Fit::Content, window, card)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn confirmation_impl<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Accounts::Confirm(target) = &s.settings_pages().accounts else { return vec![] };
    confirmation_inner(
        target,
        p,
        dialog_window(cx, s.zoom()),
        |btn: Button, submit: bool| btn.on_press(move |s: &mut H, tx: &mut Tx| step_accounts_impl(s, if submit { Event::Submit } else { Event::Cancel }, tx)),
        |card: El| card.modal_tx(true, |s: &mut H, tx: &mut Tx| step_accounts_impl(s, Event::Cancel, tx)),
    )
}

#[cfg(target_arch = "wasm32")]
pub(super) fn confirmation_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = split_bridge::as_settings_host(host) else { return Vec::new() };
    let Accounts::Confirm(target) = &s.settings_pages().accounts else { return vec![] };
    confirmation_inner(
        target,
        p,
        dialog_window(cx, s.zoom()),
        |btn: Button, submit: bool| btn.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| step_accounts_impl(h, if submit { Event::Submit } else { Event::Cancel }, tx))),
        |card: El| card.modal_tx(true, |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| step_accounts_impl(h, Event::Cancel, tx))),
    )
}

fn source(i: Option<&Integration>) -> &'static str {
    let Some(i) = i else { return t!("settings.providers.tag.other") };
    match i.connections.iter().find(|c| c.credential) {
        Some(c) if c.method == "key" => t!("provider.connect.method.apiKey"),
        Some(_) => t!("settings.providers.tag.account"),
        None if i.connections.iter().any(|c| !c.credential) => t!("settings.providers.tag.environment"),
        None => t!("settings.providers.tag.config"),
    }
}

#[inline(never)]
fn collect_provider_lists<'a>(
    s: &dyn SettingsHost,
    provider_rows: &'a [ProviderRow],
    integrations: &[std::sync::Arc<Integration>],
    managed: Option<&ConsoleGroup>,
) -> (Vec<&'a ProviderRow>, Vec<(String, String)>) {
    let console_connected = integrations.iter().find(|i| i.id == "opencode").is_some_and(|i| !i.connections.is_empty());
    let paid = |id: &str| s.models().iter().any(|m| m.provider() == id && !m.free());
    let mut connected: Vec<&ProviderRow> = provider_rows.iter()
        .filter(|pi| pi.id != "opencode" || managed.is_some() || console_connected || paid(&pi.id))
        .collect();
    if let Some(pos) = connected.iter().position(|pi| pi.id == "opencode-go") {
        connected[..=pos].rotate_right(1);
    }
    let displayed: Vec<&ProviderRow> = match managed {
        Some(cg) => connected.iter().copied().filter(|pi| pi.id == cg.root_id || pi.id == "opencode-go" || !cg.ids.contains(&pi.id)).collect(),
        None => connected.clone(),
    };
    let ids: Vec<&str> = connected.iter().map(|pi| pi.id.as_str()).collect();
    let popular_order = popular_ids();
    let mut popular: Vec<(usize, String, String)> = integrations.iter()
        .filter(|i| popular_order.contains(&i.id.as_str()))
        // OpenCode Go connects through OpenCode, so it is listed only for someone who has saved a Go
        // key (`providers.tsx` `popular`, opencode#65740).
        .filter(|i| i.id != "opencode-go" || i.connections.iter().any(|c| c.credential))
        .filter(|i| if i.id == "opencode" { i.connections.iter().find(|c| c.credential).is_none_or(|c| c.method != "oauth") } else { !ids.contains(&i.id.as_str()) })
        .enumerate().map(|(seq, i)| (seq, i.id.clone(), i.name.clone())).collect();
    popular.sort_unstable_by_key(|(seq, id, _)| (popular_order.iter().position(|p| p == id), *seq));
    // Claude Agent connects from Anthropic's row while both are still to connect (`providers.tsx`
    // `popular`, `providers/catalog/order.ts` `listedUnder`, `opencode#70138`).
    if popular.iter().any(|(_, id, _)| id == "anthropic") {
        popular.retain(|(_, id, _)| id != "claude-agent");
    }
    (displayed, popular.into_iter().map(|(_, id, name)| (id, name)).collect())
}

#[inline(never)]
fn view_all_face(p: &Pal) -> El {
    let more_words = t!("dialog.provider.viewAll");
    text(more_words).key("settings-providers-view-all").font(NAME).color(p.accent)
        // Inside `.settings-section` (`gap: 16px`) plus `.settings-providers-view-all { margin-top: 20px }` (`settings.css`).
        .mt(36.0)
        .link(Link::new(0..more_words.len(), "more").role("button").label(more_words).hover(LinkPaint::new().color(p.accent_hover)))
        // `.settings-providers-view-all`: the arrow on Desktop (`packages/desktop/src/renderer/styles.css:15`).
        .cursor(rune::Cursor::Default)
}

#[inline(never)]
fn providers_page_frame(p: &Pal, switcher: Option<El>, connected_rows: Vec<El>, popular_rows: Vec<El>, more: El) -> El {
    let connected_list = if connected_rows.is_empty() {
        catalog(p, "connected-providers", vec![el().py(16.0).child(text(t!("settings.providers.connected.empty")).font(NAME_REGULAR).color(p.muted))])
    } else {
        catalog(p, "connected-providers", connected_rows)
    };
    let body = col().key("settings-providers").w_full().gap(32.0).mt(8.0)
        .child(section(p, "connected-providers-section", Some(t!("settings.providers.section.connected")), connected_list))
        .child(col().w_full().child(section(p, "popular-providers-section", Some(t!("settings.providers.section.popular")), catalog(p, "popular-providers", popular_rows))).child(more));
    page(p, "settings-providers-page", header_with(p, t!("settings.providers.title"), t!("settings.providers.description"), switcher), body)
}

struct AccountsMenuArgs {
    anchor: String,
    account_list: Vec<(String, String)>,
    active_id: Option<String>,
    has_identity: bool,
    add_id: String,
    provider_name: String,
}

struct OptionsMenuArgs {
    anchor: String,
    provider: String,
    name: String,
    active: Option<(String, String, Option<String>)>,
    last: bool,
}

trait ProvidersOps {
    fn wire_view_all(&self, el: El) -> El;
    fn switcher(&self, p: &Pal) -> Option<El>;
    fn wire_console_toggle(&self, el: El) -> El;
    fn wire_console_item(&self, el: El, pid: String) -> El;
    fn wire_disconnect(&self, btn: Button, id: String, name: String) -> Button;
    fn wire_connect(&self, btn: Button, id: String) -> Button;
    fn wire_open_console(&self, btn: Button) -> Button;
    fn go_usage(&self, p: &Pal) -> Option<El>;
    fn wire_rename(&self, input: rune_kit::TextInput) -> rune_kit::TextInput;
    fn menu_open(&self, anchor: &str) -> bool;
    fn wire_accounts_menu(&self, trigger: El, args: AccountsMenuArgs) -> El;
    fn wire_options_menu(&self, dots: El, args: OptionsMenuArgs) -> El;
}

const _: Option<&dyn ProvidersOps> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + PopupHost + 'static> ProvidersOps for H {
    fn wire_view_all(&self, el: El) -> El {
        el.on_link(|s: &mut H, _: &str, tx: &mut Tx| open_connect_from_settings(s, None, tx))
    }
    fn switcher(&self, p: &Pal) -> Option<El> {
        crate::pages::servers::switcher(self, p)
    }
    fn wire_console_toggle(&self, el: El) -> El {
        el.on_press(|s: &mut H, tx: &mut Tx| toggle_console_providers(s, tx))
    }
    fn wire_console_item(&self, el: El, pid: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| open_for_provider(s, &pid, tx))
    }
    fn wire_disconnect(&self, btn: Button, id: String, name: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| ask_disconnect_provider(s, &id, &name, tx))
    }
    fn wire_connect(&self, btn: Button, id: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| open_connect_from_settings(s, Some(&id), tx))
    }
    fn wire_open_console(&self, btn: Button) -> Button { btn.on_press(|s: &mut H, tx: &mut Tx| s.open_external(CONSOLE_URL, tx)) }
    fn go_usage(&self, p: &Pal) -> Option<El> {
        crate::pages::go_usage::trigger(self, p)
    }
    fn wire_rename(&self, input: rune_kit::TextInput) -> rune_kit::TextInput {
        input
            .on_edit_opt(|s: &mut H| s.settings_pages_mut().accounts.field_mut())
            .on_submit(|s: &mut H, tx: &mut Tx| step_accounts_impl(s, Event::Submit, tx))
            .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| rename_key(s, ev, tx))
    }
    fn menu_open(&self, anchor: &str) -> bool {
        self.popup().open_at(anchor)
    }
    fn wire_accounts_menu(&self, trigger: El, args: AccountsMenuArgs) -> El {
        let AccountsMenuArgs { anchor, account_list, active_id, has_identity, add_id, provider_name } = args;
        let anchor_click = anchor.clone();
        trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| {
            let menu = build_accounts_popup_menu(&account_list, active_id.as_deref(), has_identity);
            let (account_list, active_id, add_id, provider_name) =
                (account_list.clone(), active_id.clone(), add_id.clone(), provider_name.clone());
            popup::open(s, menu, anchor_click.clone(), tx, move |s: &mut H, picked, tx| {
                handle_account_pick(s, picked, &add_id, active_id.as_deref(), &account_list, &provider_name, tx);
            });
        })
    }
    fn wire_options_menu(&self, dots: El, args: OptionsMenuArgs) -> El {
        let OptionsMenuArgs { anchor, provider, name, active, last } = args;
        let anchor_click = anchor.clone();
        dots.menu_button(anchor, move |s: &mut H, tx: &mut Tx| {
            let Some((cid, clabel, cidentity)) = active.clone() else { return };
            let menu = build_options_popup_menu(cidentity.as_deref());
            let target = AccountOptionTarget { provider: provider.clone(), name: name.clone(), cid, clabel, last, identity: cidentity };
            popup::open(s, menu, anchor_click.clone(), tx, move |s: &mut H, picked, tx| {
                handle_options_pick(s, picked, &target, tx);
            });
        })
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmProvidersOps<'a, H> {
    host: &'a dyn Any,
    _marker: PhantomData<fn() -> H>,
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ProvidersOps for WasmProvidersOps<'_, H> {
    fn wire_view_all(&self, el: El) -> El { el.on_link(|s: &mut H, _: &str, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| open_connect_from_settings(h, None, tx))) }
    fn switcher(&self, p: &Pal) -> Option<El> { split_bridge::servers_switcher(self.host, p) }
    fn wire_console_toggle(&self, el: El) -> El { el.on_press(|s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| toggle_console_providers(h, tx))) }
    fn wire_console_item(&self, el: El, pid: String) -> El { el.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| open_for_provider(h, &pid, tx))) }
    fn wire_disconnect(&self, btn: Button, id: String, name: String) -> Button { btn.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| ask_disconnect_provider(h, &id, &name, tx))) }
    fn wire_connect(&self, btn: Button, id: String) -> Button { btn.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| open_connect_from_settings(h, Some(&id), tx))) }
    fn wire_open_console(&self, btn: Button) -> Button { btn.on_press(|s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| h.open_external(CONSOLE_URL, tx))) }
    fn go_usage(&self, p: &Pal) -> Option<El> { split_bridge::go_usage_trigger(self.host, p) }
    fn wire_rename(&self, input: rune_kit::TextInput) -> rune_kit::TextInput {
        input
            .on_edit_opt(|s: &mut H| split_bridge::rename_field_mut(s))
            .on_submit(|s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| step_accounts_impl(h, Event::Submit, tx)))
            .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| split_bridge::with_settings_host_mut_or(s, false, |h| rename_key(h, ev, tx)))
    }
    fn menu_open(&self, anchor: &str) -> bool { split_bridge::menu_open(self.host, anchor) }
    fn wire_accounts_menu(&self, trigger: El, args: AccountsMenuArgs) -> El {
        let AccountsMenuArgs { anchor, account_list, active_id, has_identity, add_id, provider_name } = args;
        let anchor_click = anchor.clone();
        split_bridge::wire_menu_button(trigger, anchor, Box::new(move |s: &mut dyn Any, tx: &mut Tx| {
            let menu = build_accounts_popup_menu(&account_list, active_id.as_deref(), has_identity);
            let (account_list, active_id, add_id, provider_name) = (account_list.clone(), active_id.clone(), add_id.clone(), provider_name.clone());
            split_bridge::popup_open(s, menu, anchor_click.clone(), tx, Box::new(move |s: &mut dyn Any, picked: Option<&str>, tx: &mut Tx| {
                split_bridge::with_settings_host_mut(s, |h| handle_account_pick(h, picked, &add_id, active_id.as_deref(), &account_list, &provider_name, tx));
            }));
        }))
    }
    fn wire_options_menu(&self, dots: El, args: OptionsMenuArgs) -> El {
        let OptionsMenuArgs { anchor, provider, name, active, last } = args;
        let anchor_click = anchor.clone();
        split_bridge::wire_menu_button(dots, anchor, Box::new(move |s: &mut dyn Any, tx: &mut Tx| {
            let Some((cid, clabel, cidentity)) = active.clone() else { return };
            let menu = build_options_popup_menu(cidentity.as_deref());
            let target = AccountOptionTarget { provider: provider.clone(), name: name.clone(), cid, clabel, last, identity: cidentity };
            split_bridge::popup_open(s, menu, anchor_click.clone(), tx, Box::new(move |s: &mut dyn Any, picked: Option<&str>, tx: &mut Tx| {
                split_bridge::with_settings_host_mut(s, |h| handle_options_pick(h, picked, &target, tx));
            }));
        }))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn view_impl<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    view_inner(s, s, p)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return rune::el() };
    view_inner(s, &WasmProvidersOps::<H> { host, _marker: PhantomData }, p)
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn ProvidersOps, p: &Pal) -> El {
    let integrations = s.integrations(None).unwrap_or_default();
    let integration = |pi: &ProviderRow| integrations.iter().find(|i| i.id == pi.integration.as_deref().unwrap_or(&pi.id)).map(std::sync::Arc::as_ref);
    let provider_rows = s.provider_rows(None);
    let managed = console_group(s);
    let (displayed, popular) = collect_provider_lists(s, &provider_rows, integrations, managed.as_ref());
    let rows: Vec<El> = displayed.iter().map(|pi| match &managed {
        Some(cg) if cg.root_id == pi.id => console_row(s, ops, p, pi, cg, integration(pi)),
        _ => connected_row(s, ops, p, pi, integration(pi)),
    }).collect();
    let popular_rows: Vec<El> = popular.iter().map(|(id, name)| popular_row(ops, p, id, name)).collect();
    let more = ops.wire_view_all(view_all_face(p));
    providers_page_frame(p, ops.switcher(p), rows, popular_rows, more)
}

fn toggle_console_providers(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let pages = s.settings_pages_mut();
    pages.console_expanded = !pages.console_expanded;
}

#[inline(never)]
fn console_toggle_face(p: &Pal, count: usize, expanded: bool) -> El {
    let count_label = opencode_i18n::plural!("settings.providers.console.available", count);
    row().key("settings-provider-console-toggle").role("button").label(count_label.clone()).expanded(expanded)
        .h(28.0).px(4.0).gap(2.0).center_y().radius(4.0).cursor(Cursor::Pointer).focus_default(p).hover_group_focus().hover(p.hover)
        .child(text(count_label).font(NAME_REGULAR).color(p.muted).group_color(p.text))
        .child(opencode_ui::style::turn_icon(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted), if expanded { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl())
}

#[inline(never)]
fn console_item_face(p: &Pal, prov: &ProviderRow) -> El {
    with_prefixed_key("settings-provider-console-item-", &prov.id, |k| row().key(k)).role("button").label(prov.name.clone())
        .w_full().min_h(24.0).px(10.0).gap(2.0).center_y().radius(4.0).cursor(Cursor::Pointer).focus_default(p).hover(p.hover).hover_group_focus()
        .child(text(prov.name.clone()).font(NAME_REGULAR).color(p.text).truncate())
        .child(opencode_ui::style::turn_icon(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon), -std::f32::consts::FRAC_PI_2).mirror_in_rtl().group_opacity(0.0, 1.0))
}

#[inline(never)]
fn console_row_frame(p: &Pal, pi_id: &str, workspace: &str, toggle: Option<El>, trailing: El, items: Option<Vec<El>>) -> El {
    let summary = row().gap(4.0).shrink().min_w(0.0).wrap().center_y()
        .child(row().gap(8.0).shrink().min_w(0.0).center_y().child(text(t!("provider.connect.opencode.name")).font(NAME).color(p.text).truncate()).child(badge(p, workspace)))
        .children(toggle);
    let lead = row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y()
        .child(widgets::provider_mark("opencode", if p.dark { Color::WHITE } else { Color::BLACK }))
        .child(summary);
    let mut header = row().key("settings-provider-console-header").w_full().min_h(48.0).py(10.0).gap(16.0).center_y().child(lead).child(trailing);
    if crate::rows_wrap() {
        header = header.wrap();
    }
    let mut block = with_prefixed_key("settings-provider-", pi_id, |k| col().key(k)).w_full().child(header);
    if let Some(items) = items {
        let list = col().key("settings-provider-console-list").w_full().gap(2.0).pb(10.0)
            .child(el().w_full().h(0.5).mb(6.0).fill(p.border)).children(items);
        block = block.child(list);
    }
    block
}

/// Connected OpenCode Console workspace row (`providers.tsx:551-612`, `settings.css:1079-1200`):
/// `OpenCode` + workspace badge, expandable provider list where clicking any provider jumps to
/// Settings › Models, expands its section, and scrolls/focuses it.
#[inline(never)]
fn console_row(
    s: &dyn SettingsHost, ops: &dyn ProvidersOps, p: &Pal, pi: &ProviderRow, cg: &ConsoleGroup, integration: Option<&Integration>,
) -> El {
    let expanded = s.settings_pages().console_expanded;
    let display = t!("provider.connect.opencode.name");
    let toggle = (cg.providers.len() > 1).then(|| ops.wire_console_toggle(console_toggle_face(p, cg.providers.len(), expanded)));
    let accounts = integration.map(Integration::accounts).unwrap_or_default();
    let id = pi.integration.clone().unwrap_or_else(|| pi.id.clone());
    let actions = if !accounts.is_empty() {
        account_trailing(s, ops, p, &pi.id, &id, display, integration)
    } else {
        ops.wire_disconnect(button(t!("common.disconnect"), ButtonVariant::GhostMuted), id, display.to_owned()).build(&kit(p))
    };
    let trailing = row().gap(4.0).center_y().child(open_console_button(ops, p, &pi.id)).child(actions);
    let items = expanded.then(|| {
        cg.providers.iter().map(|prov| ops.wire_console_item(console_item_face(p, prov), prov.id.clone())).collect()
    });
    console_row_frame(p, &pi.id, &cg.workspace, toggle, trailing, items)
}

#[inline(never)]
fn open_console_button(ops: &dyn ProvidersOps, p: &Pal, id: &str) -> El {
    let label = t!("provider.connect.console.key.console");
    let btn = ops.wire_open_console(button(label, ButtonVariant::GhostMuted).label_with(move |font, ink| {
        row().gap(4.0).center_y().child(text(label).font(font).color(ink)).child(icon(&ic::ARROW_UP_RIGHT, 14.0).color(ink))
    })).build(&kit(p));
    with_prefixed_key("settings-provider-open-console-", id, |k| btn.key(k))
}

#[inline(never)]
fn account_trailing(s: &dyn SettingsHost, ops: &dyn ProvidersOps, p: &Pal, provider: &str, id: &str, name: &str, integration: Option<&Integration>) -> El {
    let accounts = integration.map(Integration::accounts).unwrap_or_default();
    let mut e = row().gap(0.0).center_y();
    // An account made with the provider's own method doesn't stand in for its identity's sign-in.
    let status = accounts.first().and_then(|a| a.status.as_ref()).or_else(|| integration.and_then(|i| i.status.as_deref()));
    if let Some(status) = status {
        e = e.child(sign_in_button(ops, p, id, status));
    }
    e.child(account_menu(s, ops, p, provider, id, name, integration))
}

/// "Needs sign-in", which opens the provider's connect step.
#[inline(never)]
fn sign_in_button(ops: &dyn ProvidersOps, p: &Pal, id: &str, status: &ConnectionStatus) -> El {
    let warning = p.warning;
    let btn = ops
        .wire_connect(
            button(t!("dialog.provider.needsSignIn"), ButtonVariant::GhostMuted)
                .label_with(move |font, _| text(t!("dialog.provider.needsSignIn")).font(font).color(warning)),
            id.to_owned(),
        )
        .build(&kit(p))
        .key("settings-provider-sign-in");
    if status.message.is_empty() {
        return btn;
    }
    btn.help(status.message.clone()).help_above()
}

#[inline(never)]
fn connected_row_frame(p: &Pal, pi: &ProviderRow, integration: Option<&Integration>, go_usage: Option<El>, trailing: Option<El>, env_hint: bool) -> El {
    let lead = row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y()
        .child(widgets::provider_mark(&pi.id, if p.dark { Color::WHITE } else { Color::BLACK }))
        .child(
            row().gap(8.0).shrink().min_w(0.0).center_y()
                .child(text(pi.name.clone()).font(NAME).color(p.text).truncate().help_when_truncated(pi.name.clone()).help_above())
                .child(badge(p, source(integration))),
        );
    let trailing = trailing.or_else(|| env_hint.then(|| {
        text(t!("settings.providers.connected.environmentDescription"))
            .key("settings-provider-env-hint").font(NAME_REGULAR).color(p.muted).pr(12.0).group_opacity(0.0, 1.0)
    }));
    with_prefixed_key("settings-provider-", &pi.id, |k| row().key(k)).w_full().min_h(48.0).py(10.0).gap(16.0).center_y()
        .hover_group_focus().child(lead).children(go_usage).children(trailing)
}

#[inline(never)]
fn connected_row(s: &dyn SettingsHost, ops: &dyn ProvidersOps, p: &Pal, pi: &ProviderRow, integration: Option<&Integration>) -> El {
    let accounts = integration.map(Integration::accounts).unwrap_or_default();
    let can_disconnect = integration.is_some_and(|i| i.connections.iter().any(|c| c.credential));
    let env_connected = integration.is_some_and(|i| i.connections.iter().any(|c| !c.credential));
    let id = pi.integration.clone().unwrap_or_else(|| pi.id.clone());
    let trailing = if !accounts.is_empty() {
        Some(account_trailing(s, ops, p, &pi.id, &id, &pi.name, integration))
    } else if let Some(status) = integration.and_then(|i| i.status.as_deref()) {
        // A sign-in nobody has made yet, such as a company identity's, has no account to carry it.
        Some(sign_in_button(ops, p, &id, status))
    } else if can_disconnect {
        Some(ops.wire_disconnect(button(t!("common.disconnect"), ButtonVariant::GhostMuted), id, pi.name.clone()).build(&kit(p)))
    } else {
        None
    };
    let trailing = if matches!(pi.id.as_str(), "opencode" | "opencode-go") {
        Some(row().gap(4.0).center_y().child(open_console_button(ops, p, &pi.id)).children(trailing))
    } else {
        trailing
    };
    let go_usage = (pi.id == "opencode-go").then(|| ops.go_usage(p)).flatten();
    connected_row_frame(p, pi, integration, go_usage, trailing, env_connected)
}

#[inline(never)]
fn popular_row_frame(p: &Pal, id: &str, name: &str, connect_btn: El) -> El {
    let mut main = row().gap(8.0).center_y().child(text(name.to_owned()).font(NAME).color(p.text));
    if id == "opencode" || id == "opencode-go" {
        main = main.child(badge(p, t!("dialog.provider.tag.recommended")));
    }
    let copy = col().grow(1.0).shrink().min_w(0.0).gap(6.0).child(main).children(note(id).map(|n| text(n).font(BODY).color(p.muted).wrap()));
    let mark_ink = if id == "opencode" { if p.dark { Color::WHITE } else { Color::BLACK } } else { p.icon };
    with_prefixed_key("settings-popular-", id, |k| row().key(k)).w_full().py(16.0).gap(16.0).center_y()
        .child(row().grow(1.0).shrink().min_w(0.0).gap(8.0).child(widgets::provider_mark(id, mark_ink)).child(copy))
        .child(connect_btn)
}

#[inline(never)]
fn popular_row(ops: &dyn ProvidersOps, p: &Pal, id: &str, name: &str) -> El {
    let btn = ops.wire_connect(button(t!("common.connect"), ButtonVariant::Neutral).icon(&ic::PLUS), id.to_owned()).build(&kit(p));
    let btn = with_prefixed_key("settings-connect-", id, |k| btn.key(k));
    popular_row_frame(p, id, name, btn)
}

#[inline(never)]
fn account_menu(s: &dyn SettingsHost, ops: &dyn ProvidersOps, p: &Pal, provider: &str, id: &str, name: &str, integration: Option<&Integration>) -> El {
    let accounts = integration.map(Integration::accounts).unwrap_or_default();
    let has_identity = integration.and_then(Integration::identity_account).is_some();
    let active = accounts.first().map(|a| (a.id.clone(), a.label.clone(), a.identity.clone()));
    if let (Accounts::Renaming { provider: row, credential, field }, Some((active_id, ..))) = (&s.settings_pages().accounts, &active)
        && row == provider
        && credential == active_id
    {
        let input = rune_kit::TextInput::new(field)
            .label(t!("settings.providers.account.name"))
            .width(Some(240.0))
            .spellcheck(s.settings().spellcheck)
            .dir(rune::Direction::Auto)
            .selection_style(p.field_selection);
        return ops.wire_rename(input).build(&kit(p));
    }
    let label = active.as_ref().map(|a| a.1.clone()).unwrap_or_default();
    let accounts_anchor = format!("settings-provider-accounts-{provider}");
    let options_anchor = format!("settings-provider-options-{provider}");
    let accounts_open = ops.menu_open(&accounts_anchor);
    let options_open = ops.menu_open(&options_anchor);
    let active_id = active.as_ref().map(|a| a.0.clone());
    let account_list = sorted_account_list(integration);
    let trigger_face = accounts_trigger_face(p, &accounts_anchor, label, accounts_open);
    let trigger = ops.wire_accounts_menu(
        trigger_face,
        AccountsMenuArgs { anchor: accounts_anchor, account_list, active_id, has_identity, add_id: id.to_owned(), provider_name: name.to_owned() },
    );
    let options_label = t!("dialog.provider.accounts.options", account = active.as_ref().map(|a| a.1.as_str()).unwrap_or_default());
    let dots_face = dots_menu_button_face(p, &options_anchor, options_label, 32.0, options_open);
    let dots = ops.wire_options_menu(
        dots_face,
        OptionsMenuArgs { anchor: options_anchor, provider: provider.to_owned(), name: name.to_owned(), active, last: accounts.len() == 1 },
    );
    row().key("settings-provider-account-actions").gap(0.0).center_y().child(trigger).child(dots)
}

#[inline(never)]
fn sorted_account_list(integration: Option<&Integration>) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = integration.map(Integration::accounts).unwrap_or_default().iter().map(|a| (a.id.clone(), a.label.clone())).collect();
    list.sort_unstable_by(|a, b| rune::text::compare_names(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
    list
}

#[inline(never)]
fn accounts_trigger_face(p: &Pal, key: &str, label: String, open: bool) -> El {
    button(label.clone(), ButtonVariant::GhostMuted)
        .label_with(move |font, ink| row().gap(6.0).center_y().child(text(label.clone()).font(font).color(ink).truncate()).child(icon(&ic::CHEVRON_DOWN, 16.0).color(ink)))
        .expanded(open)
        .build(&kit(p))
        .key(key)
}

#[inline(never)]
fn build_accounts_popup_menu(account_list: &[(String, String)], active_id: Option<&str>, has_identity: bool) -> Menu {
    let items = account_list.iter().map(|(cid, clabel)| Item::new(format!("acct:{cid}"), clabel.clone()).checked(active_id == Some(cid.as_str())));
    let mut menu = Menu::new(t!("settings.providers.account.group")).align(Align::End).gap(6.0).min_width(220.0)
        .group(t!("settings.providers.account.group")).items(items);
    // An identity has one sign-in, so there is no other account to add.
    if !has_identity {
        menu = menu.separator().item(Item::new("add", t!("settings.providers.account.add")).slot_icon(&ic::PLUS));
    }
    menu
}

#[inline(never)]
fn build_options_popup_menu(cidentity: Option<&str>) -> Menu {
    let mut menu = Menu::new(t!("common.moreOptions")).align(Align::End).gap(6.0);
    // An identity's sign-in is shared, and its label with it.
    if cidentity.is_none_or(str::is_empty) {
        menu = menu.item(Item::new("rename", t!("common.rename")));
    }
    menu.item(Item::new("remove", t!("dialog.provider.accounts.remove")))
}

#[inline(never)]
fn handle_account_pick(s: &mut dyn SettingsHost, picked: Option<&str>, add_id: &str, active_id: Option<&str>, account_list: &[(String, String)], provider_name: &str, tx: &mut Tx) {
    match picked {
        Some("add") => add_account(s, add_id, tx),
        Some(raw) => {
            if let Some(cid) = raw.strip_prefix("acct:")
                && active_id != Some(cid)
                && let Some((_, clabel)) = account_list.iter().find(|(id, _)| id == cid)
            {
                activate_account(s, cid, provider_name, clabel, tx);
            }
        }
        None => {}
    }
}

struct AccountOptionTarget {
    provider: String,
    name: String,
    cid: String,
    clabel: String,
    last: bool,
    identity: Option<String>,
}

#[inline(never)]
fn handle_options_pick(s: &mut dyn SettingsHost, picked: Option<&str>, t: &AccountOptionTarget, tx: &mut Tx) {
    match picked {
        Some("rename") => step_accounts_impl(s, Event::Rename { provider: t.provider.clone(), credential: t.cid.clone(), label: t.clabel.clone() }, tx),
        Some("remove") => step_accounts_impl(
            s,
            Event::Ask(Removal::Account {
                credential: t.cid.clone(),
                provider: t.name.clone(),
                label: t.clabel.clone(),
                last: t.last,
                identity: t.identity.clone(),
            }),
            tx,
        ),
        _ => {}
    }
}

fn require_writable(s: &mut dyn SettingsHost) -> bool {
    if !s.can_write() {
        s.toast_fail(t!("common.requestFailed").into(), t!("rune.jobs.readOnly").into());
        return false;
    }
    true
}

fn disconnect_provider(s: &mut dyn SettingsHost, id: &str, name: &str) {
    if !require_writable(s) {
        return;
    }
    let server = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::DisconnectProvider {
            server,
            id: id.to_owned(),
            name: name.to_owned(),
        },
    });
}

fn activate_account(s: &mut dyn SettingsHost, credential: &str, provider: &str, label: &str, tx: &mut Tx) {
    tx.instant();
    let _ = step_machine(&mut s.settings_pages_mut().accounts, Event::Close);
    if !require_writable(s) {
        return;
    }
    let server = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ActivateAccount {
            server,
            credential: credential.to_owned(),
            provider: provider.to_owned(),
            label: label.to_owned(),
        },
    });
}

fn remove_account(s: &mut dyn SettingsHost, credential: &str, provider: &str, last: bool, tx: &mut Tx) {
    tx.instant();
    let _ = step_machine(&mut s.settings_pages_mut().accounts, Event::Close);
    if !require_writable(s) {
        return;
    }
    let label = s
        .integrations(None)
        .unwrap_or_default()
        .iter()
        .flat_map(|i| i.connections.iter())
        .find(|c| c.id == credential)
        .map(|c| c.label.clone())
        .unwrap_or_default();
    let server = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::RemoveAccount {
            server,
            credential: credential.to_owned(),
            provider: provider.to_owned(),
            label,
            last,
        },
    });
}

fn rename_account(s: &mut dyn SettingsHost, credential: String, label: String) {
    if !require_writable(s) {
        return;
    }
    let server = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::RenameAccount { server, credential, label },
    });
}
