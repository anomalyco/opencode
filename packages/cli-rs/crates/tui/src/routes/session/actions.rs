//! Session commands are global for palette and slash completion; their keyboard bindings are base-mode only.

use std::io::Write;

use opencode_api::client::Client;
use opencode_api::generated::{
    ExperimentalMediaGetInput, ExperimentalSessionExportInput, ExperimentalSessionWaitInput, FileNotFoundError,
    MediaHash, MessageListInputType, ModelRef, PromptAgentAttachment, PromptFileAttachment, PromptFileSource,
    PromptMention, PromptSkillAttachment, ProviderID, SessionBackgroundInput, SessionInboxCancelInput,
    SessionInboxInfo, SessionInfo, SessionInterruptInput, SessionMessageAssistantContentItem, SessionMessageCompaction,
    SessionMessageID, SessionMessageUser, SessionRevertClearInput, SessionRevertStageInput, SessionUpdateInput,
};
use opencode_tui_ui::keymap::Slash;

use super::find_view::{self, FindInner};
use super::history::{self, Scan};
use super::messages::images::media_hash;
use super::scroll;
use crate::dialogs::{export, fork, rename, timeline};
use crate::prelude::*;
use crate::prompt::draft::Draft;

pub struct Actions(Rc<Inner>);

struct Inner {
    tui: Weak<Tui>,
    session: SessionID,
    scroll: Weak<scroll::Inner>,
    find: Weak<FindInner>,
    layers: RefCell<Vec<Disposer>>,
}

type Run = fn(&Inner, &Tui, Option<&str>);

impl Actions {
    pub fn new(
        tui: &Tui,
        session: &SessionID,
        scroll: &scroll::Controls,
        find: &find_view::Find,
        prompt_available: impl Fn() -> bool + 'static,
    ) -> Self {
        let inner = Rc::new(Inner {
            tui: tui.weak(),
            session: session.clone(),
            scroll: Rc::downgrade(&scroll.0),
            find: find.weak(),
            layers: RefCell::default(),
        });
        inner.register(tui, &inner, prompt_available);
        Self(inner)
    }
}

impl Drop for Actions {
    fn drop(&mut self) {
        // A command may drop the view while the keymap runs it (fork and parent navigate), so the layers go
        // afterwards.
        let layers = std::mem::take(&mut *self.0.layers.borrow_mut());
        if let Some(tui) = self.0.tui.upgrade() {
            tui.app.defer(move |_| drop(layers));
        }
    }
}

