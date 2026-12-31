//! A connected integration's accounts step (`AccountsView`): pick the active account, rename or
//! remove one from its options menu, or add another.

use std::time::Duration;

use opencode_kit::integration::{Connection, Integration};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use rune::{
    Align, Color, El, EscapeBand, Key, KeyEvent, Side, TextEdit, Tx, col, el, icon, row, spacer,
    text,
};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use super::{account_options_key, open_url, provider_id};
#[cfg(not(target_arch = "wasm32"))]
use crate::catalog;
use crate::dialog::{AccountAction, Event, Step};
#[cfg(not(target_arch = "wasm32"))]
use crate::run;
use crate::ui::{self, BODY};
use crate::{AccountMenu, ConnectHost, ConnectJob, ConnectRequest};

const MENU_KEYS: [&str; 2] = ["account-rename", "account-remove"];

#[cfg(not(target_arch = "wasm32"))]
fn emit(host: &mut dyn ConnectHost, event: Event, tx: &mut Tx) { crate::connect_event(host, event, tx); }
#[cfg(target_arch = "wasm32")]
fn emit(host: &mut dyn ConnectHost, event: Event, tx: &mut Tx) { crate::accounts_split::connect_event(host, event, tx); }

#[cfg(not(target_arch = "wasm32"))]
fn integration_of<'a>(host: &'a dyn ConnectHost, id: &str) -> Option<&'a Integration> { catalog::dialog_integration_of(host, id) }
#[cfg(target_arch = "wasm32")]
fn integration_of<'a>(host: &'a dyn ConnectHost, id: &str) -> Option<&'a Integration> { crate::accounts_split::dialog_integration_of(host, id) }

#[cfg(not(target_arch = "wasm32"))]
fn read_only_msg() -> String { run::read_only() }
#[cfg(target_arch = "wasm32")]
fn read_only_msg() -> String { crate::accounts_split::read_only() }

fn menu_surface_key(id: &str) -> String {
    format!("account-menu-{id}")
}

/// The account is a company identity's sign-in, shared with other providers and MCP servers.
fn shared_identity(host: &dyn ConnectHost, id: &str) -> bool {
    let pid = provider_id(host);
    integration_of(host, &pid)
        .and_then(|i| i.connections.iter().find(|c| c.id == id))
        .is_some_and(|c| c.identity.as_deref().is_some_and(|name| !name.is_empty()))
}

/// An identity's sign-in is shared, and its label with it.
fn can_rename(host: &dyn ConnectHost, id: &str) -> bool {
    !shared_identity(host, id)
}

fn menu_keys(renamable: bool) -> &'static [&'static str] {
    if renamable {
        &MENU_KEYS
    } else {
        &MENU_KEYS[1..]
    }
}

fn focused_menu_index(tx: &Tx, keys: &[&str]) -> Option<usize> {
    let focused = tx.focused()?;
    keys.iter().position(|&k| k == focused)
}

/// Saves the account's new name (`AccountNameInput`), then leaves the field.
fn rename_account(host: &mut dyn ConnectHost, credential: &str, tx: &mut Tx) {
    let Some((server, dir, label)) = host
        .connect()
        .dialog()
        .map(|o| (o.server.clone(), o.dir.clone(), o.rename.text.trim().to_owned()))
    else {
        return;
    };
    emit(host, Event::RenameClosed, tx);
    if label.is_empty() {
        return;
    }
    if !host.can_write() {
        host.toast_fail(
            opencode_i18n::t!("common.requestFailed").to_owned(),
            read_only_msg(),
        );
        return;
    }
    host.spawn_job_on(
        &server,
        ConnectJob::Server {
            delay: Duration::ZERO,
            request: ConnectRequest::AccountRename {
                dir,
                credential: credential.to_owned(),
                label,
            },
        },
    );
}

fn rename_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape {
        return false;
    }
    emit(host, Event::RenameClosed, tx);
    true
}

/// A connection that needs a fresh sign-in has its own link or signs in again.
fn choose_account(host: &mut dyn ConnectHost, a: &Connection, tx: &mut Tx) {
    tx.instant();
    match &a.status {
        Some(st) if st.url.is_some() => open_url(host, st.url.as_deref().unwrap_or_default(), tx),
        Some(_) => emit(host, Event::AccountAdd, tx),
        None => emit(host, Event::ActivateRequested(a.id.clone()), tx),
    }
}

