//! Session route: transcript, docks, prompts, and sidebar.

pub mod actions;
pub mod find;
pub mod find_view;
pub mod form;
pub mod grouping;
pub mod history;
pub mod messages;
pub mod navigation;
pub mod permission;
pub mod queued;
pub mod scroll;
pub mod sidebar;
pub mod tools;

use opencode_api::generated::SessionMessageAssistantContentItem;
use opencode_store::Task;
use std::collections::BTreeSet;

use super::RouteView;
use messages::list::TAIL_ROWS;

use crate::prelude::*;

pub struct Session {
    /// Keeps the column's bottom row in step with `quiet-chrome`.
    _quiet: Disposer,
    id: SessionID,
    frame: crate::frame::SessionFrame,
    sidebar: sidebar::Sidebar,
    transcript: messages::list::Transcript,
    scroll: scroll::Controls,
    find: find_view::Find,
    _actions: actions::Actions,
    queued: queued::Queued,
    slot: RefCell<opencode_plugin::SlotMount>,
    composer_top: View,
    composer: crate::composer::Composer,
    permission: permission::Permission,
    form: form::SessionForms,
    location: crate::routes::location_missing::LocationMissing,
    prompt: crate::prompt::editor::Prompt,
    blocked_by_request: Rc<Cell<bool>>,
    /// The grammars of the first page are still to prewarm, once its read settles.
    prewarm: Cell<bool>,
}

impl Session {
    pub fn new(tui: &Tui, id: SessionID) -> Self {
        let app = &tui.app;
        let transcript = messages::list::Transcript::new(tui);
        let scroll = scroll::Controls::new(tui, &transcript);
        let permission = permission::Permission::new(tui, &id);
        let form = form::SessionForms::new(tui, &id);
        let location = crate::routes::location_missing::LocationMissing::new(tui, &id);
        let prompt = crate::prompt::editor::mount(tui, Some(&id));
        let blocked_by_request = Rc::new(Cell::new(false));
        let blocked_by_composer = Rc::new(Cell::new(false));
        let find = find_view::Find::new(tui, &transcript, &scroll, {
            let (prompt_root, textarea) = (prompt.root().clone(), prompt.textarea().clone());
            let (req, comp) = (blocked_by_request.clone(), blocked_by_composer.clone());
            move |tui: &Tui, open: bool| {
                if open {
                    prompt_root.visible(false);
                } else if !req.get() && !comp.get() {
                    prompt_root.visible(true);
                    if tui.dialogs.is_open() {
                        tui.dialogs.refocus(&textarea);
                    } else {
                        tui.app.focus(&textarea);
                    }
                }
            }
        });
        let prompt_available = {
            let (req, comp) = (blocked_by_request.clone(), blocked_by_composer.clone());
            move || !req.get() && !comp.get()
        };
        let actions = actions::Actions::new(tui, &id, &scroll, &find, prompt_available);
        scroll.follow_submits(&prompt);
        let queued = queued::Queued::new(tui, &id, prompt.weak());
        let rest = View::new(app)
            .column()
            .shrink(0.0)
            .child(permission.root())
            .child(form.root())
            .child(location.root())
            .child(find.root())
            .child(prompt.root());
        let composer = crate::composer::Composer::new(tui, &id, {
            let (rest, textarea) = (rest.clone(), prompt.textarea().clone());
            let prompt_root = prompt.root().clone();
            let find_weak = find.weak();
            let comp = blocked_by_composer.clone();
            Rc::new(move |tui: &Tui, open: bool| {
                comp.set(open);
                if open && let Some(find) = find_weak.upgrade() {
                    find.close(tui, false);
                }
                rest.visible(!open);
                if open {
                    if tui.app.focused().is_some_and(|widget| widget.id() == textarea.id()) {
                        tui.app.blur();
                    }
                } else if prompt_root.is_visible() {
                    if tui.dialogs.is_open() {
                        tui.dialogs.refocus(&textarea);
                    } else {
                        tui.app.focus(&textarea);
                    }
                }
            })
        });
        let composer_top = View::new(app).column().shrink(0.0);
        let slot = composer_slot(tui, &composer_top, &id);
        let column = View::new(app)
            .column()
            .grow(1.0)
            .basis(Length::Auto)
            .min_width(0)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            // Quiet, the footer is the last row; nothing draws in the row below it.
            .padding_edge(Edge::Bottom, if tui.settings.experiment("quiet-chrome") { 0 } else { 1 })
            .child(transcript.root())
            .child(queued.root())
            .child(&composer_top)
            .child(composer.root())
            .child(&rest);
        let quiet = tui.settings.subscribe({
            let column = column.clone();
            move |tui| {
                column.padding_edge(Edge::Bottom, if tui.settings.experiment("quiet-chrome") { 0 } else { 1 });
            }
        });
        let frame = crate::frame::SessionFrame::new(tui, &id, &column);
        let sidebar = sidebar::mount(tui, &frame.root(), &id);
        let synced = (tui.data.session_sync(&id, true), tui.data.message_sync(&id));
        missing(tui, &id, synced.0.clone());
        // Once the session is read, the running jobs of its tree, for the composer and the prompt footer.
        let read = id.clone();
        tui.app.spawn(
            synced.0.clone(),
            bind!(tui, |tui, _, session: Result<(), opencode_store::Error>| {
                if session.is_ok() {
                    let root = tui.data.read(|state| SessionID::from(state.root(&read)));
                    drop(tui.data.job_sync(&root));
                }
            }),
        );
        load(tui, synced.1.clone());
        // `restoreScrollPosition` waits for the first sync (`synced`, `rowsSynced`).
        tui.app.spawn(
            async move { futures_util::future::join(synced.0, synced.1).await },
            bind!(scroll.0, |inner, _, (session, messages)| {
                let (Ok(()), Ok(())) = (session, messages) else { return };
                if let Some(tui) = inner.tui.upgrade() {
                    scroll::Controls(inner).restore(&tui);
                }
            }),
        );
        Self {
            id,
            frame,
            sidebar,
            transcript,
            scroll,
            find,
            _actions: actions,
            queued,
            slot: RefCell::new(slot),
            composer_top,
            composer,
            permission,
            form,
            location,
            prompt,
            blocked_by_request,
            prewarm: Cell::new(true),
            _quiet: quiet,
        }
    }
}