impl Inner {
    fn register(&self, tui: &Tui, this: &Rc<Inner>, prompt_available: impl Fn() -> bool + 'static) {
        let command = |id: &str, title: &str, run: Run| {
            TuiCommand::new(
                id,
                bind!(this, |inner, input, _| {
                    let Some(tui) = inner.tui.upgrade() else { return };
                    run(&inner, &tui, input);
                }),
            )
            .title(title)
            .group("Session")
            .bind(Bind::Off)
        };
        let slash = |name: &str, arguments: bool| Slash { arguments, ..Slash::new(name) };
        let routed = |tui: &Tui, session: &SessionID, check: fn(&SessionInfo) -> bool| {
            *tui.route() == (Route::Session { id: session.clone() })
                && tui.data.read(|state| state.session(session).is_some_and(check))
        };
        let reverted = {
            let session = self.session.clone();
            Condition::when(bind!(tui, |tui| routed(&tui, &session, |info| info.revert.is_some())))
        };
        let child = {
            let session = self.session.clone();
            Condition::when(bind!(tui, |tui| routed(&tui, &session, |info| info.parent_id.is_some())))
        };
        let find_enabled = {
            let session = self.session.clone();
            Condition::when(bind!(tui, |tui| {
                matches!(&*tui.route(), Route::Session { id } if *id == session)
                    && tui.settings.experiment("session-find")
                    && prompt_available()
            }))
        };
        let media = {
            let session = self.session.clone();
            Condition::when(bind!(tui, |tui| {
                matches!(&*tui.route(), Route::Session { id } if *id == session)
                    && crate::media::has_media(&tui, &session)
            }))
        };
        let commands = vec![
            command("session.rename", "Rename session", Inner::rename).palette().slash(slash("rename", true)),
            command("session.timeline", "Jump to message", Inner::timeline).palette().slash(slash("timeline", false)),
            command("session.find", "Find in session", Inner::find)
                .palette()
                .enabled(find_enabled)
                .slash(slash("find", false)),
            command("session.fork", "Fork session", Inner::fork).palette().slash(slash("fork", false)),
            command("session.compact", "Compact session", Inner::compact).palette().slash(slash("compact", false)),
            command("session.undo", "Undo previous message", Inner::undo).palette().slash(slash("undo", false)),
            command("session.redo", "Redo", Inner::redo).palette().enabled(reverted).slash(slash("redo", false)),
            command("messages.copy", "Copy last assistant message", Inner::copy_last)
                .palette()
                .slash(slash("copy", false)),
            command("session.copy.id", "Copy session ID", Inner::copy_id).palette(),
            command("session.copy", "Copy session transcript", Inner::copy_transcript).palette(),
            command("session.export", "Export session transcript", Inner::export)
                .palette()
                .slash(slash("export", false)),
            command("session.parent", "Go to parent session", Inner::parent).enabled(child),
            command("session.media.view", "View media", Inner::media).palette().enabled(media),
        ];
        let mut bindings: Vec<String> = commands.iter().filter_map(|command| command.id.clone()).collect();
        bindings.push("session.background".into());
        // The prompt's `session.background` comes first while it is enabled (TS registers the prompt after the route).
        // While the right pane has the input, the key is the pane's (TS's `InteractivityProvider`).
        let interactive = Condition::when(bind!(tui, |tui| crate::frame::session_interactive(&tui)));
        let background =
            command("session.background", "Background blocking tools", Inner::background).enabled(interactive);
        for layer in [
            KeymapLayer::global(commands),
            KeymapLayer::global(vec![background]).priority(-1),
            KeymapLayer::default().bindings(bindings),
        ] {
            match tui.keymap.layer(layer) {
                Ok(disposer) => self.layers.borrow_mut().push(disposer),
                Err(error) => log::error!("session actions keymap layer: {error}"),
            }
        }
    }

    /// The route's `session.background`, for when the prompt's does not run: the session is not running, or a request
    /// or a read-only child replaces the prompt.
    fn background(&self, tui: &Tui, _: Option<&str>) {
        let (client, input) = (tui.data.client().clone(), SessionBackgroundInput { session_id: self.session.clone() });
        tui.app.runtime().spawn(async move {
            if let Err(error) = client.session_background(&input).await {
                log::warn!("background failed: {error}");
            }
        });
        tui.dialogs.clear();
    }

    /// `session.media.view`: the viewer over the session's media, each file once, at the last.
    fn media(&self, tui: &Tui, _: Option<&str>) {
        let Some(tui) = tui.weak().upgrade() else { return };
        tui.dialogs.clear();
        crate::media::open_gallery(&tui, &self.session, None);
    }

    /// `session.rename`: the dialog from the palette or a key; `/rename <title>` renames at once, and a bare
    /// `/rename` asks the server for a new title.
    fn rename(&self, tui: &Tui, input: Option<&str>) {
        let Some(input) = input else {
            let title = tui.data.read(|state| state.session(&self.session).and_then(|info| info.title.clone()));
            rename::show(tui, self.session.clone(), title);
            return;
        };
        let title = input.trim().to_owned();
        let remote = tui.data.remote();
        let session = self.session.clone();
        let generate = title.is_empty();
        tui.request(
            async move {
                let input = SessionUpdateInput {
                    session_id: session.clone(),
                    title: Some(title),
                    ..SessionUpdateInput::default()
                };
                remote.client().session_update(&input).await.map_err(|error| error.to_string())?;
                if generate {
                    let sync = remote.call(move |data| {
                        data.session_invalidate(&session);
                        data.session_sync(&session, false)
                    });
                    sync.await.map_err(|error| error.to_string())?.await.map_err(|error| error.to_string())?;
                }
                Ok::<_, String>(())
            },
            |_, ()| {},
        );
    }

