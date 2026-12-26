//! Jump to, revert, copy, or fork from a user message.

use opencode_api::generated::{SessionMessageAssistantContentItem, SessionMessageID, SessionRevertStageInput};
use opencode_tui_ui::dialog::Dialogs;
use opencode_tui_ui::select::Select;

use crate::prelude::*;

pub fn show(tui: &Tui, session: SessionID, message: String) {
    let menu = Rc::new(Menu {
        tui: tui.weak(),
        session,
        message,
        pending_files: Cell::new(false),
        select: RefCell::default(),
    });
    menu.pending_files.set(pending_files(tui, &menu.session));
    let this = menu.clone();
    tui.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Message Actions", this.options());
            props.search_in_title = true;
            props.title_placeholder = Some("Search actions".to_owned());
            let (view, handle) = select::select(cx, props);
            *this.select.borrow_mut() = Some(handle);
            let menu = this.clone();
            cx.on_close(opentui::keymap::Disposer::new(move || {
                menu.select.borrow_mut().take();
            }));
            if let Some(tui) = this.tui.upgrade() {
                cx.on_close(tui.follow(&this, |menu, tui, changes| menu.sync(tui, changes)));
            }
            view
        },
        None,
        DialogOptions::default(),
    );
}

struct Menu {
    tui: Weak<Tui>,
    session: SessionID,
    message: String,
    pending_files: Cell<bool>,
    select: RefCell<Option<Select<&'static str>>>,
}

impl Menu {
    fn options(&self) -> Vec<SelectOption<&'static str>> {
        let action = |run: fn(&Tui, &Dialogs, &SessionID, &str)| {
            let (weak, session, message) = (self.tui.clone(), self.session.clone(), self.message.clone());
            bind!(weak, |tui, dialogs: &Dialogs| run(&tui, dialogs, &session, &message))
        };
        let keep_description = if self.pending_files.get() { "file revert pending" } else { "undo messages only" };
        vec![
            SelectOption::new("Jump to", "message.jump")
                .description("view message in session")
                .on_select(|dialogs| dialogs.clear()),
            SelectOption::new("Revert", "session.revert")
                .description("undo messages and file changes")
                .on_select(action(revert_with_files)),
            SelectOption::new("Revert (keep files)", "session.revert.keep-files")
                .description(keep_description)
                .on_select(action(revert_keep_files)),
            SelectOption::new("Copy", "message.copy").description("message text to clipboard").on_select(action(copy)),
            SelectOption::new("Fork", "session.fork").description("create a new session").on_select(action(fork)),
        ]
    }

    fn sync(&self, tui: &Tui, changes: &Changes) {
        if !changes.has(&self.session, Touched::INFO) {
            return;
        }
        let next = pending_files(tui, &self.session);
        if self.pending_files.replace(next) == next {
            return;
        }
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.set_options(self.options());
        }
    }
}

fn pending_files(tui: &Tui, session: &SessionID) -> bool {
    tui.data.read(|state| {
        state
            .session(session)
            .and_then(|info| info.revert.as_ref())
            .is_some_and(|revert| revert.snapshot.is_some() && revert.files.as_deref().is_some_and(|f| !f.is_empty()))
    })
}

fn revert_with_files(tui: &Tui, dialogs: &Dialogs, session: &SessionID, message: &str) {
    revert(tui, dialogs, session, message, None);
}

fn revert_keep_files(tui: &Tui, dialogs: &Dialogs, session: &SessionID, message: &str) {
    if !pending_files(tui, session) {
        revert(tui, dialogs, session, message, Some(false));
        return;
    }
    dialogs.clear();
    tui.toasts.show(ToastOptions::new(
        Variant::Warning,
        "Replacing the pending revert would restore files. Send a message or run /redo first.",
    ));
}

/// Stages a revert to the message; once it is staged, a user message's text goes back into the composer. The
/// dialog closes at once.
fn revert(tui: &Tui, dialogs: &Dialogs, session: &SessionID, message: &str, files: Option<bool>) {
    let restored = tui.data.read(|state| match state.message(session, message) {
        Some(SessionMessageInfo::User(user)) => Some(crate::routes::session::actions::restored(
            &tui.app,
            crate::routes::session::actions::projected(
                &user.text,
                user.files.as_deref(),
                user.agents.as_deref(),
                user.skills.as_deref(),
            ),
        )),
        _ => None,
    });
    let client = tui.data.client().clone();
    let input = SessionRevertStageInput {
        session_id: session.clone(),
        message_id: SessionMessageID(message.to_owned()),
        files,
    };
    let (weak, session) = (tui.weak(), session.clone());
    tui.app.spawn(
        async move { client.session_revert_stage(&input).await },
        bind!(weak, |tui, _, result| {
            match (result, restored) {
                (Ok(_), Some(prompt)) => crate::routes::session::actions::append_prompt(&tui, &session, prompt, true),
                (Ok(_), None) => {}
                (Err(error), _) => tui
                    .toasts
                    .show(ToastOptions::new(Variant::Error, error.tui_message()).duration(Duration::from_millis(5000))),
            }
        }),
    );
    dialogs.clear();
}

/// Copies a user message's text, a reply's text parts, or another message's `text`; it closes once copied.
fn copy(tui: &Tui, dialogs: &Dialogs, session: &SessionID, message: &str) {
    let Some(text) = tui.data.read(|state| state.message(session, message).map(text)) else { return };
    if crate::features::selection::put(&tui.app, &text) {
        dialogs.clear();
        return;
    }
    tui.toasts.error("Failed to copy to clipboard");
}

/// Forks before a user message at once (`DialogFork` with a `messageID`); other messages do nothing.
fn fork(tui: &Tui, _: &Dialogs, session: &SessionID, message: &str) {
    let user = tui.data.read(|state| matches!(state.message(session, message), Some(SessionMessageInfo::User(_))));
    if user {
        crate::dialogs::fork::show(tui, session.clone(), Some(message.to_owned()), Rc::new(|_, _| {}));
    }
}

fn text(message: &SessionMessageInfo) -> String {
    match message {
        SessionMessageInfo::User(user) => user.text.clone(),
        SessionMessageInfo::Assistant(assistant) => assistant
            .content
            .iter()
            .filter_map(|content| match content {
                SessionMessageAssistantContentItem::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        SessionMessageInfo::Synthetic(message) => message.text.clone(),
        SessionMessageInfo::System(message) => message.text.clone(),
        SessionMessageInfo::Skill(message) => message.text.clone(),
        SessionMessageInfo::Unknown(value) => {
            value.get("text").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned()
        }
        _ => String::new(),
    }
}
