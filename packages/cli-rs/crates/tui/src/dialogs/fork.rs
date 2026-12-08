//! Fork a session in full or before a selected prompt.

use opencode_api::generated::{SessionForkInput, SessionMessageGetInput, SessionMessageID};
use opencode_ui::dialog::{DIALOG_LIST_INSET, layout_with};
use opencode_ui::motion::Spinner;

use crate::dialogs::timeline::{time, with_prompts};
use crate::prelude::*;
use crate::prompt::draft::Draft;

pub type OnMove = Rc<dyn Fn(&Tui, Option<String>)>;

/// `DialogFork`. With `message`, it forks before that prompt at once, as the message actions do.
pub fn show(tui: &Tui, session: SessionID, message: Option<String>, on_move: OnMove) {
    if let Some(message) = message {
        fork(tui, session, Some(message));
        return;
    }
    let weak = tui.weak();
    with_prompts(tui, &session.clone(), move |tui, prompts| {
        let pick = |message: Option<String>| {
            let session = session.clone();
            bind!(tui, |tui, _: &opencode_ui::dialog::Dialogs| fork(&tui, session.clone(), message.clone()))
        };
        let options: Vec<_> = std::iter::once(SelectOption::new("Full session", None).on_select(pick(None)))
            .chain(prompts.into_iter().rev().map(|(id, title, created)| {
                SelectOption::new(title, Some(id.clone())).footer(time(created)).on_select(pick(Some(id)))
            }))
            .collect();
        tui.dialogs.replace(
            move |cx| {
                let mut props = SelectProps::new("Fork session", options.clone());
                let on_move = on_move.clone();

                props.current = Some(None);
                props.on_move = Some(Rc::new(bind!(weak, |tui, option: &SelectOption<Option<String>>| on_move(
                    &tui,
                    option.value.clone()
                ))));
                select::select(cx, props).0
            },
            None,
            large(),
        );
    });
}

/// Open the fork with the selected prompt ready to edit. A prompt older than the loaded messages comes from the server
/// first; when it can't, the fork fails as one the server refused does.
fn fork(tui: &Tui, session: SessionID, message: Option<String>) {
    pending(tui);
    let loaded =
        message.as_deref().and_then(|message| tui.data.read(|state| state.message(&session, message).cloned()));
    let get = message
        .clone()
        .filter(|_| loaded.is_none())
        .map(|message| SessionMessageGetInput { session_id: session.clone(), message_id: SessionMessageID(message) });
    let client = tui.data.client().clone();
    let input = SessionForkInput { session_id: session, before: message.map(SessionMessageID) };
    tui.app.spawn(
        async move {
            let fetched = match get {
                Some(get) => Some(client.session_message_get(&get).await?),
                None => None,
            };
            client.session_fork(&input).await.map(|info| (info, fetched))
        },
        bind!(tui, |tui, _, result| {
            tui.dialogs.clear();
            let (info, prompt) = match result {
                Ok((info, fetched)) => (info, loaded.or(fetched).as_ref().and_then(|message| prompt(&tui, message))),
                Err(error) => {
                    tui.toasts.show(
                        ToastOptions::new(Variant::Error, error.to_string()).duration(Duration::from_millis(5000)),
                    );
                    return;
                }
            };
            if let Some(prompt) = prompt {
                let id = info.id.clone();
                crate::routes::session::actions::read_back(&tui, prompt, move |tui, prompt| {
                    tui.prompt.drafts.save(Some(&id), Draft { prompt, cursor: u32::MAX });
                });
            }
            let id = info.id.clone();
            tui.data.remember(info);
            tui.navigate(Route::Session { id });
            tui.toasts
                .show(ToastOptions::new(Variant::Success, "Forked session").duration(Duration::from_millis(4000)));
        }),
    );
}

/// The text of `message`, a user message, as the composer restores it.
fn prompt(tui: &Tui, message: &SessionMessageInfo) -> Option<Value> {
    let SessionMessageInfo::User(user) = message else { return None };
    let projected = crate::routes::session::actions::projected(
        &user.text,
        user.files.as_deref(),
        user.agents.as_deref(),
        user.skills.as_deref(),
    );
    Some(crate::routes::session::actions::restored(&tui.app, projected))
}

/// The pending view: the header and a spinner, at the list inset.
fn pending(tui: &Tui) {
    tui.dialogs.replace(
        move |cx| {
            let spinner = Spinner::new(&cx.app).color(cx.theme.text.muted).label("Forking session…");
            layout_with(cx, &header(cx, HeaderProps::new("Fork session")), &spinner, None, DIALOG_LIST_INSET, 1)
        },
        None,
        large(),
    );
}

fn large() -> DialogOptions {
    DialogOptions::new(DialogSize::Large)
}