    fn timeline(&self, tui: &Tui, _: Option<&str>) {
        let scroll = self.scroll.clone();
        timeline::show(tui, self.session.clone(), Rc::new(bind!(scroll, |scroll, tui, id| scroll.jump(tui, id))));
    }

    fn find(&self, tui: &Tui, _: Option<&str>) {
        tui.dialogs.clear();
        if let Some(find) = self.find.upgrade() {
            find.open(tui);
        }
    }

    fn fork(&self, tui: &Tui, _: Option<&str>) {
        let scroll = self.scroll.clone();
        fork::show(
            tui,
            self.session.clone(),
            None,
            Rc::new(move |tui, id| {
                if let (Some(scroll), Some(id)) = (scroll.upgrade(), id) {
                    scroll.jump(tui, id);
                }
            }),
        );
    }

    fn compact(&self, tui: &Tui, _: Option<&str>) {
        let model = tui.local.selection().map(|selection| ModelRef {
            id: selection.model.model_id,
            provider_id: ProviderID(selection.model.provider_id),
            variant: selection.variant,
        });
        tui.request(tui.data.compact(&self.session, model), |_, _| {});
        tui.dialogs.clear();
    }

    /// `session.undo`: takes back the last prompt. A prompt still in the inbox is cancelled; a delivered one is
    /// interrupted, waited for, and reverted to. Either way its text goes back into the composer.
    fn undo(&self, tui: &Tui, _: Option<&str>) {
        let scan = tui.data.read(|state| Scan::of(state, &self.session, prompt));
        tui.dialogs.clear();
        let session = self.session.clone();
        let kind = Some(MessageListInputType::User);
        history::answer(tui, &self.session, scan, kind, prompt, move |tui, message| take_back(tui, session, message));
    }

    fn redo(&self, tui: &Tui, _: Option<&str>) {
        let client = tui.data.client().clone();
        let session = self.session.clone();
        let input = SessionRevertClearInput { session_id: session.clone() };
        tui.app.spawn(
            async move { client.session_revert_clear(&input).await },
            bind!(tui, |tui, _, result| {
                if let Err(error) = result {
                    tui.toasts.show(
                        ToastOptions::new(Variant::Error, error.tui_message()).duration(Duration::from_millis(5000)),
                    );
                } else {
                    tui.prompt.drafts.clear_restored(&tui, &session);
                }
                tui.dialogs.clear();
            }),
        );
    }

    /// `messages.copy`: the last reply's text, or the last completed compaction's summary.
    fn copy_last(&self, tui: &Tui, _: Option<&str>) {
        let scan = tui.data.read(|state| Scan::of(state, &self.session, reply));
        tui.dialogs.clear();
        history::answer(tui, &self.session, scan, None, reply, |tui, text| {
            let message = match text {
                None => Err("No assistant messages found"),
                Some(text) if text.is_empty() => Err("No text content found in last assistant message"),
                Some(text) if tui.app.copy_to_clipboard(&text) => Ok("Message copied to clipboard!"),
                Some(_) => Err("Failed to copy to clipboard"),
            };
            toast(tui, message);
        });
    }

    fn copy_id(&self, tui: &Tui, _: Option<&str>) {
        let message = if tui.app.copy_to_clipboard(self.session.as_str()) {
            Ok("Session ID copied to clipboard!")
        } else {
            Err("Failed to copy session ID")
        };
        toast(tui, message);
        tui.dialogs.clear();
    }

    fn copy_transcript(&self, tui: &Tui, _: Option<&str>) {
        if !self.known(tui) {
            return;
        }
        let fetch = transcript(tui, &self.session, None);
        tui.app.spawn(
            async move {
                let transcript = fetch.await.ok()?;
                let format = move || written(|out| markdown(&transcript, true, true, out));
                tokio::task::spawn_blocking(format).await.ok().flatten()
            },
            bind!(tui, |tui, _, result: Option<String>| {
                let copied = result.is_some_and(|text| tui.app.copy_to_clipboard(&text));
                crate::features::release::freed(&tui.app);
                toast(
                    &tui,
                    if copied {
                        Ok("Session transcript copied to clipboard!")
                    } else {
                        Err("Failed to copy session transcript")
                    },
                );
                tui.dialogs.clear();
            }),
        );
    }

