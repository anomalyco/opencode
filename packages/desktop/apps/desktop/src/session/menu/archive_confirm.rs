//! Confirm before archiving (`opencode#70365`): with Settings › Confirm before archiving on, an
//! archive started by hand (its shortcut, a session or tab menu, a sidebar row's button or the
//! sidebar's multi-selection) waits for Archive or Cancel. Auto-archive and ⇧⌘Z's redo archive at
//! once, and the Undo toast stays as it is.

use opencode_i18n::{plural, t};
use opencode_kernel::{AppOverlays as _, Slot};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::kit;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::machine::Effects;
use rune::{Cx, El, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::App;

pub(crate) const OVERLAY_ID: &str = "dialog.session_archive";

pub(crate) static ARCHIVE_CONFIRM: Slot<Confirm> = Slot::new();

/// What an archive started by hand takes.
#[derive(Debug)]
pub(crate) enum Request {
    /// One session on its server; `row` is its New navigation row, which hands the selection on
    /// first when it's the selected one.
    Session { server: ServerKey, id: String, row: Option<String> },
    /// The sessions behind these tabs (a sidebar section's selected tabs).
    Tabs(Vec<String>),
    /// The sidebar's multi-selection.
    Selection,
}

/// The confirmation.
#[derive(Debug, Default)]
pub(crate) enum Confirm {
    #[default]
    Closed,
    Asking { request: Request, count: usize },
}

pub(crate) enum Event {
    Ask { request: Request, count: usize },
    /// Cancel, Escape or a press outside.
    Cancel,
    Archive,
}

pub(crate) enum Effect {
    Opened,
    Closed,
    Run(Request),
}

pub(crate) fn step(confirm: &mut Confirm, event: Event) -> Effects<Effect> {
    match (std::mem::take(confirm), event) {
        (Confirm::Closed, Event::Ask { request, count }) => {
            *confirm = Confirm::Asking { request, count };
            Effects::one(Effect::Opened)
        }
        (Confirm::Asking { .. }, Event::Cancel) => Effects::one(Effect::Closed),
        (Confirm::Asking { request, .. }, Event::Archive) => Effects::two(Effect::Closed, Effect::Run(request)),
        (state, _) => {
            *confirm = state;
            Effects::none()
        }
    }
}

/// Archives what `request` takes, asking first when Settings › Confirm before archiving is on.
pub(crate) fn ask(s: &mut App, request: Request, tx: &mut Tx) {
    if !s.settings.confirm_archive {
        run(s, request, tx);
        return;
    }
    let count = match &request {
        Request::Session { .. } => 1,
        Request::Tabs(uids) => crate::tabs::sections::session_count(s, uids),
        Request::Selection => crate::view::sidebar::selection::summary(s).archivable.len(),
    };
    if count > 0 {
        dispatch(s, Event::Ask { request, count }, tx);
    }
}

/// Cancel, Escape or a press outside the confirmation.
pub(crate) fn cancel(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Cancel, tx);
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let effects = step(s.kernel.slots.get_mut(&ARCHIVE_CONFIRM), event);
    for effect in effects {
        match effect {
            Effect::Opened => {
                tx.instant();
                s.on_overlay_opened(OVERLAY_ID, None);
            }
            Effect::Closed => {
                tx.animated();
                s.on_overlay_closed(OVERLAY_ID);
            }
            Effect::Run(request) => run(s, request, tx),
        }
    }
}

/// Archives at once: the setting is off, or Archive was pressed.
fn run(s: &mut App, request: Request, tx: &mut Tx) {
    match request {
        Request::Session { server, id, row } => {
            if let Some(uid) = row {
                crate::shell::navigation::archive::select_next_if_current(s, &uid, tx);
            }
            crate::servers::runtime::with_server(s, &server, |s| App::archive_session(s, &id, tx));
        }
        Request::Tabs(uids) => crate::tabs::sections::archive_now(s, &uids, tx),
        Request::Selection => crate::view::sidebar::selection::archive_selected_now(s, tx),
    }
}

/// The confirmation, laid out as Delete's (`<Dialog fit>`): the title over its description,
/// then Cancel, focused as it opens, beside Archive.
pub(crate) fn dialog(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let Confirm::Asking { count, .. } = s.kernel.slots.get(&ARCHIVE_CONFIRM) else {
        return vec![];
    };
    let count = *count;
    let p = &crate::palette::pal(s.dark(cx));
    let k = &kit(p);
    let title = plural!("rune.session.archiveConfirm.title", count);
    let cancel_button = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| cancel(s, tx))
        .build(k)
        .key("archive-confirm-cancel")
        .autofocus();
    let archive = button(t!("common.archive"), ButtonVariant::Contrast)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Archive, tx))
        .build(k)
        .key("archive-confirm-archive");
    let card = dialog_card(p, DialogKind::Form)
        .key("archive-confirm-card")
        .role("dialog")
        .label(title.clone())
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| cancel(s, tx))
        .child(
            col()
                .key("archive-confirm-header")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(
                    text(plural!("rune.session.archiveConfirm.description", count))
                        .font(BODY)
                        .color(p.muted)
                        .wrap()
                        .w_full(),
                ),
        )
        .child(row().key("archive-confirm-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel_button).child(archive));
    sized_modal("archive-confirm", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}