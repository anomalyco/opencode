//! Undo and Revert ask whether the files go back too, until Settings (or the dialog's
//! "Remember my choice") says which to do.

use opencode_i18n::t;
use opencode_kit::model::SessionInfo;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, Checkbox, CheckboxColors};

use super::{RewindHost, can_rewind_session, close_message_menu, on_server, rewind_to};

pub const ASK_OVERLAY_ID: &str = "dialog.revert_files";

#[derive(Clone, Default)]
pub enum Ask {
    #[default]
    Closed,
    Open { server: String, session: String, message: String, remember: bool },
}

enum Event {
    Asked { server: String, session: String, message: String },
    RememberToggled,
    Chosen { files: bool },
    Cancelled,
}

enum Effect {
    Opened,
    Closed,
    Remember { files: bool },
    Rewind { server: String, session: String, message: String, files: bool },
}

fn step(state: &mut Ask, event: Event) -> Vec<Effect> {
    match (std::mem::take(state), event) {
        (Ask::Closed, Event::Asked { server, session, message }) => {
            *state = Ask::Open { server, session, message, remember: false };
            vec![Effect::Opened]
        }
        (Ask::Open { remember, .. }, Event::Asked { server, session, message }) => {
            *state = Ask::Open { server, session, message, remember };
            vec![]
        }
        (Ask::Open { server, session, message, remember }, Event::RememberToggled) => {
            *state = Ask::Open { server, session, message, remember: !remember };
            vec![]
        }
        (Ask::Open { server, session, message, remember }, Event::Chosen { files }) => {
            let mut effects = vec![Effect::Closed];
            if remember { effects.push(Effect::Remember { files }); }
            effects.push(Effect::Rewind { server, session, message, files });
            effects
        }
        (Ask::Open { .. }, Event::Cancelled) => vec![Effect::Closed],
        (Ask::Closed, Event::RememberToggled | Event::Chosen { .. } | Event::Cancelled) => vec![],
    }
}

fn dispatch(host: &mut dyn RewindHost, event: Event, tx: &mut Tx) {
    for effect in step(&mut host.rewind_mut().ask, event) {
        match effect {
            Effect::Opened => {
                let return_focus = tx.focused().map(str::to_owned);
                host.on_overlay_opened(ASK_OVERLAY_ID, return_focus);
            }
            Effect::Closed => host.on_overlay_closed(ASK_OVERLAY_ID),
            Effect::Remember { files } => host.remember_revert_files(files),
            Effect::Rewind { server, session, message, files } => {
                tx.animated();
                let _ran = on_server(host, &server, |h| rewind_to(h, &session, &message, files, tx));
            }
        }
    }
}

/// Plain Undo, Revert to here and `/undo`: rewinds as Settings says, or asks first. A prompt the
/// server hasn't taken into history yet has no files to revert, so it's withdrawn without asking.
pub fn request_rewind(host: &mut dyn RewindHost, session: &str, message_id: &str, tx: &mut Tx) {
    close_message_menu(host);
    if !can_rewind_session(host, session) || host.rewind().busy_on(host.rewind_server(), session) { return; }
    let undelivered = host.inbox(session).is_some_and(|i| i.items.iter().any(|x| x.id == message_id))
        || host.is_unpromoted_prompt(session, message_id);
    match host.revert_files_preference() {
        Some(files) => rewind_to(host, session, message_id, files, tx),
        None if undelivered => rewind_to(host, session, message_id, true, tx),
        None => {
            let asked = Event::Asked { server: host.rewind_server().to_owned(), session: session.to_owned(), message: message_id.to_owned() };
            tx.instant();
            dispatch(host, asked, tx);
        }
    }
}

/// Escape, the scrim and Cancel: nothing is rewound.
pub fn cancel_ask(host: &mut dyn RewindHost, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Cancelled, tx);
}

pub fn ask_view<H: RewindHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Ask::Open { session, remember, .. } = &s.rewind().ask else { return vec![] };
    let k = &kit(p);
    // A staged file revert can't be swapped for a keep-files one without restoring files.
    let keep_blocked = s.session(session).is_some_and(SessionInfo::revert_has_files);
    let title = t!("rune.revert.ask.title");
    let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut H, tx: &mut Tx| cancel_ask(s, tx))
        .build(k)
        .key("revert-ask-cancel");
    let keep = button(t!("rune.revert.ask.keep"), ButtonVariant::Neutral)
        .on_press(|s: &mut H, tx: &mut Tx| dispatch(s, Event::Chosen { files: false }, tx))
        .disabled(keep_blocked)
        .build(k)
        .key("revert-ask-keep");
    let revert = button(t!("rune.revert.ask.revert"), ButtonVariant::Contrast)
        .on_press(|s: &mut H, tx: &mut Tx| dispatch(s, Event::Chosen { files: true }, tx))
        .build(k)
        .key("revert-ask-revert");
    let (cancel, keep) = if keep_blocked { (cancel.autofocus(), keep) } else { (cancel, keep.autofocus()) };
    // The kit's weak border all but hides an empty box on the dialog's surface.
    let mut look = (**k).clone();
    look.metrics.checkbox = Some(CheckboxColors { unchecked_border: Some(p.q.border_strong), ..CheckboxColors::kit(&look) });
    let remember_box = Checkbox::new(*remember)
        .label(t!("rune.revert.ask.remember"))
        .description(t!("rune.revert.ask.rememberHint"))
        .on_toggle_tx(|s: &mut H, tx: &mut Tx| dispatch(s, Event::RememberToggled, tx))
        .build(&look);
    let mut body = col()
        .key("revert-ask-body")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(text(title).font(TITLE).color(p.text).wrap().w_full())
        .child(text(t!("rune.revert.ask.description")).key("revert-ask-desc").font(BODY).color(p.muted).wrap().w_full());
    if keep_blocked {
        body = body.child(text(t!("rune.message.revertKeepFilesBlocked")).font(BODY).color(p.muted).wrap().w_full());
    }
    let card = dialog_card(p, DialogKind::Form)
        .key("revert-ask-card")
        .role("alertdialog")
        .label(title)
        .described_by("revert-ask-desc")
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut H, tx: &mut Tx| cancel_ask(s, tx))
        .child(body.child(remember_box))
        .child(row().key("revert-ask-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(keep).child(revert));
    sized_modal("revert-ask-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.zoom()), card)
}
