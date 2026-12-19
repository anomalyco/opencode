//! Persistent prompt stash shared across sessions and terminals.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use opencode_local::jsonl::{self, MAX_STASH_ENTRIES};
use opencode_local::lock;
use opencode_local::serial::Serial;
use opencode_local::watch::{self, Watch};
use opencode_tui_ui::dialog::FocusId;
use opentui::app::AppProxy;
use tokio::sync::oneshot;

use super::editor::{Inner, Mode};
use super::paste::{Before, Job, enqueue, finish};

use crate::prelude::*;

const FILE: &str = "prompt-stash.jsonl";

/// Called when the entries change: the stash list's refresh.
type Listener = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// The app's stash: `{prompt, timestamp}` entries, oldest first, as `<state>/prompt-stash.jsonl` last held them. Every
/// change rereads the file under its lock, never writing this list back, and other terminals' changes reload it
/// (#70886). Without a state directory it lives in memory only.
#[derive(Clone, Default)]
pub struct Stash {
    entries: Arc<Mutex<Vec<Value>>>,
    file: Option<(PathBuf, Serial)>,
    changed: Listener,
    _watch: Rc<Option<Watch>>,
}

/// The entries changed on the worker.
struct Changed;

impl Stash {
    /// Loads the stash on a worker, then follows the file. Changes made meanwhile are queued after the load.
    pub fn load(app: &App, state: Option<PathBuf>) -> Self {
        let Some(state) = state else { return Self::default() };
        let (writer, entries, proxy) = (Serial::new(FILE), Arc::new(Mutex::new(Vec::new())), app.proxy());
        writer.run({
            let (state, entries, proxy) = (state.clone(), entries.clone(), proxy.clone());
            move || {
                set(&entries, &proxy, jsonl::load_stash(&state));
                // The kept videos no entry names go once both files are read and rewritten.
                super::media::prune_prompt_media(&state, std::time::SystemTime::now());
            }
        });
        let reload = {
            let (writer, file, entries) = (writer.clone(), state.join(FILE), entries.clone());
            // Queued after this terminal's own changes, as TS chains the read on `pending`.
            move || {
                let (file, entries, proxy) = (file.clone(), entries.clone(), proxy.clone());
                writer.run(move || match std::fs::read(&file) {
                    Ok(bytes) => set(&entries, &proxy, jsonl::parse_stash(&String::from_utf8_lossy(&bytes))),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => set(&entries, &proxy, Vec::new()),
                    Err(error) => log::warn!("{FILE}: {error}"),
                });
            }
        };
        let watch = watch::watch(&state, |name| name == FILE, watch::DEBOUNCE, reload);
        let changed = Listener::default();
        app.on_message(bind!(changed, |changed, _, _: &Changed| notify(&changed)));
        Self { entries, file: Some((state, writer)), changed, _watch: Rc::new(watch) }
    }

    pub fn list(&self) -> Vec<Value> {
        lock(&self.entries).clone()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.entries).is_empty()
    }

    /// Calls `changed` when the entries change, until another replaces it.
    pub fn on_change(&self, changed: Rc<dyn Fn()>) {
        *self.changed.borrow_mut() = Some(changed);
    }

    /// Timestamps and saves a prompt with its videos kept as files, then calls `done`.
    pub fn push(&self, tui: &Tui, prompt: Value, done: impl FnOnce(Result<(), String>) + 'static) {
        let entry = jsonl::stash_entry(prompt, opencode_util::time::now_ms());
        let server = super::media::prompt_server(tui.data.client().base_url());
        let memory = entry.clone();
        let save = move |state: &Path| {
            let mut entry = entry;
            entry["prompt"] = super::media::persistable(&entry["prompt"], state, &server);
            let (entries, trimmed) = jsonl::push_stash(state, &entry)?;
            if trimmed {
                super::media::prune_prompt_media(state, std::time::SystemTime::now());
            }
            Ok(((), entries))
        };
        self.change(&tui.app, save, move |entries| entries.push(memory), done);
    }

    /// Takes the newest entry the file holds, which may be another terminal's.
    pub fn pop(&self, app: &App, done: impl FnOnce(Result<Option<Value>, String>) + 'static) {
        self.change(app, |state| jsonl::update_stash(state, Vec::pop), Vec::pop, done);
    }

    /// Takes the newest entry equal to `entry`; `None` when another terminal took it first.
    pub fn remove(&self, app: &App, entry: Value, done: impl FnOnce(Result<Option<Value>, String>) + 'static) {
        let taken = entry.clone();
        let file = move |state: &Path| jsonl::update_stash(state, |entries| jsonl::take_stash(entries, &taken));
        self.change(app, file, move |entries| jsonl::take_stash(entries, &entry), done);
    }

    /// Runs `file` on the worker after the load and every earlier change, or `memory` without a state directory, then
    /// `done` on the UI thread with its result or its failure's toast text.
    fn change<T: Send + 'static>(
        &self,
        app: &App,
        file: impl FnOnce(&Path) -> Result<(T, Vec<Value>), lock::Error> + Send + 'static,
        memory: impl FnOnce(&mut Vec<Value>) -> T,
        done: impl FnOnce(Result<T, String>) + 'static,
    ) {
        let Some((state, writer)) = self.file.clone() else {
            let value = {
                let mut entries = lock(&self.entries);
                let value = memory(&mut entries);
                let excess = entries.len().saturating_sub(MAX_STASH_ENTRIES);
                entries.drain(..excess);
                value
            };
            let changed = self.changed.clone();
            app.defer(move |_| {
                notify(&changed);
                done(Ok(value));
            });
            return;
        };
        let (send, receive) = oneshot::channel();
        let (entries, proxy) = (self.entries.clone(), app.proxy());
        writer.run(move || {
            let result = file(&state).map(|(value, next)| {
                set(&entries, &proxy, next);
                value
            });
            let _ = send.send(result.map_err(|error| {
                log::warn!("{FILE}: {error}");
                format!("Could not save the stash: {error}")
            }));
        });
        // A job the worker never ran (it failed to start, or a job panicked) still answers, so the paste queue moves on.
        app.spawn(receive, move |_, result| {
            done(result.unwrap_or_else(|_| Err("Could not save the stash: its worker stopped".to_owned())));
        });
    }
}

