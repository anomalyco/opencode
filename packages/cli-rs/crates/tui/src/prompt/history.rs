//! Shared prompt history and per-editor navigation.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use opencode_api::generated::SessionID;
use opencode_local::cli_config::PromptHistoryScope;
use opencode_local::jsonl::{self, empty_prompt};
use opencode_local::serial::Serial;
use opencode_store::location::Location;
use opentui::native::EditorQuery;
use opentui::prelude::*;
use serde_json::Value;
use std::cell::{Cell, RefCell};

use super::editor::Inner;
use crate::app::Tui;

/// The app's prompt history. Without a state directory it lives in memory only.
#[derive(Clone, Default)]
pub struct History {
    memory: Arc<Mutex<Memory>>,
    file: Option<(PathBuf, Serial)>,
}

#[derive(Default)]
struct Memory {
    history: jsonl::History,
    /// Entries added during the initial read follow the entries loaded from disk.
    early: Option<Vec<Value>>,
}

impl History {
    /// Load history on the worker and preserve entries added during the read.
    pub fn load(_app: &App, state: Option<PathBuf>) -> Self {
        let Some(state) = state else { return Self::default() };
        let memory = Arc::new(Mutex::new(Memory { early: Some(Vec::new()), ..Memory::default() }));
        let writer = Serial::new("prompt-history.jsonl");
        let slot = memory.clone();
        let file = state.clone();
        writer.run(move || {
            let mut history = jsonl::History::load(&file);
            // The kept videos no entry names go once both files are read and rewritten.
            super::media::prune_prompt_media(&file, std::time::SystemTime::now());
            let Ok(mut memory) = slot.lock() else { return };
            for entry in memory.early.take().unwrap_or_default() {
                history.append(entry);
            }
            memory.history = history;
        });
        Self { memory, file: Some((state, writer)) }
    }

    /// `move` through the entries `recall` recalls.
    pub fn step(
        &self,
        recall: &Recall,
        cursor: &Cursor,
        direction: i64,
        input: &str,
        current: impl FnOnce() -> Value,
    ) -> Option<Value> {
        let memory = self.memory.lock().ok()?;
        cursor.step(&memory.history, recall, direction, input, current)
    }

    /// `append(target, directory, entry)`: records `entry` under the session `target` (the session a home submit creates)
    /// and its project `directory`. In memory at once, and written after the load and every earlier entry. The written
    /// entry keeps its videos as files (`persistablePrompt`), which replaces the one in memory once they are written.
    pub fn append(&self, _app: &App, target: Option<&SessionID>, directory: Option<&str>, mut entry: Value, server: String) {
        if let Some(fields) = entry.as_object_mut() {
            match target {
                Some(target) => fields.insert("sessionID".into(), Value::String(target.0.clone())),
                None => fields.shift_remove("sessionID"),
            };
            match directory {
                Some(directory) => fields.insert("directory".into(), Value::String(directory.to_owned())),
                None => fields.shift_remove("directory"),
            };
        }
        let Ok(mut memory) = self.memory.lock() else { return };
        let added = memory.history.append(entry.clone());
        if let Some(early) = memory.early.as_mut().filter(|_| added) {
            early.push(entry.clone());
        }
        drop(memory);
        let Some((state, writer)) = self.file.clone().filter(|_| added) else { return };
        let memory = self.memory.clone();
        writer.run(move || {
            let persisted = super::media::persistable(&entry, &state, &server);
            if persisted != entry
                && let Ok(mut memory) = memory.lock()
            {
                memory.history.replace(&entry, persisted.clone());
            }
            if let Err(error) = jsonl::save_history(&state, &persisted) {
                log::warn!("prompt-history.jsonl: {error}");
            }
        });
    }
}

#[derive(Default)]
pub struct Cursor {
    index: Cell<i64>,
    draft: RefCell<Option<Value>>,
    /// The recall target the index counts back through.
    walked: RefCell<Option<Recall>>,
}

/// What recall reads: the entries `scope` keeps for `session` and `directory`. The scope is the setting; a home composer
/// has no session, so it recalls globally and only its session and directory are unset.
#[derive(Clone, PartialEq)]
pub struct Recall {
    pub scope: PromptHistoryScope,
    pub session: Option<SessionID>,
    pub directory: Option<String>,
}

impl Recall {
    pub fn new(scope: PromptHistoryScope, session: Option<&SessionID>, directory: Option<&str>) -> Self {
        Self {
            scope,
            session: session.cloned(),
            directory: directory.map(str::to_owned),
        }
    }
}

impl Cursor {
    pub fn reset(&self) {
        self.index.set(0);
        self.draft.take();
    }

