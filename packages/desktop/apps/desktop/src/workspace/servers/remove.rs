//! Remove server's confirmation. Official removes a server from its row menu at once
//! (`packages/app/src/servers/registry/row-menu.tsx`); design asks first here (Victor, #gooey,
//! Dec 10), so the menus' Remove… opens this dialog, and only its Remove takes the server out.

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, danger_surface, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::App;
use crate::palette::{Pal, kit};

pub const OVERLAY_ID: &str = "dialog.server_remove";

#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    Confirming { url: String, label: String },
}

pub enum Event {
    Asked { url: String, label: String },
    Cancelled,
    Confirmed,
}

enum Effect {
    Opened,
    Closed,
    Remove(String),
}

pub(crate) static REMOVE: opencode_kernel::Slot<State> = opencode_kernel::Slot::new();

fn step(state: &mut State, event: Event) -> Vec<Effect> {
    match (std::mem::take(state), event) {
        (State::Closed, Event::Asked { url, label }) => {
            *state = State::Confirming { url, label };
            vec![Effect::Opened]
        }
        (State::Confirming { .. }, Event::Asked { url, label }) => {
            *state = State::Confirming { url, label };
            vec![]
        }
        (State::Confirming { .. }, Event::Cancelled) => vec![Effect::Closed],
        (State::Confirming { url, .. }, Event::Confirmed) => vec![Effect::Closed, Effect::Remove(url)],
        (State::Closed, Event::Cancelled | Event::Confirmed) => vec![],
    }
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let effects = step(s.kernel.slots.get_mut(&REMOVE), event);
    for effect in effects {
        tx.instant();
        match effect {
            Effect::Opened => {
                let return_focus = tx.focused().map(str::to_owned);
                opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
            }
            Effect::Closed => opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID),
            Effect::Remove(url) => {
                super::remove_offering(s, &url);
                super::dialog::sync(s, tx);
            }
        }
    }
}

/// Remove… on a saved server's menu: asks before `url` goes.
pub fn ask(s: &mut App, url: &str, tx: &mut Tx) {
    let Some(label) = super::find_with_health(url, |server, _| server.label()) else { return };
    dispatch(s, Event::Asked { url: url.to_owned(), label }, tx);
}

pub fn cancel(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Cancelled, tx);
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let State::Confirming { label, .. } = s.kernel.slots.get(&REMOVE) else { return vec![] };
    let k = &kit(p);
    let title = t!("rune.server.remove.title", server = label);
    let keep = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| {
            cancel(s, tx);
            tx.animated();
        })
        .build(k)
        .key("server-remove-cancel")
        .autofocus();
    let remove = button(t!("dialog.provider.accounts.remove"), ButtonVariant::Danger)
        .on_press(|s: &mut App, tx: &mut Tx| {
            dispatch(s, Event::Confirmed, tx);
            tx.animated();
        })
        .build(k)
        .key("server-remove-confirm");
    let card = dialog_card(p, DialogKind::Form)
        .key("server-remove-card")
        .role("alertdialog")
        .label(title.clone())
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| {
            cancel(s, tx);
            tx.animated();
        })
        .child(
            col()
                .key("server-remove-header")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text).wrap().w_full())
                .child(text(t!("rune.server.remove.description")).font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(row().key("server-remove-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(keep).child(danger_surface(p, remove)));
    sized_modal("server-remove-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}