    fn export(&self, tui: &Tui, _: Option<&str>) {
        if !self.known(tui) {
            return;
        }
        let session = self.session.clone();
        export::options(
            tui,
            true,
            Rc::new(move |tui, choice| {
                let json = choice.format == export::Format::Json;
                let fetch = transcript(tui, &session, json.then_some(choice.sanitize));
                // Formats on a blocking thread, straight into the file or into one string: a slow disk must not hold up
                // the runtime that reads the event stream.
                let job = async move {
                    let transcript = fetch.await.ok()?;
                    tokio::task::spawn_blocking(move || save(&transcript, choice)).await.ok().flatten()
                };
                tui.app.spawn(
                    job,
                    bind!(tui, |tui, _, result| {
                        let outcome = result.ok_or(()).and_then(|exported| match exported {
                            Exported::Copy(text) => tui.app.copy_to_clipboard(&text).then_some(None).ok_or(()),
                            Exported::Saved(path) => Ok(Some(path)),
                        });
                        crate::features::release::freed(&tui.app);
                        match outcome {
                            Ok(Some(path)) => export::result(&tui, path),
                            Ok(None) => {
                                tui.dialogs.clear();
                                toast(&tui, Ok("Copied to clipboard"));
                            }
                            Err(()) => {
                                toast(&tui, Err("Failed to export session"));
                                tui.dialogs.clear();
                            }
                        }
                    }),
                );
            }),
        );
    }

    fn parent(&self, tui: &Tui, _: Option<&str>) {
        let parent = tui.data.read(|state| state.session(&self.session).and_then(|info| info.parent_id.clone()));
        tui.dialogs.clear();
        if let Some(parent) = parent {
            tui.navigate(Route::Session { id: parent });
        }
    }

    fn known(&self, tui: &Tui) -> bool {
        tui.data.read(|state| state.session(&self.session).is_some())
    }
}

/// The prompt `session.undo` takes back: a user message with text.
pub(super) fn prompt(message: &SessionMessageInfo) -> Option<SessionMessageUser> {
    match message {
        SessionMessageInfo::User(user) if !user.text.trim().is_empty() => Some(user.clone()),
        _ => None,
    }
}

/// Takes back `message`, the last prompt before the staged revert, if any.
fn take_back(tui: &Tui, session: SessionID, message: Option<SessionMessageUser>) {
    let Some(message) = message else {
        tui.toasts.show(ToastOptions::new(Variant::Error, "Nothing to undo").duration(Duration::from_millis(3000)));
        return;
    };
    let prompt = restored(
        &tui.app,
        projected(&message.text, message.files.as_deref(), message.agents.as_deref(), message.skills.as_deref()),
    );
    // A cancel or a committed revert releases the prompt's `media:` files, and a redo must not race their reads: the
    // bytes are read back before anything changes, and the prompt goes back at once when it does.
    read_back(tui, prompt, true, move |tui, prompt| take_back_resolved(tui, session, message.id, prompt));
}

