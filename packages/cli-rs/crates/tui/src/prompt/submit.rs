//! Submit, queue, and steer prompts. Restore the snapshot on failure only if the user has not started a new draft.

use indexmap::IndexMap;
use opencode_api::client::Client;
use opencode_api::generated::{
    AbsolutePath, AgentID, LocationPublicRef, ModelRef, SessionCommandInput, SessionInboxDelivery, SessionInboxInfo,
    SessionPromptInput, SessionRevertCommitInput, SessionShellInput, SessionSwitchAgentInput, SessionSwitchModelInput,
    SessionSyntheticInput,
};
use opencode_store::Gate;
use opencode_store::{CreateSession, Error, Prompt};

use super::autocomplete::parts;
use super::draft::Draft;
use super::editor::{Inner, Mode};

use crate::prelude::*;

/// What one submit did, so `prompt.submit` leaves open a dialog a slash command opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submitted {
    /// Nothing ran, e.g. an empty prompt or an open completion.
    Ignored,
    /// A prompt, exit, or empty steer was handled.
    Handled,
    /// A built-in slash command ran.
    Slash,
}

impl Submitted {
    pub fn clears_dialogs(self) -> bool {
        matches!(self, Self::Handled)
    }
}

pub fn submit(prompt: &Rc<Inner>, delivery: SessionInboxDelivery) -> Submitted {
    let Some(tui) = prompt.tui.upgrade() else { return Submitted::Ignored };
    // A second Enter while one submit runs must not send the cleared prompt.
    if prompt.submitting.replace(true) {
        return Submitted::Ignored;
    }
    let handled = run(&tui, prompt, delivery);
    prompt.submitting.set(false);
    handled
}