fn open_menu(host: &mut dyn ConnectHost, id: &str, by_keys: bool, entry: usize, tx: &mut Tx) {
    let keys = menu_keys(can_rename(host, id));
    let entry = entry.min(keys.len() - 1);
    tx.instant();
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.menu = Some(AccountMenu {
            id: id.to_owned(),
            active: by_keys.then_some(entry),
            by_keys,
        });
    }
    if by_keys {
        tx.focus(keys[entry], true);
    } else {
        tx.focus(menu_surface_key(id), false);
    }
}

fn toggle_menu(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    let closing = host
        .connect()
        .dialog()
        .and_then(|o| o.menu.as_ref())
        .is_some_and(|m| m.id == id);
    let by_keys = tx.by_keys();
    if closing {
        close_menu(host, by_keys, tx);
    } else {
        open_menu(host, id, by_keys, 0, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn close_menu(host: &mut dyn ConnectHost, by_keys: bool, tx: &mut Tx) -> bool { super::close_menu(host, by_keys, tx) }
#[cfg(target_arch = "wasm32")]
fn close_menu(host: &mut dyn ConnectHost, by_keys: bool, tx: &mut Tx) -> bool { crate::accounts_split::close_menu(host, by_keys, tx) }

fn trigger_menu_key(host: &mut dyn ConnectHost, id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != Default::default() || !matches!(ev.key, Key::Down | Key::Up) {
        return false;
    }
    if host
        .connect()
        .dialog()
        .and_then(|o| o.menu.as_ref())
        .is_some()
    {
        return menu_key(host, ev, tx);
    }
    let keys = menu_keys(can_rename(host, id));
    let entry = if ev.key == Key::Up { keys.len() - 1 } else { 0 };
    open_menu(host, id, true, entry, tx);
    true
}

fn hover_menu(host: &mut dyn ConnectHost, idx: usize, key: &'static str, tx: &mut Tx) {
    tx.instant();
    if let Some(m) = host
        .connect_mut()
        .dialog_mut()
        .and_then(|o| o.menu.as_mut())
    {
        m.active = Some(idx);
    }
    tx.focus(key, false);
}

fn sync_menu_active(host: &mut dyn ConnectHost, idx: usize, tx: &mut Tx) {
    if let Some(m) = host
        .connect_mut()
        .dialog_mut()
        .and_then(|o| o.menu.as_mut())
        && m.active != Some(idx)
    {
        tx.instant();
        m.active = Some(idx);
    } else {
        tx.live_only();
    }
}

/// Keyboard navigation for an open account options menu (`role="menu"`): Up/Down/Home/End step
/// through Rename and Remove, Enter/Space activates the lit row, and Escape/Tab closes the menu
/// and returns focus to the account's `⋯` trigger button.
pub(crate) fn menu_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(menu) = host.connect().dialog().and_then(|o| o.menu.clone()) else {
        return false;
    };
    let no_mod = ev.mods == Default::default();
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && no_mod;
    match &ev.key {
        Key::Escape => {
            if !tx.key_repeat() {
                close_menu(host, true, tx);
            }
            true
        }
        Key::Tab if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) => {
            if !tx.key_repeat() {
                close_menu(host, true, tx);
            }
            true
        }
        Key::Down | Key::Up | Key::Home | Key::End if no_mod => {
            let keys = menu_keys(can_rename(host, &menu.id));
            let n = keys.len();
            let cur = focused_menu_index(tx, keys).or(menu.active.filter(|&i| i < n));
            let next = match &ev.key {
                Key::Home => 0,
                Key::End => n - 1,
                Key::Down => cur.map_or(0, |i| (i + 1) % n),
                _ => cur.map_or(n - 1, |i| (i + n - 1) % n),
            };
            if let Some(m) = host
                .connect_mut()
                .dialog_mut()
                .and_then(|o| o.menu.as_mut())
            {
                m.active = Some(next);
            }
            tx.instant();
            tx.focus(keys[next], true);
            true
        }
        Key::Enter if no_mod => activate_menu_item(host, &menu, tx),
        _ if is_space => activate_menu_item(host, &menu, tx),
        _ => false,
    }
}

fn activate_menu_item(host: &mut dyn ConnectHost, menu: &AccountMenu, tx: &mut Tx) -> bool {
    if tx.key_repeat() {
        return true;
    }
    let keys = menu_keys(can_rename(host, &menu.id));
    match focused_menu_index(tx, keys)
        .or(menu.active)
        .and_then(|i| keys.get(i).copied())
    {
        Some("account-rename") => start_rename(host, &menu.id, tx),
        Some("account-remove") => remove_from_menu(host, &menu.id, tx),
        _ => {}
    }
    true
}

fn start_rename(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    if !can_rename(host, id) {
        return;
    }
    let pid = provider_id(host);
    let label = integration_of(host, &pid)
        .and_then(|i| {
            i.connections
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.label.clone())
        })
        .unwrap_or_default();
    emit(host, Event::RenameStarted(id.to_owned()), tx);
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.menu = None;
        o.rename = TextEdit::new(&label);
        o.rename.focused = true;
    }
}

