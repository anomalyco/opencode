//! Persistent prompt stash shared across sessions.

use std::path::{Path, PathBuf};

use opencode_local::jsonl::{self, MAX_STASH_ENTRIES};
use opencode_local::lock;
use opencode_local::serial::Serial;
use opencode_tui_ui::dialog::FocusId;
use tokio::sync::oneshot;

use super::editor::{Inner, Mode};

use crate::prelude::*;

/// The app's stash: `{prompt, timestamp}` entries, oldest first. Without a state directory it lives in
/// memory only.
#[derive(Clone, Default)]
pub struct Stash {
    entries: Rc<RefCell<Vec<Value>>>,
    file: Option<(PathBuf, Serial)>,
}

impl Stash {
    /// Load the stash on a worker. Keep entries added during the read after the entries from disk.
    pub fn load(app: &App, state: Option<PathBuf>) -> Self {
        let Some(state) = state else { return Self::default() };
        let writer = Serial::new("prompt-stash.jsonl");
        let (send, receive) = oneshot::channel();
        let file = state.clone();
        writer.run(move || {
            let entries = jsonl::Stash::load(&file).list().to_vec();
            // The kept videos no entry names go once both files are read and rewritten.
            super::media::prune_prompt_media(&file, std::time::SystemTime::now());
            let _ = send.send(entries);
        });
        let stash = Self { entries: Rc::default(), file: Some((state, writer)) };
        let entries = stash.entries.clone();
        app.spawn(async move { receive.await.ok() }, move |_, loaded| {
            let Some(loaded) = loaded else { return };
            // Their writes are queued after the load, so the file gets them in the same order.
            let mut entries = entries.borrow_mut();
            let early = std::mem::replace(&mut *entries, loaded);
            entries.extend(early);
            let excess = entries.len().saturating_sub(MAX_STASH_ENTRIES);
            entries.drain(..excess);
        });
        stash
    }

    pub fn list(&self) -> Vec<Value> {
        self.entries.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    /// Timestamp and append a prompt, evicting the oldest entries beyond the limit. Report persistence errors.
    pub fn push(&self, tui: &Tui, prompt: Value) {
        let entry = jsonl::stash_entry(prompt, opencode_util::time::now_ms());
        {
            let mut entries = self.entries.borrow_mut();
            entries.push(entry.clone());
            let excess = entries.len().saturating_sub(MAX_STASH_ENTRIES);
            entries.drain(..excess);
        }
        // The written entry keeps its videos as files (`persistablePrompt`), and replaces the one in memory.
        let server = super::media::prompt_server(tui.data.client().base_url());
        let (send, persisted) = oneshot::channel();
        let written = entry.clone();
        let saved = self.write(move |state| {
            let prompt = super::media::persistable(&written["prompt"], state, &server);
            let mut persisted = written.clone();
            persisted["prompt"] = prompt;
            let result = jsonl::save_stash(state, &persisted);
            let _ = send.send(persisted);
            result
        });
        let entries = self.entries.clone();
        tui.app.spawn(async move { persisted.await.ok() }, move |_, persisted| {
            let Some(persisted) = persisted.filter(|persisted| *persisted != entry) else { return };
            if let Some(found) = entries.borrow_mut().iter_mut().rev().find(|known| **known == entry) {
                *found = persisted;
            }
        });
        if let Some(saved) = saved {
            tui.request(async move { saved.await.unwrap_or(Ok(())) }, |_, ()| {});
        }
    }

    pub fn pop(&self, _app: &App) -> Option<Value> {
        let entry = self.entries.borrow_mut().pop()?;
        let deleted = entry.clone();
        self.write(move |state| jsonl::delete_stash(state, &deleted));
        Some(entry)
    }

    pub fn remove(&self, _app: &App, index: usize) {
        if index >= self.entries.borrow().len() {
            return;
        }
        let entry = self.entries.borrow_mut().remove(index);
        self.write(move |state| jsonl::delete_stash(state, &entry));
    }

    /// Queues a write after the load and every earlier write; its failure, as the toast text, arrives on
    /// the receiver.
    fn write(
        &self,
        write: impl FnOnce(&Path) -> Result<(), lock::Error> + Send + 'static,
    ) -> Option<oneshot::Receiver<Result<(), String>>> {
        let (state, writer) = self.file.clone()?;
        let (send, receive) = oneshot::channel();
        writer.run(move || {
            let result = write(&state).map_err(|error| {
                log::warn!("prompt-stash.jsonl: {error}");
                format!("Could not save the stash: {error}")
            });
            let _ = send.send(result);
        });
        Some(receive)
    }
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
        command("prompt.stash", "Stash prompt", |prompt, tui| {
            if prompt.textarea.text().is_empty() {
                return;
            }
            let mut entry = prompt.prompt.borrow().clone();
            entry["text"] = Value::String(prompt.textarea.text());
            entry["mode"] = Value::String(prompt.mode.get().as_str().to_owned());
            tui.prompt.stash.push(tui, entry);
            prompt.reset();
            prompt.set_mode(Mode::Normal);
            tui.dialogs.clear();
        })
        .enabled(when(|prompt, _| prompt.shown() && !prompt.textarea.text().is_empty())),
        command("prompt.stash.pop", "Stash pop", |prompt, tui| {
            if let Some(entry) = tui.prompt.stash.pop(&tui.app) {
                show(prompt, entry["prompt"].clone());
            }
            tui.dialogs.clear();
        })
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