fn run(tui: &Tui, prompt: &Rc<Inner>, delivery: SessionInboxDelivery) -> Submitted {
    // Submit after the staged worktree exists.
    if prompt.staging.creating() {
        return Submitted::Ignored;
    }
    if prompt.autocomplete.get().is_some_and(|complete| complete.visible().is_some()) {
        return Submitted::Ignored;
    }
    let text = prompt.textarea.text();
    let trimmed = text.trim();
    let queue = delivery == SessionInboxDelivery::Queue;
    let mode = prompt.mode.get();
    if trimmed.is_empty() && (prompt.session.is_none() || mode == Mode::Shell || queue) {
        // An empty Enter in a session steers its first queued prompt.
        return match (&prompt.session, queue) {
            (Some(session), false) if steer_first_queued(tui, session) => Submitted::Handled,
            _ => Submitted::Ignored,
        };
    }
    let exit = matches!(trimmed, "exit" | "quit" | ":q");
    let text = super::paste::expanded_text(prompt);
    let slash = builtin_slash(tui, &text);
    if queue && (mode == Mode::Shell || exit || slash.is_some()) {
        warn(tui, "This prompt cannot be queued");
        return Submitted::Ignored;
    }
    if exit {
        tui.keymap.dispatch("app.exit", None);
        return Submitted::Handled;
    }
    if let Some((id, input)) = slash {
        prompt.clear(tui);
        tui.prompt.after_interrupts(tui, prompt.session.as_ref(), move |tui| {
            tui.keymap.dispatch(&id, input.as_deref());
        });
        return Submitted::Slash;
    }
    // Include editor context once, before the prompt.
    let editor = prompt
        .editor_context(tui)
        .filter(|_| tui.prompt.editor.label_state() == super::editor_context::LabelState::Pending);
    if queue && editor.is_some() {
        warn(tui, "Editor context cannot be queued");
        return Submitted::Ignored;
    }

    let Some(catalog) = prompt.catalog.borrow().clone() else {
        // Retry when catalogs load only if the prompt text still matches.
        *prompt.startup.borrow_mut() = Some((prompt.textarea.text(), delivery));
        return Submitted::Handled;
    };
    prompt.startup.take();
    let session = prompt.session_info(tui);
    let Some(selection) = crate::dialogs::model::prompt_selection(tui) else { return Submitted::Ignored };
    let Some(model) = selection.model.clone() else {
        tui.toasts.show(
            ToastOptions::new(Variant::Warning, "Connect an integration to send prompts")
                .duration(std::time::Duration::from_secs(3)),
        );
        if !tui.local.connected() {
            crate::dialogs::integration::show(&tui.local, Some(crate::dialogs::integration::show_models()));
        }
        return Submitted::Ignored;
    };
    let uses_model = prompt.session.is_none() || mode != Mode::Shell;
    // A provider that uses an identity has no models while signed out; the server's answer asks for the sign-in.
    let identity = catalog.providers.iter().any(|provider| {
        provider.id.0 == model.provider_id
            && provider
                .experimental
                .as_ref()
                .and_then(|value| value.identity.as_deref())
                .is_some_and(|identity| !identity.is_empty())
    });
    if uses_model && !identity && !catalog.available(&model) {
        tui.toasts.show(
            ToastOptions::new(
                Variant::Warning,
                format!("{}/{} is not available in this session's location", model.provider_id, model.model_id),
            )
            .title("Model unavailable"),
        );
        return Submitted::Ignored;
    }
    let head = slash_head(&text);
    let command =
        head.as_ref().filter(|(name, _)| catalog.commands.iter().any(|command| command.name == *name)).cloned();

    // Kept files still being read again go once they are read (`await readKeptAttachments`).
    if let Some((_, waiting)) = prompt.kept.borrow_mut().as_mut() {
        *waiting = Some(delivery);
        return Submitted::Handled;
    }
    // Snapshot before starting the request so new typing survives and history records the sent content.
    let mut entry = prompt.snapshot();
    if mode != Mode::Shell {
        let location = prompt.location(tui);
        let known = tui.data.read(|state| state.location(Some(&location)).and_then(|data| data.skill.clone()));
        if let Some(known) = known.filter(|list| !list.is_empty()) {
            let ids: Vec<&str> = known.iter().map(|skill| skill.id.0.as_str()).collect();
            let typed = parts::typed_skill_mentions(&entry, &ids, |slice| {
                opencode_tui_ui::prompt_input::parse::measure(&tui.app, slice)
            });
            if !typed.is_empty()
                && let Some(skills) = entry.as_object_mut().and_then(|object| {
                    object.entry(parts::Kind::Skill.key()).or_insert_with(|| json!([])).as_array_mut()
                })
            {
                skills.extend(typed);
            }
        }
    }
    // Files history or the stash kept as local paths go as the bytes read again, never as this machine's paths.
    let local = tui.startup.args.local;
    let server = super::media::prompt_server(tui.data.client().base_url());
    let (sent, unreadable) = super::media::sendable(&entry, local, tui.rich_media().then_some(server.as_str()));
    if !unreadable.is_empty() {
        let them = if unreadable.len() == 1 { "it" } else { "them" };
        let message = format!("Could not read {} again, so the prompt was sent without {them}", unreadable.join(", "));
        tui.toasts.show(ToastOptions::new(Variant::Warning, message));
    }
    let kept = tui.state_dir().map(|state| super::media::prompt_media_directory(&state));
    let (files, agents, skills) = (
        serde_json::from_value(super::attach::files_for_server(&sent, local, kept.as_deref())).ok(),
        parts::agents(&entry),
        parts::skills(&entry),
    );
    if !trimmed.is_empty() {
        prompt.reset();
        let hook = prompt.on_submit.borrow().clone();
        if let Some(hook) = hook {
            hook(tui);
        }
    }
    // A staged new worktree is created first; then the prompt comes back and submits into it.
    if prompt.session.is_none() {
        let (pending, delivery) = (entry.clone(), delivery.clone());
        let staged = super::r#move::create_staged(tui, prompt, move |tui, prompt, directory| {
            let typed = prompt.textarea.text();
            if !typed.is_empty() {
                // Preserve text typed during worktree creation as the home draft.
                let mut draft = prompt.snapshot();
                draft["text"] = Value::String(typed);
                tui.prompt.drafts.save(None, Draft { prompt: draft, cursor: u32::MAX });
            }
            prompt.restore(pending);
            prompt.textarea.set_cursor_offset(prompt.text_end());
            if directory.is_some() {
                submit(prompt, delivery);
            }
        });
        if staged {
            return Submitted::Handled;
        }
    }
    let agent = selection.agent.id.clone();
    let model = model.model_ref();
    // `--session` with an unknown ID names the first session created here (`takeNewSessionID`).
    let startup_id = prompt.session.is_none().then(|| tui.startup.take_new_session_id()).flatten();
    let (target, creation) = match &prompt.session {
        Some(session) => (session.clone(), None),
        None => {
            let (id, task) = tui.data.session_create(CreateSession {
                id: startup_id.clone(),
                agent: Some(agent.clone()),
                model: Some(model.clone()),
                location: Some(LocationPublicRef {
                    directory: AbsolutePath(
                        prompt.staging.directory().unwrap_or_else(|| prompt.location(tui).directory),
                    ),
                }),
                ..CreateSession::default()
            });
            (id, Some(task))
        }
    };
    let created = creation.is_some();
    // New-session sends wait for creation and the environment upload.
    let environment = created.then(|| tui.startup.args.environment.clone()).flatten();
    let commit = Commit {
        interrupted: tui.prompt.interrupted(&target),
        client: tui.data.client().clone(),
        session: target.clone(),
        environment: environment.clone(),
        switch_agent: session.as_ref().is_some_and(|session| session.agent.as_ref() != Some(&agent)).then_some(agent),
        model,
    };
    if trimmed.is_empty() || mode != Mode::Shell {
        tui.local.track_commit(&target, &commit.model, &selection.agent.id.0);
    }

    if trimmed.is_empty() {
        // A blank Enter commits the selection, then steers the first queued prompt.
        let (owner, weak) = (tui.weak(), prompt.this.clone());
        let entry = entry.clone();
        tui.app.spawn(async move { commit.run().await }, move |_, result| {
            if let Err(error) = result {
                fail(&owner, &weak, "Failed to prepare session", &error, &entry);
            } else if let Some(tui) = weak.upgrade().and_then(|prompt| prompt.tui.upgrade())
                && let Some(session) = weak.upgrade().and_then(|prompt| prompt.session.clone())
            {
                steer_first_queued(&tui, &session);
            }
        });
        return Submitted::Handled;
    }

    tui.prompt.history.append(&tui.app, entry.clone(), server.clone());
    prompt.history.reset();
    let failure = Failure {
        tui: tui.weak(),
        prompt: prompt.this.clone(),
        session: created.then(|| target.clone()),
        startup_id,
        entry,
    };
    match (mode, command) {
        (Mode::Shell, _) => {
            let client = tui.data.client().clone();
            let input = SessionShellInput { session_id: target.clone(), id: None, command: text };
            let interrupted = tui.prompt.interrupted(&target);
            tui.app.spawn(
                async move {
                    interrupted.await;
                    if let Some(creation) = creation {
                        creation.await?;
                    }
                    if let Some(variables) = environment {
                        opencode_store::environment::upload(&client, &input.session_id, variables)
                            .await
                            .map_err(Error::new)?;
                    }
                    client.session_shell(&input).await.map_err(Error::new)
                },
                move |_, result| failure.check("Failed to run shell command", result),
            );
            prompt.set_mode(Mode::Normal);
        }
        (Mode::Normal, Some((name, arguments))) => {
            let input = SessionCommandInput {
                session_id: target.clone(),
                name,
                text: arguments,
                files,
                agents,
                skills,
                delivery: Some(Some(delivery)),
            };
            tui.app.spawn(
                async move {
                    if let Some(creation) = creation {
                        creation.await?;
                    }
                    let client = commit.client.clone();
                    commit.run().await?;
                    client.session_command(&input).await.map_err(Error::new)
                },
                move |_, result| failure.check("Failed to run command", result),
            );
        }
        (Mode::Normal, None) => {
            // The store admits the prompt at once and rolls it back if the server rejects it; it
            // waits for a session being created.
            let input = SessionPromptInput {
                session_id: target.clone(),
                text,
                files,
                agents,
                skills,
                delivery: Some(Some(delivery)),
                ..SessionPromptInput::default()
            };
            let entry = failure.entry.clone();
            // The context is admitted first, hidden (`resume: false`), after the session exists.
            let gate = editor.as_ref().map(|selection| -> Gate {
                let client = tui.data.client().clone();
                let input = SessionSyntheticInput {
                    session_id: target.clone(),
                    text: selection.reminder(),
                    resume: Some(Some(false)),
                    ..SessionSyntheticInput::default()
                };
                let interrupted = tui.prompt.interrupted(&target);
                Box::pin(async move {
                    interrupted.await;
                    if let Some(creation) = creation {
                        creation.await?;
                    }
                    client.session_synthetic(&input).await.map(drop).map_err(Error::new)
                })
            });
            let send = move |tui: &Tui| {
                let task = tui.data.prompt(Prompt {
                    input,
                    gate,
                    prepare: Some(Box::new(move || -> Gate { Box::pin(commit.run()) })),
                });
                tui.app.spawn(task, move |_, result| failure.check("Failed to send prompt", result.map(drop)));
            };
            // A staged revert is committed before the prompt is admitted: the committed event drops every
            // inbox row at or after the boundary, which would include the new prompt.
            if session.as_ref().is_some_and(|info| info.revert.is_some()) {
                let client = tui.data.client().clone();
                let input = SessionRevertCommitInput { session_id: target.clone() };
                // The send follows the TUI, not this composer: leaving the session must not drop it.
                let (owner, weak) = (tui.weak(), prompt.this.clone());
                tui.app.spawn(
                    async move { client.session_revert_commit(&input).await.map_err(Error::new) },
                    move |_, result| {
                        let Some(tui) = owner.upgrade() else { return };
                        match result {
                            Ok(()) => send(&tui),
                            Err(error) => fail(&owner, &weak, "Failed to commit revert", &error, &entry),
                        }
                    },
                );
            } else {
                send(tui);
            }
            if editor.is_some() {
                tui.prompt.editor.mark_sent();
            }
        }
    }
    if created && editor.is_some() {
        tui.prompt.editor.preserve_from_new_session();
    }

    if created {
        prompt.staging.finish(prompt);
        // Navigating replaces this prompt, so it runs after the key that submitted; not once creation failed.
        tui.app.defer(bind!(tui, |tui, _| {
            if tui.data.read(|state| state.session(&target).is_some()) {
                tui.navigate(Route::Session { id: target.clone() });
            }
        }));
    }
    Submitted::Handled
}