/// Removes a plain account at once (design, Victor, Dec 10; official confirms every removal in
/// `packages/app/src/providers/connect/dialog.tsx`). An identity sign-in still asks first: removing
/// it signs out every provider and MCP server that shares it.
fn remove_from_menu(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    let event = if shared_identity(host, id) {
        Event::RemovePrompted(id.to_owned())
    } else {
        Event::RemoveRequested(id.to_owned())
    };
    emit(host, event, tx);
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.menu = None;
    }
}

fn cancel_remove(host: &mut dyn ConnectHost, tx: &mut Tx) {
    emit(host, Event::RemoveCancelled, tx);
}

fn confirm_remove(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    emit(host, Event::RemoveConfirmed(id.to_owned()), tx);
}

fn add_account(host: &mut dyn ConnectHost, tx: &mut Tx) {
    emit(host, Event::AccountAdd, tx);
}

struct AccountHooks<'a> {
    confirm_cancel: &'a dyn Fn() -> El,
    confirm_remove: &'a dyn Fn(String) -> El,
    rename_field: &'a dyn Fn(&TextEdit, bool, String) -> El,
    choose: &'a dyn Fn(El, Connection) -> El,
    options: &'a dyn Fn(El, String) -> El,
    scrim: &'a dyn Fn(El) -> El,
    add: &'a dyn Fn(El) -> El,
    menu_item: &'a dyn Fn(El, usize, &'static str, String, bool) -> El,
    menu_overlay: &'a dyn Fn(El) -> El,
}