fn lock(entries: &Mutex<Vec<Value>>) -> MutexGuard<'_, Vec<Value>> {
    entries.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Replaces the entries from the worker, waking the UI only when they changed (`isDeepStrictEqual`).
fn set(entries: &Mutex<Vec<Value>>, proxy: &AppProxy, next: Vec<Value>) {
    let mut entries = lock(entries);
    if *entries != next {
        *entries = next;
        drop(entries);
        let _ = proxy.send(Changed);
    }
}

fn notify(changed: &Listener) {
    let changed = changed.borrow().clone();
    if let Some(changed) = changed {
        changed();
    }
}

/// `prompt.stash`'s turn in the paste queue: saves the prompt as it is now, then clears it unless it changed while the
/// entry was written. A failed save toasts and keeps the prompt.
pub(super) fn save(prompt: &Rc<Inner>, before: Before) {
    let Some(tui) = prompt.tui.upgrade() else { return finish(prompt) };
    let mut entry = prompt.prompt.borrow().clone();
    entry["text"] = Value::String(prompt.textarea.text());
    entry["mode"] = Value::String(prompt.mode.get().as_str().to_owned());
    tui.prompt.stash.push(
        &tui,
        entry,
        bind!(prompt, |prompt, saved: Result<(), String>| {
            match (saved, prompt.tui.upgrade()) {
                (Err(message), Some(tui)) => tui.toasts.error(message),
                (Ok(()), Some(tui)) if !before.changed(&prompt) => {
                    prompt.reset();
                    prompt.set_mode(Mode::Normal);
                    tui.dialogs.clear();
                }
                _ => {}
            }
            finish(&prompt);
        }),
    );
}

/// `prompt.stash.pop`'s turn in the paste queue: restores the newest entry, or stashes it again when the prompt changed
/// or went (another session, Home) while it was taken, as TS's `changed()` counts a disposed prompt.
pub(super) fn restore(prompt: &Rc<Inner>, before: Before) {
    let Some(tui) = prompt.tui.upgrade() else { return finish(prompt) };
    let (weak, owner) = (Rc::downgrade(prompt), tui.weak());
    tui.prompt.stash.pop(&tui.app, move |popped| {
        let Some(tui) = owner.upgrade() else { return };
        let unchanged = weak.upgrade().filter(|prompt| !before.changed(prompt));
        match popped {
            Err(message) => tui.toasts.error(message),
            Ok(Some(entry)) if unchanged.is_none() => {
                let saved = move |saved: Result<(), String>| {
                    if let (Err(message), Some(tui)) = (saved, owner.upgrade()) {
                        tui.toasts.error(message);
                    }
                    if let Some(prompt) = weak.upgrade() {
                        finish(&prompt);
                    }
                };
                return tui.prompt.stash.push(&tui, entry["prompt"].clone(), saved);
            }
            Ok(entry) => {
                if let (Some(entry), Some(prompt)) = (entry, &unchanged) {
                    show(prompt, entry["prompt"].clone());
                }
                tui.dialogs.clear();
            }
        }
        if let Some(prompt) = weak.upgrade() {
            finish(&prompt);
        }
    });
}

pub fn layer(inner: &Rc<Inner>) -> KeymapLayer<FocusId> {
    let when = |check: fn(&Inner, &Tui) -> bool| {
        Condition::when(bind!(inner, |prompt| prompt.tui.upgrade().is_some_and(|tui| check(&prompt, &tui))))
    };
    let run = |action: fn(&Rc<Inner>, &Tui)| {
        bind!(inner, |prompt, _: Option<&str>, _: Option<&KeyEvent>| {
            if let Some(tui) = prompt.tui.upgrade() {
                action(&prompt, &tui);
            }
            true
        }, else true)
    };
    let command = |id: &str, title: &str, action: fn(&Rc<Inner>, &Tui)| {
        TuiCommand::new(id, run(action)).title(title).group("Prompt").bind(Bind::Off).palette()
    };
    KeymapLayer::global(vec![
        command("prompt.stash", "Stash prompt", |prompt, _| {
            if !prompt.textarea.text().is_empty() {
                enqueue(prompt, Job::Stash);
            }
        })
        .enabled(when(|prompt, _| prompt.shown() && !prompt.textarea.text().is_empty())),
        command("prompt.stash.pop", "Stash pop", |prompt, _| enqueue(prompt, Job::StashPop))
            // A read-only child hides its prompt: nothing may fill it unseen.
            .enabled(when(|prompt, tui| prompt.shown() && !tui.prompt.stash.is_empty())),
        command("prompt.stash.list", "Stash list", |prompt, tui| {
            crate::dialogs::stash::show(
                tui,
                Rc::new(bind!(prompt, |prompt, entry: &Value| show(&prompt, entry["prompt"].clone()))),
            );
        })
        .enabled(when(|prompt, tui| prompt.shown() && !tui.prompt.stash.is_empty())),
    ])
}

/// Puts a stashed prompt in the composer with its parts and mode, cursor at the end (`restoreStash`).
fn show(prompt: &Inner, entry: Value) {
    prompt.history.reset();
    prompt.restore(entry);
    prompt.textarea.set_cursor_offset(prompt.text_end());
}