/// The selection a submit commits before it sends (`prepareAgent` and `commitModel`).
struct Commit {
    /// The session's pending interrupt requests, answered before anything here is sent.
    interrupted: futures_util::future::BoxFuture<'static, ()>,
    client: Client,
    session: SessionID,
    environment: Option<IndexMap<String, String>>,
    switch_agent: Option<AgentID>,
    model: ModelRef,
}

impl Commit {
    async fn run(self) -> Result<(), Error> {
        self.interrupted.await;
        if let Some(variables) = self.environment {
            opencode_store::environment::upload(&self.client, &self.session, variables).await.map_err(Error::new)?;
        }
        if let Some(agent) = self.switch_agent {
            let input = SessionSwitchAgentInput { session_id: self.session.clone(), agent };
            self.client.session_switch_agent(&input).await.map_err(Error::new)?;
        }
        let input = SessionSwitchModelInput { session_id: self.session, model: self.model };
        self.client.session_switch_model(&input).await.map_err(|error| {
            Error::new(opencode_api::error::Error::Transport(format!("Failed to switch model: {error}")))
        })
    }
}

struct Failure {
    tui: std::rc::Weak<Tui>,
    prompt: std::rc::Weak<Inner>,
    session: Option<SessionID>,
    startup_id: Option<SessionID>,
    entry: Value,
}