fn take_back_resolved(tui: &Tui, session: SessionID, id: SessionMessageID, prompt: Value) {
    let pending = tui.data.read(|state| {
        state.pending(&session).iter().any(|item| matches!(item, SessionInboxInfo::User(user) if user.id == id))
    });
    let client = tui.data.client().clone();
    let target = session.clone();
    if pending {
        tui.app.spawn(
            async move {
                let input = SessionInboxCancelInput { session_id: session, inbox_id: id };
                client.session_inbox_cancel(&input).await
            },
            bind!(tui, |tui, _, result| {
                match result {
                    Ok(()) => append_prompt(&tui, &target, prompt.clone(), false),
                    Err(error) => tui.toasts.show(
                        ToastOptions::new(Variant::Error, error.to_string()).title("Failed to delete pending prompt"),
                    ),
                }
            }),
        );
        return;
    }
    tui.app.spawn(
        async move {
            client.session_interrupt(&SessionInterruptInput { session_id: session.clone(), resume: None }).await?;
            client.experimental_session_wait(&ExperimentalSessionWaitInput { session_id: session.clone() }).await?;
            client
                .session_revert_stage(&SessionRevertStageInput { session_id: session, message_id: id, files: None })
                .await
        },
        bind!(tui, |tui, _, result| {
            match result {
                Ok(_) => append_prompt(&tui, &target, prompt.clone(), true),
                Err(error) => tui
                    .toasts
                    .show(ToastOptions::new(Variant::Error, error.tui_message()).duration(Duration::from_millis(5000))),
            }
        }),
    );
}

