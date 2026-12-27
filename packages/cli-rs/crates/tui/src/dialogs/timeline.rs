//! Browse prompts newest first and jump to the highlighted message.

use std::ops::ControlFlow;

use opencode_api::error::Error;
use opencode_api::generated::MessageListInputType;
use opencode_store::Window;
use opencode_tui_ui::dialog::{DIALOG_LIST_INSET, DialogCx};
use opencode_tui_ui::select::Select;
use opencode_util::time::Zone;
use opentui::app::TaskHandle;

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

/// The open Timeline: its options, newest first, and the listing of the older prompts while it runs.
struct Timeline {
    options: RefCell<Vec<SelectOption<String>>>,
    loading: Cell<bool>,
    listing: RefCell<Option<TaskHandle>>,
    select: RefCell<Option<Select<String>>>,
    footer: RefCell<Option<Text>>,
}

/// Opens the Timeline at once with the loaded prompts. While the server lists the older ones, the footer, the empty
/// view and the no-match view say so; the list then takes them in, keeping the filter and the selection.
pub fn show(tui: &Tui, session: SessionID, on_move: OnMove) {
    let (loaded, cursor) = loaded_prompts(tui, &session);
    next_listing();
    // Short of the tail, the window's prompts show until the listing from the newest replaces them. A prompt admitted
    // while `End` reads the newest page is in the inbox and loaded both.
    let shown = match cursor {
        Some(None) => tui.data.read(|state| {
            let window = prompts(state.messages(&session));
            let pending = loaded.iter().filter(|(id, ..)| !window.iter().any(|(seen, ..)| seen == id)).cloned();
            window.iter().cloned().chain(pending).collect()
        }),
        _ => loaded.clone(),
    };
    let timeline = Rc::new(Timeline {
        options: RefCell::new(options(tui, &session, &on_move, shown)),
        loading: Cell::new(cursor.is_some()),
        listing: RefCell::default(),
        select: RefCell::default(),
        footer: RefCell::default(),
    });
    if let Some(cursor) = cursor {
        // Titles only: the pages keep files as `media:` refs instead of their bytes.
        let (client, id) = (tui.data.remote().media().clone(), session.clone());
        let (owner, session, on_move) = (timeline.clone(), session.clone(), on_move.clone());
        let route = Route::Session { id: session.clone() };
        let task = tui.app.spawn(
            async move { older_prompts(&client, &id, cursor, loaded).await },
            bind!(tui, |tui, _, result| {
                // A closed Timeline aborts its listing, so this one is still open; once the reader left the session,
                // its listing only stops loading.
                match result {
                    _ if *tui.route() != route => {}
                    Ok(prompts) => *owner.options.borrow_mut() = options(&tui, &session, &on_move, prompts),
                    Err(error) => tui.toasts.error(error.tui_message()),
                }
                owner.loading.set(false);
                owner.refresh();
            }),
        );
        *timeline.listing.borrow_mut() = Some(task);
    }
    // The page of a prompt still loading when the Timeline closes moves nothing, nor does a listing still running.
    let (data, closed, owner) = (tui.data.clone(), session.clone(), timeline.clone());
    let on_close: Box<dyn FnOnce()> = Box::new(move || {
        data.message_window_cancel(&closed);
        if let Some(task) = owner.listing.borrow_mut().take() {
            task.abort();
        }
    });
    let weak = tui.weak();
    tui.dialogs.replace(
        move |cx| {
            let state = Rc::downgrade(&timeline);
            let mut props = SelectProps::dynamic(
                "Timeline",
                Rc::new(bind!(state, |timeline, _: &str| timeline.options.borrow().clone())),
            );
            props.search_in_title = true;
            props.title_placeholder = Some("Search timeline".to_owned());
            props.preserve_selection = true;
            let on_move = on_move.clone();
            props.on_move =
                Some(Rc::new(bind!(weak, |tui, option: &SelectOption<String>| on_move(&tui, option.value.clone()))));
            props.empty_view = Some(status(cx, &timeline, |loading, _| match loading {
                true => "Loading session history…",
                false => "No items available",
            }));
            props.no_match_view = Some(status(cx, &timeline, |loading, empty| match (loading, empty) {
                (false, _) => "No results found",
                (true, true) => "Loading session history…",
                (true, false) => "No matches yet…",
            }));
            let footer = Text::new(&cx.app, "Loading session history…")
                .fg(cx.theme.text.muted)
                .visible(timeline.loading.get() && !timeline.options.borrow().is_empty());
            props.footer = Some(footer.as_any());
            props.collapse_footer = true;
            *timeline.footer.borrow_mut() = Some(footer);
            let (view, select) = select::select(cx, props);
            *timeline.select.borrow_mut() = Some(select);
            view
        },
        Some(on_close),
        DialogOptions::new(DialogSize::Large).key(KEY),
    );
}