impl Failure {
    fn check<T>(self, title: &str, result: Result<T, Error>) {
        let Err(error) = result else { return };
        let Some(session) = self.session else {
            fail(&self.tui, &self.prompt, title, &error, &self.entry);
            return;
        };
        let Some(tui) = self.tui.upgrade() else { return };
        let exists = tui.data.read(|state| state.session(&session).is_some());
        let title = if exists { "Failed to set up session" } else { "Creating a session failed" };
        if let Some(id) = self.startup_id.filter(|_| !exists) {
            tui.startup.restore_new_session_id(id);
        }
        tui.toasts.show(ToastOptions::new(Variant::Error, error.tui_message()).title(title));
        let routed = *tui.route() == (Route::Session { id: session.clone() });
        let active =
            tui.prompt.current.borrow().upgrade().filter(|inner| routed && inner.session.as_ref() == Some(&session));
        let typed = active.as_ref().map(|inner| inner.snapshot()).filter(|prompt| prompt["text"] != "");
        let draft = match typed {
            Some(prompt) => Draft { prompt, cursor: u32::MAX },
            None => tui.prompt.drafts.take(Some(&session)).unwrap_or(Draft { prompt: self.entry, cursor: u32::MAX }),
        };
        tui.prompt.drafts.save(None, draft);
        if let Some(active) = active {
            active.reset();
        }
        if crate::tabs::Tabs::enabled(&tui) {
            crate::tabs::close(&tui, Some(&session.0));
        } else if routed {
            tui.navigate(Route::Home);
        }
    }
}