/// The text `messages.copy` copies from `message`: a reply's text, maybe empty, or a completed compaction's summary.
pub(super) fn reply(message: &SessionMessageInfo) -> Option<String> {
    match message {
        SessionMessageInfo::Assistant(assistant) => Some(
            assistant
                .content
                .iter()
                .filter_map(|item| match item {
                    SessionMessageAssistantContentItem::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_owned(),
        ),
        SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(compaction))
            if !compaction.summary.trim().is_empty() =>
        {
            Some(compaction.summary.trim().to_owned())
        }
        _ => None,
    }
}

/// Append the restored input to the composer or, when unmounted, to its saved draft.
pub(crate) fn append_prompt(tui: &Tui, session: &SessionID, prompt: Value, redoable: bool) {
    if has_refs(&prompt) {
        let session = session.clone();
        return read_back(tui, prompt, false, move |tui, prompt| {
            // A redo while the files were read back has put the prompt back in the transcript.
            let reverted = tui.data.read(|state| state.session(&session).is_some_and(|info| info.revert.is_some()));
            if reverted || !redoable {
                append_prompt(tui, &session, prompt, redoable);
            }
        });
    }
    let drafts = &tui.prompt.drafts;
    let mounted = tui.prompt.current.borrow().upgrade().filter(|inner| inner.session.as_ref() == Some(session));
    let before =
        mounted.as_ref().map(|inner| inner.snapshot()).or_else(|| drafts.take(Some(session)).map(|d| d.prompt));
    let text = before.as_ref().and_then(|draft| draft["text"].as_str()).unwrap_or_default();
    if redoable {
        drafts.record(session, text, prompt["text"].as_str().unwrap_or_default());
    }
    let prompt = match &before {
        Some(before) => append(before, prompt, opencode_tui_ui::prompt_input::parse::measure(&tui.app, text)),
        None => prompt,
    };
    if let Some(inner) = mounted {
        inner.history.reset();
        inner.restore(prompt);
        inner.textarea.set_cursor_offset(inner.text_end());
    } else {
        drafts.save(Some(session), Draft { prompt, cursor: u32::MAX });
    }
}

fn has_refs(prompt: &Value) -> bool {
    prompt["files"]
        .as_array()
        .is_some_and(|files| files.iter().any(|file| file["uri"].as_str().is_some_and(|uri| media_hash(uri).is_some())))
}

/// Calls `then` with `prompt` once each of its `media:` files is read back into a `data:` URI (`restoredPromptInput`):
/// a draft then keeps its bytes after the server releases the blob (an inbox cancel, or a committed revert), and the
/// composer previews and resends it like a pasted image. A file the server no longer has (`FileNotFoundError`) is left
/// out with a warning. Any other failed read may leave a file that still exists: a `strict` caller, which has changed
/// nothing yet, stops instead, to retry (`usePromptRestore`); the others leave the file out too.
pub(crate) fn read_back(tui: &Tui, mut prompt: Value, strict: bool, then: impl FnOnce(&Tui, Value) + 'static) {
    let refs: Vec<String> = prompt["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| media_hash(file["uri"].as_str()?).map(str::to_owned))
        .collect();
    if refs.is_empty() {
        return then(tui, prompt);
    }
    let client = tui.data.client().clone();
    let reads = refs.into_iter().map(move |hash| {
        let client = client.clone();
        async move {
            use base64::Engine;
            let bytes = client.experimental_media_get(&ExperimentalMediaGetInput { hash: MediaHash(hash) }).await;
            bytes.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
        }
    });
    tui.app.spawn(
        futures_util::future::join_all(reads),
        bind!(tui, |tui, _, mut read: Vec<Result<String, opencode_api::error::Error>>| {
            let missing = |error: &opencode_api::error::Error| {
                error.declared().is_some_and(|declared| declared.is::<FileNotFoundError>())
            };
            let failed = read.iter().find_map(|read| read.as_ref().err().filter(|error| !missing(error)));
            if let Some(error) = failed.filter(|_| strict) {
                tui.toasts.error(error.tui_message());
                return;
            }
            let message = match read.iter().filter(|read| read.is_err()).count() {
                0 => None,
                1 => Some("An image in this message is no longer stored, so it can't be restored".to_owned()),
                lost => Some(format!("{lost} images in this message are no longer stored, so they can't be restored")),
            };
            if let Some(message) = message {
                tui.toasts.show(ToastOptions::new(Variant::Warning, message));
            }
            read.reverse();
            if let Some(files) = prompt["files"].as_array_mut() {
                files.retain_mut(|file| {
                    if file["uri"].as_str().and_then(media_hash).is_none() {
                        return true;
                    }
                    let Some(Ok(data)) = read.pop() else { return false };
                    let mime = file.as_object_mut().and_then(|file| file.remove("mime"));
                    let mime = mime.as_ref().and_then(Value::as_str).unwrap_or("application/octet-stream");
                    file["uri"] = Value::String(format!("data:{mime};base64,{data}"));
                    true
                });
            }
            then(&tui, prompt)
        }),
    );
}

/// Join prompts with a blank line and shift mention ranges by the preceding cursor offset. The result opens in normal
/// mode.
fn append(prompt: &Value, following: Value, end: u32) -> Value {
    let text =
        prompt["text"].as_str().filter(|text| !text.is_empty()).map_or_else(String::new, |text| format!("{text}\n\n"));
    let offset = if text.is_empty() { 0 } else { end + 2 };
    let mut merged = serde_json::json!({ "text": format!("{text}{}", following["text"].as_str().unwrap_or_default()) });
    for (key, range) in [("files", "mention"), ("agents", "mention"), ("skills", "mention"), ("pasted", "source")] {
        let before = prompt[key].as_array().cloned().unwrap_or_default();
        let after = following[key].as_array().cloned().unwrap_or_default().into_iter().map(|mut part| {
            for edge in ["start", "end"] {
                if let Some(at) = part[range][edge].as_f64() {
                    part[range][edge] = (at as u64 + u64::from(offset)).into();
                }
            }
            part
        });
        merged[key] = Value::Array(before.into_iter().chain(after).collect());
    }
    merged
}

/// `promptMentionsToCells`, as `usePromptRestore` reads a sent prompt back: the web composer stores mention ranges
/// as string indexes (UTF-16 units) and the TUI as cells, which differ after a tab or a wide character. A range that
/// does not cover its text in cells but does as string indexes becomes cells.
pub(crate) fn restored(app: &App, mut prompt: Value) -> Value {
    let units: Vec<u16> = prompt["text"].as_str().unwrap_or_default().encode_utf16().collect();
    let cells =
        |index: usize| opencode_tui_ui::prompt_input::parse::measure(app, &String::from_utf16_lossy(&units[..index]));
    for key in ["files", "agents", "skills"] {
        let Some(list) = prompt.get_mut(key).and_then(Value::as_array_mut) else { continue };
        for part in list {
            let mention = &part["mention"];
            let (Some(start), Some(end), Some(text)) =
                (mention["start"].as_u64(), mention["end"].as_u64(), mention["text"].as_str())
            else {
                continue;
            };
            let (start, end) = (start as usize, end as usize);
            let needle: Vec<u16> = text.encode_utf16().collect();
            if needle.is_empty() || start > end || end > units.len() || units[start..end] != needle[..] {
                continue;
            }
            let found = (0..=units.len() - needle.len())
                .any(|at| units[at..].starts_with(&needle) && cells(at) as usize == start);
            if found {
                continue;
            }
            let (start, end) = (cells(start), cells(end));
            part["mention"]["start"] = start.into();
            part["mention"]["end"] = end.into();
        }
    }
    prompt
}

/// Reconstruct the sent prompt with its files and mentions; the message already holds the file bytes.
pub(crate) fn projected(
    text: &str,
    files: Option<&[PromptFileAttachment]>,
    agents: Option<&[PromptAgentAttachment]>,
    skills: Option<&[PromptSkillAttachment]>,
) -> Value {
    let part = |fields: Vec<(&str, Option<Value>)>, mention: &Option<PromptMention>| {
        let mut part = serde_json::Map::new();
        for (key, value) in fields {
            if let Some(value) = value {
                part.insert(key.to_owned(), value);
            }
        }
        if let Some(mention) = mention {
            let mention = serde_json::json!({
                "start": mention.start as u64, "end": mention.end as u64, "text": mention.text,
            });
            part.insert("mention".to_owned(), mention);
        }
        Value::Object(part)
    };
    let files = files.unwrap_or_default().iter().map(|file| {
        let uri = match &file.source {
            PromptFileSource::Uri(source) => source.uri.clone(),
            _ => crate::routes::session::messages::images::attachment_uri(file),
        };
        // A `media:` ref keeps its type for [`read_back`].
        let mime = media_hash(&uri).map(|_| Value::String(file.mime.clone()));
        let fields = vec![
            ("uri", Some(Value::String(uri))),
            ("mime", mime),
            ("name", file.name.clone().map(Value::String)),
            ("description", file.description.clone().map(Value::String)),
        ];
        part(fields, &file.mention)
    });
    let agents = agents
        .unwrap_or_default()
        .iter()
        .map(|agent| part(vec![("name", Some(Value::String(agent.name.clone())))], &agent.mention));
    let skills = skills
        .unwrap_or_default()
        .iter()
        .map(|skill| part(vec![("id", Some(Value::String(skill.id.0.clone())))], &skill.mention));
    serde_json::json!({
        "text": text,
        "files": files.collect::<Vec<_>>(),
        "agents": agents.collect::<Vec<_>>(),
        "skills": skills.collect::<Vec<_>>(),
        "pasted": [],
    })
}

/// `experimental.session.export`, read as the JSON the server sent, so a JSON export keeps its fields and order.
fn transcript(
    tui: &Tui,
    session: &SessionID,
    sanitize: Option<bool>,
) -> impl std::future::Future<Output = Result<Value, opencode_api::error::Error>> + Send + 'static {
    let client = tui.data.client().clone();
    let session = session.clone();
    async move {
        let input = ExperimentalSessionExportInput { session_id: session, sanitize };
        let mut body: Value = client.json(Client::experimental_session_export_call(&input)?).await?;
        Ok(body["data"].take())
    }
}

/// What an export made on its task's thread: the text to copy, or the path of the file it wrote.
enum Exported {
    Copy(String),
    Saved(String),
}

/// Writes an export of `transcript` as `choice` asks: the text to copy, or the file it saved.
fn save(transcript: &Value, choice: export::Choice) -> Option<Exported> {
    let write = |out: &mut dyn Write| match choice.format {
        export::Format::Markdown => markdown(transcript, choice.thinking, choice.tools, out),
        export::Format::Json => {
            serde_json::to_writer_pretty(&mut *out, transcript)?;
            out.write_all(b"\n")
        }
    };
    if choice.action == export::Action::Copy {
        return written(write).map(Exported::Copy);
    }
    let extension = if choice.format == export::Format::Json { "json" } else { "md" };
    let directory = match choice.location {
        export::Location::Project => std::env::current_dir().unwrap_or_default(),
        export::Location::Temp => opencode_local::paths::temp(),
    };
    let path = directory.join(format!("session-{}.{extension}", opencode_local::id::v4()));
    let saved = std::fs::File::create(&path).and_then(|file| {
        let mut out = std::io::BufWriter::new(file);
        write(&mut out)?;
        out.flush()
    });
    if saved.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    saved.ok().map(|()| Exported::Saved(path.display().to_string()))
}

/// The text `write` writes, held once.
fn written(write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>) -> Option<String> {
    let mut out = Vec::new();
    write(&mut out).ok()?;
    String::from_utf8(out).ok()
}

/// Writes each message as it is formatted, so the transcript is never held as text more than once.
fn markdown(transcript: &Value, thinking: bool, tools: bool, out: &mut dyn Write) -> std::io::Result<()> {
    let info = &transcript["info"];
    let title =
        serde_json::from_value(info.clone()).map(|info| crate::dialogs::session_list::title(&info)).unwrap_or_default();
    let time = |key: &str| locale_string(info["time"][key].as_f64().unwrap_or(f64::NAN));
    write!(
        out,
        "# {title}\n\n**Session ID:** {}\n**Created:** {}\n**Updated:** {}\n\n---\n\n",
        info["id"].as_str().unwrap_or_default(),
        time("created"),
        time("updated"),
    )?;
    let messages = transcript["messages"].as_array().into_iter().flatten();
    for (index, body) in messages.filter_map(|message| message_markdown(message, thinking, tools)).enumerate() {
        if index > 0 {
            out.write_all(b"\n\n---\n\n")?;
        }
        out.write_all(body.as_bytes())?;
    }
    out.write_all(b"\n")
}

fn message_markdown(message: &Value, thinking: bool, tools: bool) -> Option<String> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match message["type"].as_str()? {
        "user" => Some(format!("## User\n\n{}", text(&message["text"]))),
        "shell" => Some(format!(
            "## Shell\n\n```\n$ {}\n{}\n```",
            text(&message["command"]),
            text(&message["output"]["output"]),
        )),
        "assistant" => {
            let content: Vec<String> = message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| match item["type"].as_str() {
                    Some("text") => Some(text(&item["text"])),
                    Some("reasoning") => thinking.then(|| format!("_Thinking:_\n\n{}", text(&item["text"]))),
                    _ if !tools => None,
                    _ => Some(tool_markdown(item)),
                })
                .collect();
            (!content.is_empty()).then(|| format!("## Assistant\n\n{}", content.join("\n\n")))
        }
        _ => None,
    }
}