#[inline(never)]
fn view_inner(
    s: &dyn ConnectHost,
    p: &Pal,
    can_add: bool,
    identity: Option<&str>,
    hooks: &AccountHooks<'_>,
) -> El {
    let Some(o) = s.connect().dialog() else {
        return col();
    };
    let Some(Step::Accounts { action, .. }) = o.dialog.provider.as_ref().map(|p| &p.step) else {
        return col();
    };
    let id = provider_id(s);
    let busy = matches!(
        action,
        AccountAction::Activating { .. } | AccountAction::Removing { .. }
    );
    let active = match action {
        AccountAction::Activating { account, .. } => Some(account.clone()),
        _ => o
            .dialog
            .provider
            .as_ref()
            .and_then(|p| p.accounts.active.clone()),
    };
    let mut list: Vec<Connection> = integration_of(s, &id)
        .map(|i| i.accounts().into_iter().cloned().collect())
        .unwrap_or_default();
    list.sort_by(|a, b| rune::text::compare_names(&a.label, &b.label).then(a.id.cmp(&b.id)));
    let mut rows = col()
        .key("provider-accounts")
        .role("radiogroup")
        .label_static(opencode_i18n::t!("dialog.provider.accounts.connected"))
        .gap(2.0);
    for a in list {
        if *action == AccountAction::Confirming(a.id.clone()) {
            let prompt = match a.identity.as_deref().filter(|name| !name.is_empty()) {
                Some(identity) => opencode_i18n::t!(
                    "dialog.provider.accounts.signOutIdentity",
                    identity = identity
                ),
                None => {
                    opencode_i18n::t!("dialog.provider.accounts.removeConfirm", account = a.label)
                }
            };
            rows = rows.child(
                row()
                    .min_h(28.0)
                    .pl(28.0)
                    .pr(2.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .child(
                        text(prompt)
                            .role("alert")
                            .font(BODY)
                            .color(p.text)
                            .grow(1.0)
                            .shrink()
                            .truncate(),
                    )
                    // Design (Victor, Dec 10): small buttons, Remove in red text; official pairs
                    // normal-size ghost-muted and neutral (`packages/app/src/providers/connect/dialog.tsx`).
                    .child((hooks.confirm_cancel)())
                    .child((hooks.confirm_remove)(a.id.clone())),
            );
            continue;
        }
        if *action == AccountAction::Renaming(a.id.clone()) {
            let field = (hooks.rename_field)(&o.rename, s.spellcheck(), a.id.clone());
            rows = rows.child(
                row()
                    .key(format!("account-rename-{}", a.id))
                    .w_full()
                    .min_h(28.0)
                    .pl(24.0)
                    .pr(8.0)
                    .center_y()
                    .radius(6.0)
                    .fill(p.hover)
                    .child(field),
            );
            continue;
        }
        let is_active = active.as_deref() == Some(a.id.as_str());
        let label = if a.status.is_some() {
            format!(
                "{}, {}",
                a.label,
                opencode_i18n::t!("dialog.provider.needsSignIn")
            )
        } else {
            a.label.clone()
        };
        let mut line = row()
            .key(format!("account-{}", a.id))
            .role("radio")
            .focus_selected(is_active)
            .checked(is_active)
            .label(label)
            .grow(1.0)
            .shrink()
            .min_h(28.0)
            .pl(6.0)
            .pr(8.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .child(
                el().size(16.0, 16.0)
                    .center()
                    .children(is_active.then(|| icon(&ic::CHECK_SMALL, 14.0).color(p.icon))),
            )
            .child(
                text(a.label.clone())
                    .font(BODY)
                    .color(p.text)
                    .shrink()
                    .truncate(),
            );
        if a.status.is_some() {
            line = line.child(spacer()).child(
                text(opencode_i18n::t!("dialog.provider.needsSignIn"))
                    .font(BODY)
                    .color(p.warning),
            );
        }
        if !busy {
            line = (hooks.choose)(line, a.clone());
        }
        let menu_here = o.menu.as_ref().filter(|m| m.id == a.id);
        let trigger_key = account_options_key(&a.id);
        let mut options = (hooks.options)(
            el().key(trigger_key.clone())
                .role("button")
                .label(opencode_i18n::t!(
                    "dialog.provider.accounts.options",
                    account = a.label
                ))
                .expanded(menu_here.is_some())
                .size(24.0, 24.0)
                .mr(4.0)
                .radius(4.0)
                .center()
                .hover(p.hover)
                .press(p.pressed)
                .child(icon(&ic::OUTLINE_DOTS, 16.0).color(p.icon_muted)),
            a.id.clone(),
        );
        if let Some(menu) = menu_here {
            let scrim = (hooks.scrim)(
                el().key(format!("account-menu-scrim-{}", a.id))
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .focusable(false)
                    .a11y_hidden()
                    .press_on_down(),
            );
            let renamable = a.identity.as_deref().is_none_or(str::is_empty);
            let menu = account_menu(
                p,
                &a.id,
                &a.label,
                renamable,
                menu.active,
                trigger_key,
                hooks,
            );
            options = options
                .portal(opencode_ui::portal::POPOVERS, scrim)
                .portal(opencode_ui::portal::POPOVERS, menu);
        }
        let account_row = row()
            .w_full()
            .min_h(28.0)
            .radius(6.0)
            .center_y()
            .hover(p.hover)
            .child(line)
            .child(options);
        rows = rows.child(account_row);
    }
    let mut list_col = col()
        .key("connect-accounts")
        .w_full()
        .gap(2.0)
        .child(el().h(0.5).mt(4.0).mb(6.0).mx(-6.0).fill(p.border_muted))
        .child(rows);
    if identity.is_none() {
        let add = row()
            .key("provider-account-add")
            .role("button")
            .label_static(opencode_i18n::t!("dialog.provider.accounts.add"))
            .w_full()
            .h(28.0)
            .pl(6.0)
            .pr(8.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .hover(p.hover)
            .press(p.pressed)
            .child(
                el().size(16.0, 16.0)
                    .center()
                    .child(icon(&ic::PLUS, 16.0).color(p.icon_muted)),
            )
            .child(
                text(opencode_i18n::t!("dialog.provider.accounts.add"))
                    .font(BODY)
                    .color(p.muted),
            );
        let add = if can_add {
            (hooks.add)(add)
        } else {
            add.opacity(0.5)
        };
        list_col = list_col.child(add);
    }
    list_col
}

#[inline(never)]
fn account_menu(
    p: &Pal,
    id: &str,
    account_label: &str,
    renamable: bool,
    active: Option<usize>,
    trigger_key: String,
    hooks: &AccountHooks<'_>,
) -> El {
    let item = |idx: usize, key: &'static str, label: &str, is_rename: bool| {
        let lit = active == Some(idx);
        let base = row()
            .key(key.to_owned())
            .role("menuitem")
            .label(label.to_owned())
            .focusable(true)
            .focus_inset(p)
            .w_full()
            .h(28.0)
            .px(8.0)
            .center_y()
            .radius(4.0)
            .fill(if lit {
                p.row_active
            } else {
                Color::TRANSPARENT
            })
            .hover(p.row_active)
            .press(p.pressed)
            .child(text(label.to_owned()).font(BODY).color(p.text));
        (hooks.menu_item)(base, idx, key, id.to_owned(), is_rename)
    };
    let mut overlay = (hooks.menu_overlay)(
        ui::overlay(p, col())
            .key(menu_surface_key(id))
            .role("menu")
            .label(opencode_i18n::t!(
                "dialog.provider.accounts.options",
                account = account_label
            ))
            .focusable(true)
            .tab_index(-1)
            .no_focus_ring()
            .w(160.0)
            .padding(4.0)
            .radius(8.0)
            .fill(p.bg_base)
            .anchored_fit(trigger_key, Side::Bottom, Align::End, 4.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER),
    );
    if renamable {
        overlay = overlay.child(item(
            0,
            MENU_KEYS[0],
            opencode_i18n::t!("common.rename"),
            true,
        ));
    }
    let remove_idx = usize::from(renamable);
    // Only an identity's Remove opens a confirmation, so only its label ends in `…`. It reuses the
    // translated "Remove" so every locale keeps its word.
    let remove_word = opencode_i18n::t!("dialog.provider.accounts.remove");
    let remove_label = if renamable {
        remove_word.to_owned()
    } else {
        format!("{remove_word}…")
    };
    overlay.child(item(remove_idx, MENU_KEYS[1], &remove_label, false))
}

fn on_menu_item_hover(s: &mut dyn ConnectHost, idx: usize, key: &'static str, inside: bool, tx: &mut Tx) {
    if inside { hover_menu(s, idx, key, tx); } else { tx.live_only(); }
}

fn on_menu_item_focus(s: &mut dyn ConnectHost, idx: usize, focused: bool, tx: &mut Tx) {
    if focused { sync_menu_active(s, idx, tx); } else { tx.live_only(); }
}

fn on_menu_item_press(s: &mut dyn ConnectHost, id: &str, is_rename: bool, tx: &mut Tx) {
    if is_rename { start_rename(s, id, tx); } else { remove_from_menu(s, id, tx); }
}

mod account_ops {
    use std::marker::PhantomData;

    use opencode_kit::integration::Connection;
    use rune::{El, PointerPress, Tx};
    use rune_kit::{Button, TextInput};

    use super::{
        add_account, cancel_remove, choose_account, close_menu, confirm_remove, menu_key,
        on_menu_item_focus, on_menu_item_hover, on_menu_item_press, rename_account, rename_key,
        toggle_menu, trigger_menu_key,
    };
    use crate::ConnectHost;

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);
    pub(super) const fn wire<H: ConnectHost + 'static>() -> Wire<H> { Wire(PhantomData) }

    pub(super) trait AccountOps: 'static {
        fn cancel_btn(&self, btn: Button) -> Button;
        fn remove_btn(&self, btn: Button, id: String) -> Button;
        fn rename_input(&self, input: TextInput, credential: String) -> TextInput;
        fn choose(&self, line: El, pick: Connection) -> El;
        fn options(&self, btn: El, id: String) -> El;
        fn scrim(&self, el: El) -> El;
        fn add(&self, btn: El) -> El;
        fn menu_item(&self, base: El, idx: usize, key: &'static str, id: String, is_rename: bool) -> El;
        fn menu_overlay(&self, overlay: El) -> El;
    }

    const _: Option<&dyn AccountOps> = None;

    impl<H: ConnectHost + 'static> AccountOps for Wire<H> {
        fn cancel_btn(&self, btn: Button) -> Button {
            btn.on_press(|s: &mut H, tx: &mut Tx| cancel_remove(s, tx))
        }
        fn remove_btn(&self, btn: Button, id: String) -> Button {
            btn.on_press(move |s: &mut H, tx: &mut Tx| confirm_remove(s, &id, tx))
        }
        fn rename_input(&self, input: TextInput, credential: String) -> TextInput {
            input
                .on_edit_opt(|s: &mut H| s.connect_mut().rename_mut())
                .on_submit(move |s: &mut H, tx: &mut Tx| rename_account(s, &credential, tx))
                .on_key(|s: &mut H, ev, tx| rename_key(s, ev, tx))
        }
        fn choose(&self, line: El, pick: Connection) -> El {
            line.on_press(move |s: &mut H, tx: &mut Tx| choose_account(s, &pick, tx))
        }
        fn options(&self, btn: El, id: String) -> El {
            let key_id = id.clone();
            btn.on_key(move |s: &mut H, ev, tx| trigger_menu_key(s, &key_id, ev, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| toggle_menu(s, &id, tx))
        }
        fn scrim(&self, el: El) -> El {
            el.on_press(|s: &mut H, tx: &mut Tx| { close_menu(s, false, tx); })
                .on_secondary_press(|s: &mut H, _: PointerPress, tx: &mut Tx| { close_menu(s, false, tx); })
        }
        fn add(&self, btn: El) -> El {
            btn.on_press(|s: &mut H, tx: &mut Tx| add_account(s, tx))
        }
        fn menu_item(&self, base: El, idx: usize, key: &'static str, id: String, is_rename: bool) -> El {
            base.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_menu_item_hover(s, idx, key, inside, tx))
                .on_focus_change(move |s: &mut H, focused, tx: &mut Tx| on_menu_item_focus(s, idx, focused, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| on_menu_item_press(s, &id, is_rename, tx))
        }
        fn menu_overlay(&self, overlay: El) -> El {
            overlay
                .on_press(|_: &mut H| {})
                .on_key(|s: &mut H, ev, tx| menu_key(s, ev, tx))
                .on_escape(|s: &mut H, tx: &mut Tx| { close_menu(s, true, tx); })
        }
    }
}

#[allow(deprecated)]
#[inline(never)]
fn view_dispatch(
    s: &dyn ConnectHost,
    p: &Pal,
    can_add: bool,
    identity: Option<&str>,
    ops: &dyn account_ops::AccountOps,
) -> El {
    let confirm_cancel = || {
        ops.cancel_btn(
            ui::button(opencode_i18n::t!("common.cancel"), ButtonVariant::GhostMuted)
                .size(rune_kit::ButtonSize::Small),
        )
        .build(&kit(p))
    };
    let confirm_remove_btn = |confirm: String| {
        ops.remove_btn(
            ui::button(opencode_i18n::t!("dialog.provider.accounts.remove"), ButtonVariant::Danger)
                .size(rune_kit::ButtonSize::Small),
            confirm,
        )
        .build(&kit(p))
    };
    let rename_field = |edit: &TextEdit, spellcheck: bool, credential: String| {
        // `account-name.tsx`'s InlineInput is `dir="auto"`.
        let input = TextInput::new(edit)
            .label(opencode_i18n::t!("settings.providers.account.name"))
            .width(None)
            .plain()
            .spellcheck(spellcheck)
            .dir(rune::Direction::Auto)
            .selection_style(p.field_selection);
        ops.rename_input(input, credential).build(&kit(p))
    };
    let choose = |line, pick| ops.choose(line, pick);
    let options = |btn, id| ops.options(btn, id);
    let scrim = |el| ops.scrim(el);
    let add = |btn| ops.add(btn);
    let menu_item = |base, idx, key, id, is_rename| ops.menu_item(base, idx, key, id, is_rename);
    let menu_overlay = |overlay| ops.menu_overlay(overlay);
    view_inner(
        s, p, can_add, identity,
        &AccountHooks {
            confirm_cancel: &confirm_cancel,
            confirm_remove: &confirm_remove_btn,
            rename_field: &rename_field,
            choose: &choose,
            options: &options,
            scrim: &scrim,
            add: &add,
            menu_item: &menu_item,
            menu_overlay: &menu_overlay,
        },
    )
}

/// The confirmation's small buttons are `button-v2` size small, which only the deprecated `ButtonSize` has.
#[inline]
pub(crate) fn view<H: ConnectHost + 'static>(s: &H, p: &Pal, can_add: bool, identity: Option<&str>) -> El {
    view_dispatch(s, p, can_add, identity, &account_ops::wire::<H>())
}