impl RouteView for Session {
    fn root(&self) -> View {
        self.frame.root()
    }

    fn sync(&self, tui: &Tui, changes: &Changes) {
        // Reconnect invalidates cached reads because the client can miss events while disconnected.
        if changes.all() {
            form::quiet(tui, tui.data.session_sync(&self.id, true));
            form::quiet(tui, tui.data.message_sync(&self.id));
            form::quiet(tui, tui.data.pending_sync(&self.id));
        }
        if changes.has(&self.id, Touched::INFO) {
            crate::features::location::session(tui, &self.id);
        }
        if self.prewarm.get() && tui.data.read(|state| state.messages_read(&self.id)) {
            self.prewarm.set(false);
            prewarm(tui, &self.id);
        }
        self.transcript.sync(tui, &self.id, changes);
        if self.find.is_open()
            && (changes.has(&self.id, Touched::SHAPE | Touched::CONTENT | Touched::PENDING | Touched::INFO)
                || changes.any(Touched::INFO))
        {
            self.find.sync(tui, changes.any(Touched::INFO));
        }
        let prompting = self.permission.active() || self.form.active() || self.location.active();
        self.permission.sync(tui, changes);
        self.form.sync(tui, changes, self.permission.active());
        self.location.sync(tui);
        let next_blocked = self.permission.active() || self.form.active() || self.location.active();
        self.blocked_by_request.set(next_blocked);
        if next_blocked && self.find.is_open() {
            self.find.close(tui, false);
        }
        // Before the composer follows: a composer that closes as a request shows must not focus the prompt it hides,
        // and one that opens as the last request goes takes the keys from the prompt shown here.
        if next_blocked != prompting {
            self.prompt.root().visible(prompting && !self.find.is_open());
            if prompting && tui.dialogs.is_open() {
                tui.dialogs.refocus(self.prompt.textarea());
            } else if prompting && !self.composer.open() && !self.find.is_open() {
                self.prompt.focus(tui);
            }
        }
        self.composer.sync(tui, self.form.active(), self.permission.active(), !self.frame.session_active());
        let blocked = self.permission.active() || self.form.active() || self.composer.open();
        self.queued.sync(tui, changes, blocked);
        crate::plugins::host::changed(tui, changes, |changed| self.slot.borrow().sync(tui, changed));
        self.prompt.sync(tui, changes);
        self.sidebar.sync(tui, changes);
    }