fn tool_markdown(item: &Value) -> String {
    let state = &item["state"];
    let input = match &state["input"] {
        Value::String(input) => input.clone(),
        Value::Null if state.get("input").is_none() => "undefined".to_owned(),
        input => serde_json::to_string_pretty(input).unwrap_or_default(),
    };
    let output = match state["status"].as_str() {
        Some("error") => state["error"]["message"].as_str().unwrap_or_default().to_owned(),
        Some("streaming" | "running") => String::new(),
        _ => state["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| match entry["type"].as_str() {
                Some("text") => entry["text"].as_str().unwrap_or_default().to_owned(),
                _ => entry["name"].as_str().or_else(|| entry["uri"].as_str()).unwrap_or_default().to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    format!("**Tool: {}**\n\n**Input:**\n```json\n{input}\n```\n\n{output}", item["name"].as_str().unwrap_or_default())
}

fn locale_string(ms: f64) -> String {
    if !ms.is_finite() {
        return "Invalid Date".to_owned();
    }
    opencode_util::time::Zone::Local
        .at(ms as i64)
        .map_or_else(|| "Invalid Date".to_owned(), |date| date.locale_string())
}

fn toast(tui: &Tui, message: Result<&str, &str>) {
    let (variant, message) = match message {
        Ok(message) => (Variant::Success, message),
        Err(message) => (Variant::Error, message),
    };
    tui.toasts.show(ToastOptions::new(variant, message));
}
