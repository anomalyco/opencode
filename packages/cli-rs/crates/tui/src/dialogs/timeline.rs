//! Browse prompts newest first and jump to the highlighted message.

use std::ops::ControlFlow;

use opencode_api::error::Error;
use opencode_api::generated::MessageListInputType;
use opencode_store::Window;
use opencode_util::time::Zone;

use crate::prelude::*;
use crate::routes::session::history::{self, Pages};

pub type OnMove = Rc<dyn Fn(&Tui, String)>;

const KEY: &str = "timeline";

thread_local! {
    /// The newest listing of prompts: an older one that answers late shows nothing.
    static LISTING: Cell<u64> = const { Cell::new(0) };
}

/// A prompt as `(id, title, created)`; a title is the text on one line.
pub(crate) type Prompt = (String, String, f64);

pub fn show(tui: &Tui, session: SessionID, on_move: OnMove) {
    let weak = tui.weak();
    with_prompts(tui, &session.clone(), move |tui, prompts| {
        let options: Vec<_> = prompts
            .into_iter()
            .rev()
            .map(|(id, title, created)| {
                let (session, on_move) = (session.clone(), on_move.clone());
                SelectOption::new(title, id.clone()).footer(time(created)).on_select(bind!(tui, |tui, _| open(
                    &tui,
                    session.clone(),
                    id.clone(),
                    on_move.clone(),
                    false
                )))
            })
            .collect();
        // The page of a prompt still loading when the Timeline closes moves nothing.
        let (data, closed) = (tui.data.clone(), session.clone());
        let on_close: Box<dyn FnOnce()> = Box::new(move || data.message_window_cancel(&closed));
        tui.dialogs.replace(
            move |cx| {
                let mut props = SelectProps::new("Timeline", options.clone());
                let on_move = on_move.clone();

                props.search_in_title = true;
                props.title_placeholder = Some("Search timeline".to_owned());
                props.on_move = Some(Rc::new(bind!(weak, |tui, option: &SelectOption<String>| on_move(
                    &tui,
                    option.value.clone()
                ))));
                select::select(cx, props).0
            },
            Some(on_close),
            DialogOptions::new(DialogSize::Large).key(KEY),
        );
    });
}

/// Shows the actions of prompt `message` once the store holds it. A prompt outside the loaded messages loads the page
/// that holds it in their place first, and the transcript then jumps to it (`jump`), as moving onto it would have,
/// unless the Timeline closed meanwhile.
fn open(tui: &Tui, session: SessionID, message: String, on_move: OnMove, jump: bool) {
    if !jump && tui.data.read(|state| state.message(&session, &message).is_none()) {
        tui.app.spawn(
            tui.data.message_window(&session, Window::Around(message.clone()), None),
            bind!(tui, |tui, _, result| match result {
                Ok(()) if tui.dialogs.key().as_deref() == Some(KEY) => open(&tui, session, message, on_move, true),
                Ok(()) => {}
                Err(error) => tui.toasts.error(error.tui_message()),
            }),
        );
        return;
    }
    if jump {
        on_move(tui, message.clone());
    }
    crate::dialogs::message::show(tui, session, message);
}

/// Calls `then` with the prompts of `session`, oldest first: at once from the loaded messages when they reach the
/// first one, or once the server has listed the older ones; every one from the server when the loaded messages do
/// not reach the newest.
pub(crate) fn with_prompts(tui: &Tui, session: &SessionID, then: impl FnOnce(&Tui, Vec<Prompt>) + 'static) {
    let (loaded, cursor) = tui.data.read(|state| match history::reaches_tail(state, session) {
        true => {
            let cursor = state.older_messages(session).map(|(cursor, asc)| Some((cursor.to_owned(), asc)));
            (prompts(state.messages(session)), cursor)
        }
        // The prompts in the inbox come after every listed one, as their rows at the tail do.
        false => (prompts(&history::pending_rows(state, session)), Some(None)),
    });
    let listing = LISTING.with(|newest| newest.replace(newest.get() + 1) + 1);
    let Some(cursor) = cursor else { return then(tui, loaded) };
    // Titles only: the pages keep files as `media:` refs instead of their bytes.
    let (client, session) = (tui.data.remote().media().clone(), session.clone());
    let route = Route::Session { id: session.clone() };
    let shown = (tui.dialogs.len(), tui.dialogs.key());
    tui.app.spawn(
        async move { older_prompts(&client, &session, cursor, loaded).await },
        bind!(tui, |tui, _, result| {
            // Not over a dialog opened since, nor once the reader left the session or asked again.
            let current = LISTING.with(Cell::get) == listing
                && *tui.route() == route
                && (tui.dialogs.is_empty() || (tui.dialogs.len(), tui.dialogs.key()) == shown);
            match result {
                Ok(prompts) if current => then(&tui, prompts),
                Err(error) if current => tui.toasts.error(error.tui_message()),
                _ => {}
            }
        }),
    );
}

/// The prompts the server lists before `cursor` (`State::older_messages`), or all of them without one, oldest first,
/// then `loaded`.
pub(crate) async fn older_prompts(
    pages: &impl Pages,
    session: &SessionID,
    cursor: Option<(String, bool)>,
    loaded: Vec<Prompt>,
) -> Result<Vec<Prompt>, Error> {
    let mut older = Vec::new();
    history::older(pages, session, cursor, Some(MessageListInputType::User), |page| {
        older.extend(prompts(&page));
        ControlFlow::<()>::Continue(())
    })
    .await?;
    older.reverse();
    older.extend(loaded);
    Ok(older)
}

/// The user messages, in their order, as [`Prompt`]s.
pub(crate) fn prompts(messages: &[SessionMessageInfo]) -> Vec<Prompt> {
    messages
        .iter()
        .filter_map(|message| match message {
            SessionMessageInfo::User(user) => {
                Some((user.id.0.clone(), user.text.replace('\n', " "), user.time.created))
            }
            _ => None,
        })
        .collect()
}

/// `Locale.time`: `toLocaleTimeString(undefined, { timeStyle: "short" })` in en-US. Bun's ICU puts a plain space
/// before AM/PM.
pub(crate) fn time(created: f64) -> String {
    Zone::Local.at(created as i64).map(|date| date.short_time()).unwrap_or_default()
}
