//! Settings › Worktrees' confirmations (`workspaces.tsx`): `DialogDeleteWorkspace`, which
//! checks the worktree before Delete, and `DialogDeleteWorkspaces` for Delete all and Delete
//! without sessions. Both are Desktop's `<Dialog fit>` over its scrim.

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_kit::path;
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window, sized};
use rune::{Color, Cx, El, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant};
use opencode_ui::palette::{Elevate as _, Pal, kit};

use super::delete::{Event, Phase, Scope};
use super::messages;
use super::runtime::dispatch;
#[cfg(target_arch = "wasm32")]
use super::split_bridge;
use crate::host::SettingsHost;

/// `dialog-title`: 15 on 20 at 530, -0.13 tracking.
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
/// The folder: `font-mono font-medium leading-4` at the description's 13.
const FOLDER: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).mono();

fn cancel_confirm(s: &mut dyn SettingsHost, attempt: u64, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::ConfirmCancelled { attempt });
}

fn retry_inspect(s: &mut dyn SettingsHost, attempt: u64, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::InspectRetried { attempt });
}

fn accept_confirm(s: &mut dyn SettingsHost, attempt: u64, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::ConfirmAccepted { attempt });
}

#[derive(Clone, Copy)]
enum DialogAction {
    Cancel,
    Retry,
    Accept,
}

fn run_dialog_action(s: &mut dyn SettingsHost, action: DialogAction, attempt: u64, tx: &mut Tx) {
    match action {
        DialogAction::Cancel => cancel_confirm(s, attempt, tx),
        DialogAction::Retry => retry_inspect(s, attempt, tx),
        DialogAction::Accept => accept_confirm(s, attempt, tx),
    }
}

struct DialogHooks<'a> {
    wire_button: &'a dyn Fn(Button, DialogAction, u64) -> Button,
    close_button: &'a dyn Fn(u64) -> El,
    wire_modal: &'a dyn Fn(El, u64) -> El,
    window: &'a dyn Fn() -> [f32; 2],
}

/// The confirmation open now, if any.
#[cfg(not(target_arch = "wasm32"))]
pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let wire_button = |btn: Button, action: DialogAction, attempt: u64| {
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_dialog_action(s, action, attempt, tx))
    };
    let close_button = |attempt: u64| {
        crate::dialog_close_button::<H>(p, "worktree-delete-close", move |s: &mut H, tx: &mut Tx| {
            cancel_confirm(s, attempt, tx);
        })
    };
    let wire_modal = |card: El, attempt: u64| {
        card.modal_tx(true, move |s: &mut H, tx: &mut Tx| cancel_confirm(s, attempt, tx))
    };
    let window = || dialog_window(cx, s.zoom());
    dialog_inner(
        s,
        p,
        &DialogHooks { wire_button: &wire_button, close_button: &close_button, wire_modal: &wire_modal, window: &window },
    )
}

#[cfg(target_arch = "wasm32")]
pub(super) fn dialog_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = split_bridge::as_settings_host(host) else { return Vec::new() };
    let wire_button = |btn: Button, action: DialogAction, attempt: u64| {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            split_bridge::with_settings_host_mut(s, |h| run_dialog_action(h, action, attempt, tx));
        })
    };
    let close_button = |attempt: u64| {
        split_bridge::dialog_close_button(p, "worktree-delete-close", Box::new(move |s: &mut dyn SettingsHost, tx: &mut Tx| {
            cancel_confirm(s, attempt, tx);
        }))
    };
    let wire_modal = |card: El, attempt: u64| {
        card.modal_tx(true, move |s: &mut H, tx: &mut Tx| {
            split_bridge::with_settings_host_mut(s, |h| cancel_confirm(h, attempt, tx));
        })
    };
    let window = || dialog_window(cx, s.zoom());
    dialog_inner(
        s,
        p,
        &DialogHooks { wire_button: &wire_button, close_button: &close_button, wire_modal: &wire_modal, window: &window },
    )
}