/// Report submission failure even after unmount; restore the draft only if no new text replaces it.
fn fail(tui: &std::rc::Weak<Tui>, prompt: &std::rc::Weak<Inner>, title: &str, error: &Error, entry: &Value) {
    let Some(tui) = tui.upgrade() else { return };
    tui.toasts.show(ToastOptions::new(Variant::Error, error.tui_message()).title(title));
    let Some(prompt) = prompt.upgrade() else { return };
    if prompt.textarea.text().is_empty() {
        prompt.restore(entry.clone());
        prompt.textarea.set_cursor_offset(prompt.text_end());
    }
}

/// `onEmptySubmit` in a session: steers the first queued prompt, if any.
fn steer_first_queued(tui: &Tui, session: &SessionID) -> bool {
    let queued = tui.data.read(|state| {
        state.pending(session).iter().find_map(|item| match item {
            SessionInboxInfo::User(user) if user.delivery == SessionInboxDelivery::Queue => Some(user.id.clone()),
            _ => None,
        })
    });
    let Some(inbox) = queued else { return false };
    crate::routes::session::queued::mutate(
        tui,
        session,
        crate::routes::session::queued::Action::Steer,
        &inbox.0,
        None,
        |_, _| {},
    );
    true
}

fn builtin_slash(tui: &Tui, text: &str) -> Option<(String, Option<String>)> {
    let (name, arguments) = slash_head(text)?;
    // Commands without arguments run only on an exact `/name`, as when picked from the autocomplete.
    let exact = arguments.trim().is_empty();
    tui.keymap.commands().into_iter().find_map(|command| {
        let slash = command.slash.as_ref().filter(|slash| slash.arguments || exact)?;
        (slash.name == name || slash.aliases.contains(&name))
            .then(|| (command.id.clone(), slash.arguments.then(|| arguments.clone())))
    })
}

/// `parseSlashHead(text, /\s/)`: the name after `/` and the text after the first whitespace.
fn slash_head(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('/')?;
    match rest.find(char::is_whitespace) {
        None => Some((rest.to_owned(), String::new())),
        Some(end) => {
            let separator = rest[end..].chars().next().map_or(1, char::len_utf8);
            Some((rest[..end].to_owned(), rest[end + separator..].to_owned()))
        }
    }
}

fn warn(tui: &Tui, message: &str) {
    tui.toasts.show(ToastOptions::new(Variant::Warning, message));
}