    fn restyle(&self, tui: &Tui) -> bool {
        self.transcript.restyle(tui);
        self.scroll.restyle(tui);
        self.find.restyle(tui);
        self.queued.restyle(tui);
        // Plugin claims take the theme when they render, so the slot renders them again where they are.
        self.composer_top.clear();
        *self.slot.borrow_mut() = composer_slot(tui, &self.composer_top, &self.id);
        self.composer.restyle(tui);
        self.permission.restyle(tui);
        self.form.restyle();
        self.location.restyle(tui);
        self.prompt.restyle(tui);
        self.frame.restyle(tui);
        self.sidebar.restyle(tui);
        true
    }

    fn focus_target(&self) -> Option<AnyWidget> {
        if self.form.active() {
            return self.form.editor().map(|textarea| textarea.as_any());
        }
        if self.find.is_open()
            && let Some(input) = self.find.input()
        {
            return Some(input.as_any());
        }
        (!self.permission.active() && !self.location.active() && !self.composer.open())
            .then(|| self.prompt.textarea().as_any())
    }
}

fn composer_slot(tui: &Tui, parent: &View, id: &SessionID) -> opencode_plugin::SlotMount {
    crate::plugins::host::slot(
        tui,
        parent,
        opencode_plugin::slot::SESSION_COMPOSER_TOP,
        &opencode_plugin::slot::SlotInput { session_id: Some(id.0.clone()), ..Default::default() },
    )
}

/// Await the initial transcript read and toast its error.
fn load(tui: &Tui, task: Task<()>) {
    tui.app.spawn(
        task,
        opencode_ui::bind!(tui, |tui, _, result| {
            if let Err(error) = result {
                tui.toasts.error(error.tui_message());
            }
        }),
    );
}

/// Once the page lands, compiles the grammars its code fences name on workers before the transcript builds its rows,
/// so the first frame waits for less of each compile. It reads the newest [`TAIL_ROWS`] messages, about what the first
/// rows show, however many more the store holds.
fn prewarm(tui: &Tui, id: &SessionID) {
    let state = tui.data.state();
    let texts = state.messages(id).iter().rev().take(TAIL_ROWS).flat_map(|message| match message {
        SessionMessageInfo::Assistant(assistant) => assistant.content.as_slice(),
        _ => &[],
    });
    let languages: BTreeSet<&str> = texts
        .filter_map(|content| match content {
            SessionMessageAssistantContentItem::Text(text) => Some(text.text.as_str()),
            SessionMessageAssistantContentItem::Reasoning(reasoning) => Some(reasoning.text.as_str()),
            _ => None,
        })
        .flat_map(opencode_ui::grammars::fence_languages)
        .collect();
    opencode_ui::grammars::prewarm(languages);
}

/// Load the session. A missing session closes its tab, or returns home when tabs are off.
fn missing(tui: &Tui, id: &SessionID, task: Task<()>) {
    let id = id.clone();
    tui.app.spawn(
        task,
        opencode_ui::bind!(tui, |tui, _, result| {
            let message = match result {
                Err(error) => {
                    tui.toasts.error(error.tui_message());
                    if matches!(*error, opencode_api::error::Error::Transport(_)) {
                        return;
                    }
                    None
                }
                Ok(()) if tui.data.read(|state| state.session(&id).is_none()) => {
                    Some(format!("Session not found: {}", id.0))
                }
                Ok(()) => return,
            };
            if *tui.route() != (crate::routes::Route::Session { id: id.clone() }) {
                return;
            }
            if let Some(message) = message {
                tui.toasts.error(message);
            }
            if crate::tabs::Tabs::enabled(&tui) {
                crate::tabs::close(&tui, Some(&id.0));
            } else {
                tui.navigate(crate::routes::Route::Home);
            }
        }),
    );
}