#[inline(never)]
fn dialog_inner(s: &dyn SettingsHost, p: &Pal, hooks: &DialogHooks<'_>) -> Vec<El> {
    let machine = &s.settings_pages().worktrees.delete;
    let (attempt, title, lines, retry, can_delete, label) = match &machine.phase {
        Phase::ConfirmingMany { attempt, scope, targets, .. } => {
            let n = targets.len();
            let (title, confirmation, warning) = match scope {
                Scope::Unused => (
                    t!("settings.workspaces.deleteWithoutSessions"),
                    opencode_i18n::plural!("settings.workspaces.deleteWithoutSessions.confirm", n),
                    t!("settings.workspaces.deleteWithoutSessions.warning"),
                ),
                _ => (
                    t!("settings.workspaces.deleteAll"),
                    opencode_i18n::plural!("settings.workspaces.deleteAll.confirm", n),
                    t!("settings.workspaces.deleteAll.warning"),
                ),
            };
            let lines = col().gap(8.0).w_full().child(body(p, confirmation)).child(body(p, warning.to_owned()));
            (*attempt, title.to_owned(), lines, false, true, t!("settings.workspaces.delete.button"))
        }
        Phase::ConfirmingOne { attempt, target, .. } => {
            let (checking, failed, can_delete, inspection) = machine.confirm_view();
            let found = if failed { vec![t!("workspace.status.error").to_owned()] } else { inspection.map(messages).unwrap_or_default() };
            let folder = col()
                .gap(4.0)
                .w_full()
                .child(text(if checking { t!("workspace.status.checking") } else { t!("workspace.delete.location") }).font(widgets::BODY).color(p.faint))
                .child(
                    row().w_full().child(
                        col()
                            .shrink()
                            .min_w(0.0)
                            .px(4.0)
                            .py(2.0)
                            .radius(4.0)
                            .fill(p.text.alpha(p.text.a * 0.08))
                            .child(text(target.directory.chars().flat_map(|c| [c, '\u{200b}']).collect::<String>()).label(target.directory.clone()).font(FOLDER).color(p.text).wrap()),
                    ),
                );
            let lines = col()
                .gap(8.0)
                .w_full()
                .child(folder)
                .child(body(p, t!("settings.workspaces.delete.warning").to_owned()))
                .children(found.into_iter().map(|m| body(p, m)));
            let name = path::basename(&target.directory).to_owned();
            (*attempt, t!("workspace.delete.confirm", name = name), lines, failed, can_delete, t!("workspace.delete.button"))
        }
        _ => return Vec::new(),
    };
    let k = &kit(p);
    let cancel = (hooks.wire_button)(
        widgets::button(t!("common.cancel"), ButtonVariant::Neutral),
        DialogAction::Cancel,
        attempt,
    )
    .build(k)
    .key("worktree-delete-cancel")
    .autofocus();
    let again = retry.then(|| {
        (hooks.wire_button)(
            widgets::button(t!("common.retry"), ButtonVariant::Neutral),
            DialogAction::Retry,
            attempt,
        )
        .build(k)
        .key("worktree-delete-retry")
    });
    let delete = opencode_ui::widgets::not_allowed(
        (hooks.wire_button)(
            widgets::button(label, ButtonVariant::Danger).disabled(!can_delete),
            DialogAction::Accept,
            attempt,
        )
        .build(k)
        .key("worktree-delete-confirm"),
        !can_delete,
    );
    let delete = if p.dark && p.theme == 0 && can_delete {
        delete.fill(opencode_ui::palette::flat(Color::WHITE.alpha(0.06), p.layer1))
    } else {
        delete
    };
    let inner = col()
        .w_full()
        .clip_rounded(12.0)
        .child(
            row()
                .key("worktree-delete-header")
                .w_full()
                .padding(16.0)
                .items_start()
                .child(col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(text(title.clone()).font(TITLE).color(p.text).wrap().w_full()).child(lines))
                .child((hooks.close_button)(attempt)),
        )
        .child(row().key("worktree-delete-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).children(again).child(delete));
    let card = (hooks.wire_modal)(
        col()
            .key("worktree-delete-card")
            .role("dialog")
            .label(title)
            .radius(12.0)
            .fill(p.layer1)
            .elevate(p.overlay),
        attempt,
    )
    .child(inner);
    let card = sized(card, DialogSize::Normal, Fit::Content, (hooks.window)());
    widgets::modal("worktree-delete", p, card, None)
}

fn body(p: &Pal, words: String) -> El {
    text(words).font(widgets::BODY).color(p.muted).wrap().w_full()
}