    fn step(
        &self,
        history: &jsonl::History,
        recall: &Recall,
        direction: i64,
        input: &str,
        current: impl FnOnce() -> Value,
    ) -> Option<Value> {
        let index = self.index.get();
        let walked = self.walked.borrow().clone();
        let entries = |recall: &Recall| {
            history.entries(
                recall.scope,
                recall.session.as_ref().map(|session| session.0.as_str()),
                recall.directory.as_deref(),
            )
        };
        if index < 0
            && !input.is_empty()
            && walked
                .as_ref()
                .and_then(|walked| at(&entries(walked), index))
                .and_then(|entry| entry["text"].as_str())
                != Some(input)
        {
            return None;
        }
        // The index counts back through the target it walked. In another target, Up restarts recall at its newest entry
        // and Down returns to the draft.
        let next = if walked.as_ref() == Some(recall) {
            index + direction
        } else if index < 0 && direction > 0 {
            0
        } else {
            direction
        };
        let entries = entries(recall);
        if next < -(entries.len() as i64) || next > 0 {
            return None;
        }
        if index == 0 {
            let mut draft = current();
            draft["text"] = Value::String(input.to_owned());
            *self.draft.borrow_mut() = Some(draft);
        }
        *self.walked.borrow_mut() = Some(recall.clone());
        self.index.set(next);
        if next == 0 {
            return self.draft.take();
        }
        let mut prompt = empty_prompt();
        if let (Some(prompt), Some(Value::Object(entry))) = (prompt.as_object_mut(), at(&entries, next)) {
            let fields = entry.iter().filter(|(key, _)| !matches!(key.as_str(), "sessionID" | "directory"));
            prompt.extend(fields.map(|(key, value)| (key.clone(), value.clone())));
        }
        Some(prompt)
    }
}

/// `entries.at(index)` for a negative `index`.
fn at<'a>(entries: &[&'a Value], index: i64) -> Option<&'a Value> {
    entries.get(entries.len().checked_sub(index.unsigned_abs() as usize)?).copied()
}

/// The recall of `prompt`: the configured scope for a session, always global on the home composer so prompts from
/// elsewhere can start a new session.
fn recall(prompt: &Inner, tui: &Tui) -> Recall {
    match &prompt.session {
        Some(session) => Recall::new(
            tui.config().history_scope,
            Some(session),
            Some(&history_directory(prompt, tui)),
        ),
        None => Recall::new(PromptHistoryScope::Global, None, None),
    }
}

/// The project directory a session's or the composer's location belongs to.
pub(crate) fn project_directory(tui: &Tui, directory: &str) -> String {
    tui.data
        .read(|state| {
            state
                .location(Some(&Location::new(directory)))
                .or_else(|| state.location(None))
                .and_then(|data| data.info.as_ref())
                .map(|info| info.project.directory.0.clone())
        })
        .unwrap_or_else(|| directory.to_owned())
}

/// The directory a prompt for `prompt` is stored under: its session's location, or where a new session would be created.
pub(crate) fn history_directory(prompt: &Inner, tui: &Tui) -> String {
    project_directory(tui, &prompt.location(tui).directory)
}

pub fn previous(prompt: &Inner, tui: &Tui) -> bool {
    let textarea = &prompt.textarea;
    if textarea.cursor_offset() != 0 {
        if visual_row(textarea) == 0 {
            textarea.set_cursor_offset(0);
            return true;
        }
        textarea.perform(EditorAction::MoveUp);
        return true;
    }
    let recall = recall(prompt, tui);
    let Some(item) = tui.prompt.history.step(&recall, &prompt.history, -1, &textarea.text(), || prompt.snapshot()) else {
        return false;
    };
    prompt.restore(item);
    textarea.set_cursor_offset(0);
    true
}

pub fn next(prompt: &Inner, tui: &Tui) -> bool {
    let textarea = &prompt.textarea;
    let end = prompt.text_end();
    if textarea.cursor_offset() != end {
        if !above_last_row(textarea) {
            textarea.set_cursor_offset(end);
            return true;
        }
        textarea.perform(EditorAction::MoveDown);
        return true;
    }
    let recall = recall(prompt, tui);
    let Some(item) = tui.prompt.history.step(&recall, &prompt.history, 1, &textarea.text(), || prompt.snapshot()) else {
        return false;
    };
    prompt.restore(item);
    textarea.set_cursor_offset(prompt.text_end());
    true
}

/// Whether the cursor sits above the prompt's last visual line, so Down moves it.
pub fn above_last_row(textarea: &Textarea) -> bool {
    let last = textarea.view().info(false).map_or(0, |info| info.total_virtual_line_count.saturating_sub(1));
    visual_row(textarea) < last
}

fn visual_row(textarea: &Textarea) -> u32 {
    let view = textarea.view();
    let scroll = view.viewport().map_or(0, |viewport| viewport.y);
    scroll + view.position(EditorQuery::Cursor).map_or(0, |position| position.visual_row)
}