impl Timeline {
    /// Shows the options again, with the footer only while older prompts list and some show.
    fn refresh(&self) {
        let options = self.options.borrow().clone();
        if let Some(footer) = &*self.footer.borrow() {
            footer.visible(self.loading.get() && !options.is_empty());
        }
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.set_options(options);
            select.refresh_footer();
        }
    }
}

/// A muted line in the list's place, its text from whether older prompts still list and whether none is loaded.
fn status(cx: &DialogCx, timeline: &Rc<Timeline>, text: fn(bool, bool) -> &'static str) -> Rc<dyn Fn() -> AnyWidget> {
    let (app, muted, state) = (cx.app.clone(), cx.theme.text.muted, Rc::downgrade(timeline));
    Rc::new(move || {
        let (loading, empty) = state
            .upgrade()
            .map_or((false, true), |timeline| (timeline.loading.get(), timeline.options.borrow().is_empty()));
        View::new(&app).padding_x(DIALOG_LIST_INSET).child(&Text::new(&app, text(loading, empty)).fg(muted)).as_any()
    })
}

/// The Timeline's options, newest first, for `prompts`, oldest first.
fn options(tui: &Tui, session: &SessionID, on_move: &OnMove, prompts: Vec<Prompt>) -> Vec<SelectOption<String>> {
    prompts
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
        .collect()
}

/// Shows the actions of prompt `message` once the store holds it. A prompt outside the loaded messages loads the page
/// that holds it in their place first, unless the Timeline closed meanwhile. The transcript jumps to it either way
/// (TS `onSelect` calls `onMove`).
fn open(tui: &Tui, session: SessionID, message: String, on_move: OnMove, jump: bool) {
    if !jump && tui.data.read(|state| state.message(&session, &message).is_none()) {
        tui.app.spawn(
            tui.data.message_window(&session, Window::Around(message.clone()), None),
            bind!(tui, |tui, _, result| match result {
                Ok(_) if tui.dialogs.key().as_deref() == Some(KEY) => open(&tui, session, message, on_move, true),
                Ok(_) => {}
                Err(error) => tui.toasts.error(error.tui_message()),
            }),
        );
        return;
    }
    on_move(tui, message.clone());
    crate::dialogs::message::show(tui, session, message);
}

/// Calls `then` with the prompts of `session`, oldest first: at once from the loaded messages when they reach the
/// first one, or once the server has listed the older ones; every one from the server when the loaded messages do
/// not reach the newest.
pub(crate) fn with_prompts(tui: &Tui, session: &SessionID, then: impl FnOnce(&Tui, Vec<Prompt>) + 'static) {
    let (loaded, cursor) = loaded_prompts(tui, session);
    let listing = next_listing();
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

/// The loaded prompts of `session`, oldest first, and the cursor [`older_prompts`] lists the others from: none when
/// they reach the first one, `Some(None)` (every prompt) when the loaded messages do not reach the newest.
fn loaded_prompts(tui: &Tui, session: &SessionID) -> (Vec<Prompt>, Option<Option<(String, bool)>>) {
    tui.data.read(|state| match history::reaches_tail(state, session) {
        true => {
            let cursor = state.older_messages(session).map(|(cursor, asc)| Some((cursor.to_owned(), asc)));
            (prompts(state.messages(session)), cursor)
        }
        // The prompts in the inbox come after every listed one, as their rows at the tail do.
        false => (prompts(&history::pending_rows(state, session)), Some(None)),
    })
}

/// Starts a listing of prompts, so the one before it, answering late, shows nothing.
fn next_listing() -> u64 {
    LISTING.with(|newest| newest.replace(newest.get() + 1) + 1)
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
