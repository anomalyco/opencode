//! Prompt history, stash and frecency files have other writers that do not take our locks (the TypeScript stash takes
//! them since #70886, older TUIs do not). Append on save below a limit, trim on load or past the limit, and base
//! rewrites on the current file, never a cached copy. Keep unknown prompt fields.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use opencode_util::path::Flavor;
use serde_json::{Map, Value, json};

use crate::jsonc;
use crate::lock;

/// Per scope: the newest entries of each session, each directory and the unscoped ones.
pub const MAX_HISTORY_ENTRIES: usize = 50;
/// All scopes together, so one busy session or project cannot evict another's prompts.
pub const MAX_STORED_HISTORY_ENTRIES: usize = 200;
/// The history kept on load, in line bytes: the newest entry always stays, older ones while they fit.
pub const MAX_HISTORY_BYTES: usize = 16 << 20;
pub const MAX_STASH_ENTRIES: usize = 50;
pub const MAX_FRECENCY_ENTRIES: usize = 1000;

/// How much of a file's end [`last_line`] reads at a time.
const TAIL_CHUNK: u64 = 64 * 1024;

/// `emptyPrompt()`.
pub fn empty_prompt() -> Value {
    json!({"text": "", "files": [], "agents": [], "skills": [], "pasted": []})
}

/// `parsePromptInfo`: an object with a string `text` and an array `pasted`.
pub fn is_prompt(value: &Value) -> bool {
    value.get("text").is_some_and(Value::is_string) && value.get("pasted").is_some_and(Value::is_array)
}

/// `parsePromptInfo`: [`is_prompt`], with each server file, a `file:` uri without a local `path` or an `@` mention,
/// marked `server: ""` when it names no server, because every TUI on this machine shares these files. A `files` that
/// TypeScript's reading throws on, such as an entry without a string `uri`, drops the entry, and a `null` one goes.
pub fn parse_prompt(mut prompt: Value) -> Option<Value> {
    if !is_prompt(&prompt) {
        return None;
    }
    let map = prompt.as_object_mut()?;
    match map.get_mut("files") {
        None => {}
        // `null?.map` is `undefined`, which JSON leaves out.
        Some(Value::Null) => {
            map.shift_remove("files");
        }
        Some(Value::Array(files)) => {
            for file in files {
                if server_file(file)? {
                    let file = file.as_object_mut()?;
                    if file.get("server").is_none_or(Value::is_null) {
                        file.insert("server".into(), Value::String(String::new()));
                    }
                }
            }
        }
        Some(_) => return None,
    }
    Some(prompt)
}

/// `isServerFile`, or `None` where it throws: a file that is not an object, a `uri` that is not a string, or a
/// `mention` without a string `text`.
pub fn server_file(file: &Value) -> Option<bool> {
    let uri = file.as_object()?.get("uri")?.as_str()?;
    if !uri.starts_with("file:") || file.get("path").is_some_and(truthy) {
        return Some(false);
    }
    match file.get("mention") {
        None | Some(Value::Null) => Some(true),
        Some(mention) => Some(!mention.get("text")?.as_str()?.starts_with('@')),
    }
}

/// JavaScript truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.split('\n').filter(|line| !line.is_empty()).filter_map(|line| serde_json::from_str(line).ok())
}

/// The last line of `file` that parses and that `keep` accepts, as [`lines`] would find it. Reads the file
/// backwards from its end in `chunk`-sized pieces, so a save reads the tail it needs, not every entry the
/// file has gained since the last load.
fn last_line<T>(file: &Path, chunk: u64, keep: impl Fn(Value) -> Option<T>) -> io::Result<Option<T>> {
    let mut file = match fs::File::open(file) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let parse = |line: &[u8]| std::str::from_utf8(line).ok().and_then(|line| serde_json::from_str(line).ok());
    let mut position = file.seek(SeekFrom::End(0))?;
    // The pieces of the line the pieces read so far began inside, the last piece first; joined once it is whole.
    let mut rest: Vec<Vec<u8>> = Vec::new();
    while position > 0 {
        let size = chunk.min(position);
        position -= size;
        let mut bytes = vec![0; size as usize];
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut bytes)?;
        let mut end = bytes.len();
        loop {
            let newline = bytes[..end].iter().rposition(|byte| *byte == b'\n');
            let Some(start) = newline.map(|newline| newline + 1).or((position == 0).then_some(0)) else { break };
            let found = if rest.is_empty() {
                parse(&bytes[start..end])
            } else {
                let mut line = bytes[start..end].to_vec();
                rest.drain(..).rev().for_each(|piece| line.extend_from_slice(&piece));
                parse(&line)
            };
            if let Some(found) = found.and_then(&keep) {
                return Ok(Some(found));
            }
            let Some(newline) = newline else { return Ok(None) };
            end = newline;
        }
        bytes.truncate(end);
        rest.push(bytes);
    }
    Ok(None)
}

fn last<T>(mut items: Vec<T>, limit: usize) -> Vec<T> {
    let excess = items.len().saturating_sub(limit);
    items.drain(..excess);
    items
}

fn body<'a>(entries: impl Iterator<Item = &'a Value>) -> String {
    entries.map(|entry| jsonc::stringify(entry) + "\n").collect()
}

/// Whether `text` is [`body`] of `entries`, compared a line at a time rather than built whole.
fn holds(text: &str, entries: &[Value]) -> bool {
    let mut rest = text;
    entries.iter().all(|entry| {
        let next = rest.strip_prefix(jsonc::stringify(entry).as_str()).and_then(|rest| rest.strip_prefix('\n'));
        next.inspect(|next| rest = next).is_some()
    }) && rest.is_empty()
}

fn append_text(file: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(text.as_bytes())
}

use crate::cli_config::PromptHistoryScope;

/// `parsePromptHistory`.
/// Parses from the end, stopping once the history is full.
pub fn parse_history(text: &str) -> Vec<Value> {
    let mut bytes = 0;
    let mut within_caps = caps();
    let mut entries: Vec<Value> = text
        .rsplit('\n')
        .filter_map(|line| Some((line.len(), parse_prompt(serde_json::from_str(line).ok()?)?)))
        .filter(|(_, entry)| within_caps(entry))
        .take_while(|(size, _)| {
            let first = bytes == 0;
            bytes += size;
            first || bytes <= MAX_HISTORY_BYTES
        })
        .take(MAX_STORED_HISTORY_ENTRIES)
        .map(|(_, entry)| entry)
        .collect();
    entries.reverse();
    entries
}

fn metadata<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.get(key).and_then(Value::as_str)
}

/// Whether each entry, visited newest first, is within `MAX_HISTORY_ENTRIES` of its session and of its directory.
/// Unscoped entries (home drafts and older entries) form their own buckets. The per-scope cap keeps one busy session
/// or project from filling the whole stored history.
fn caps() -> impl FnMut(&Value) -> bool {
    let mut sessions: HashMap<Option<String>, usize> = HashMap::new();
    let mut directories: HashMap<Option<String>, usize> = HashMap::new();
    move |entry| {
        let session = sessions.entry(metadata(entry, "sessionID").map(str::to_owned)).or_insert(0);
        *session += 1;
        let directory = directories.entry(metadata(entry, "directory").map(str::to_owned)).or_insert(0);
        *directory += 1;
        *session <= MAX_HISTORY_ENTRIES && *directory <= MAX_HISTORY_ENTRIES
    }
}

/// `trimPromptHistory`.
fn trim_history(entries: Vec<Value>) -> Vec<Value> {
    let mut within_caps = caps();
    let mut kept: Vec<Value> = entries
        .into_iter()
        .rev()
        .filter(|entry| within_caps(entry))
        .take(MAX_STORED_HISTORY_ENTRIES)
        .collect();
    kept.reverse();
    kept
}

/// `isSamePrompt`: two entries equal apart from the session and directory they were sent from.
fn same_prompt(previous: &Value, next: &Value) -> bool {
    match (previous.as_object(), next.as_object()) {
        (Some(previous), Some(next)) => {
            let fields = |fields: &Map<String, Value>| {
                fields.keys().filter(|key| !matches!(key.as_str(), "sessionID" | "directory")).count()
            };
            fields(previous) == fields(next)
                && previous.iter().all(|(key, value)| {
                    matches!(key.as_str(), "sessionID" | "directory")
                        || next.get(key).is_some_and(|other| jsonc::same(value, other))
                })
        }
        _ => jsonc::same(previous, next),
    }
}

/// `usePromptHistory`: the prompt history and its cursor, in memory. [`save_history`] writes an
/// entry to the file.
#[derive(Debug, Default)]
pub struct History {
    entries: Vec<Value>,
}

impl History {
    /// Loads `<state>/prompt-history.jsonl` and, under the lock, rewrites it with its valid, retained
    /// entries when that changes it.
    pub fn load(state: &Path) -> Self {
        let file = history_file(state);
        let entries = load_healed(state, &file, parse_history);
        Self { entries: entries.unwrap_or_else(|| parse_history(&crate::read_lossy(&file).unwrap_or_default())) }
    }

    /// `entries(scope, sessionID, directory)`: the entries the composer recalls for that scope, in order, less each
    /// one repeating the one before it apart from where they were sent from, so a prompt sent again is recalled once.
    pub fn entries(&self, scope: PromptHistoryScope, session_id: Option<&str>, directory: Option<&str>) -> Vec<&Value> {
        let scoped: Vec<&Value> = match scope {
            PromptHistoryScope::Global => self.entries.iter().collect(),
            PromptHistoryScope::Session => self
                .entries
                .iter()
                .filter(|entry| session_id.is_some() && metadata(entry, "sessionID") == session_id)
                .collect(),
            PromptHistoryScope::Directory => self
                .entries
                .iter()
                .filter(|entry| directory.is_some() && metadata(entry, "directory") == directory)
                .collect(),
        };
        let mut entries: Vec<&Value> = Vec::with_capacity(scoped.len());
        for entry in scoped {
            if entries.last().is_some_and(|previous| same_prompt(previous, entry)) {
                continue;
            }
            entries.push(entry);
        }
        entries
    }

    /// Puts `next` in the place of the last entry equal to `entry`, or drops that entry when `next` repeats the one
    /// before it, as a recalled prompt sent again does once its files are kept.
    pub fn replace(&mut self, entry: &Value, next: Value) {
        let Some(index) = self.entries.iter().rposition(|known| known == entry) else { return };
        if index > 0 && jsonc::same(&self.entries[index - 1], &next) {
            self.entries.remove(index);
            return;
        }
        self.entries[index] = next;
    }

    /// `append(item)` in memory: skips a repeat of the last entry and trims to the limit. Returns whether the
    /// entry is new, so the caller saves it. Each prompt keeps its own place in the entries.
    pub fn append(&mut self, entry: Value) -> bool {
        if self.entries.last().is_some_and(|previous| jsonc::same(previous, &entry)) {
            return false;
        }
        self.entries.push(entry);
        self.entries = trim_history(std::mem::take(&mut self.entries));
        true
    }
}

/// `append(item)`'s write, under the `Flock` lock in `<state>/locks`: skips a repeat of the file's last
/// entry, else appends the line. It never rewrites the file, because the TypeScript TUI appends without
/// the lock and a rename can drop a line it is writing; [`History::load`] trims the file instead.
pub fn save_history(state: &Path, entry: &Value) -> Result<(), lock::Error> {
    let file = history_file(state);
    with_lock(state, &file, || {
        let previous = last_line(&file, TAIL_CHUNK, parse_prompt).ok().flatten();
        if !previous.is_some_and(|previous| jsonc::same(&previous, entry)) {
            append_text(&file, &(jsonc::stringify(entry) + "\n"))?;
        }
        Ok(())
    })
}

/// Reads `file` once under its lock, rewriting it with what `parse` keeps when that changes it, and returns what it
/// kept; `None` when the lock could not be taken.
fn load_healed(state: &Path, file: &Path, parse: impl Fn(&str) -> Vec<Value>) -> Option<Vec<Value>> {
    let mut kept = None;
    let healed = with_lock(state, file, || {
        rewrite(file, |text| {
            let entries = parse(text);
            let healed = (!entries.is_empty() && !holds(text, &entries)).then(|| body(entries.iter()));
            kept = Some(entries);
            healed
        })
    });
    if let Err(error) = healed {
        log::warn!("{}: {error}", file.display());
    }
    kept
}

fn history_file(state: &Path) -> PathBuf {
    state.join("prompt-history.jsonl")
}

fn with_lock<T>(state: &Path, file: &Path, f: impl FnOnce() -> io::Result<T>) -> Result<T, lock::Error> {
    lock::with_lock(&state.join("locks"), &file.to_string_lossy(), &lock::Options::default(), f)?
        .map_err(lock::Error::Io)
}

// How often [`rewrite`] reads again after another client changed the file under it.
const REWRITE_ATTEMPTS: usize = 5;

// Rewrites atomically from the current bytes, retrying if they changed during the edit. An unlocked writer can
// preserve both size and timestamp. Sync before renaming; a concurrent append through the old inode can still be
// lost between the final check and rename.
fn rewrite(file: &Path, mut change: impl FnMut(&str) -> Option<String>) -> io::Result<()> {
    for _ in 0..REWRITE_ATTEMPTS {
        let mut old = match fs::File::open(file) {
            Ok(old) => Some(old),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        if let Some(old) = old.as_mut() {
            old.read_to_end(&mut bytes)?;
        }
        let Some(next) = change(&String::from_utf8_lossy(&bytes)) else { return Ok(()) };
        let temp = PathBuf::from(format!("{}.{}.{}.tmp", file.display(), std::process::id(), crate::id::v4()));
        let replaced = write_synced(&temp, &next).and_then(|()| {
            if !unchanged(file, old.is_some().then_some(&bytes))? {
                return Ok(false);
            }
            opencode_util::busy::rename_synced(&temp, file).map(|()| true)
        });
        if !matches!(replaced, Ok(true)) {
            let _ = fs::remove_file(&temp);
        }
        if !replaced? {
            continue;
        }
        let mut late = Vec::new();
        if let Some(old) = old.as_mut() {
            old.read_to_end(&mut late)?;
        }
        if !late.is_empty() {
            append_text(file, &String::from_utf8_lossy(&late))?;
        }
        return Ok(());
    }
    Err(io::Error::other(format!("{} kept changing while it was rewritten", file.display())))
}

fn write_synced(file: &Path, text: &str) -> io::Result<()> {
    let mut new = fs::File::create(file)?;
    new.write_all(text.as_bytes())?;
    new.sync_all()
}

// Whether `file` still holds `read`, the bytes read before, or is still missing (`None`).
fn unchanged(file: &Path, read: Option<&Vec<u8>>) -> io::Result<bool> {
    match fs::read(file) {
        Ok(current) => Ok(read == Some(&current)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(read.is_none()),
        Err(error) => Err(error),
    }
}

// `Array.prototype.at`.
/// `parsePromptStash`: entries rebuilt as `{prompt, timestamp}`.
pub fn parse_stash(text: &str) -> Vec<Value> {
    let entries = lines(text)
        .filter_map(|mut entry| {
            let prompt = parse_prompt(entry.get_mut("prompt")?.take())?;
            let timestamp = entry.get_mut("timestamp").filter(|t| t.is_number())?.take();
            Some(json!({"prompt": prompt, "timestamp": timestamp}))
        })
        .collect();
    last(entries, MAX_STASH_ENTRIES)
}

/// `usePromptStash`'s load: under the lock, rewrites `<state>/prompt-stash.jsonl` with its valid, retained entries
/// when that changes it, and returns them.
pub fn load_stash(state: &Path) -> Vec<Value> {
    update_stash(state, |_| ()).map(|((), entries)| entries).unwrap_or_else(|error| {
        log::warn!("prompt-stash.jsonl: {error}");
        parse_stash(&crate::read_lossy(&stash_file(state)).unwrap_or_default())
    })
}

/// A stash entry, `{prompt, timestamp}`.
pub fn stash_entry(prompt: Value, now: i64) -> Value {
    json!({"prompt": prompt, "timestamp": now})
}

/// `push`'s write, under the lock: appends the entry to a well-formed file below the limit, so an older TypeScript
/// TUI's unlocked append cannot be lost to a rename; else rewrites the file with the newest 50, as `update` does.
/// Returns the entries the file then holds, and whether older ones went.
pub fn push_stash(state: &Path, entry: &Value) -> Result<(Vec<Value>, bool), lock::Error> {
    let file = stash_file(state);
    with_lock(state, &file, || {
        let text = match crate::read_lossy(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            text => text?,
        };
        let mut entries = parse_stash(&text);
        if entries.len() < MAX_STASH_ENTRIES && holds(&text, &entries) {
            append_text(&file, &(jsonc::stringify(entry) + "\n"))?;
            entries.push(entry.clone());
            return Ok((entries, false));
        }
        let trimmed = entries.len() == MAX_STASH_ENTRIES;
        change_stash(&file, |entries| entries.push(entry.clone())).map(|((), entries)| (entries, trimmed))
    })
}

/// `usePromptStash`'s `update`, under the lock: `edit` changes the entries the file holds now, never a cached list,
/// so another terminal's entries stay. Keeps the newest 50 and returns what `edit` returned with them.
pub fn update_stash<T>(state: &Path, edit: impl FnMut(&mut Vec<Value>) -> T) -> Result<(T, Vec<Value>), lock::Error> {
    let file = stash_file(state);
    with_lock(state, &file, || change_stash(&file, edit))
}

/// `remove`'s edit: takes the newest entry equal to `entry`; `None` when another terminal took it first.
pub fn take_stash(entries: &mut Vec<Value>, entry: &Value) -> Option<Value> {
    let index = entries.iter().rposition(|item| jsonc::same(item, entry))?;
    Some(entries.remove(index))
}

// Rewrites `file` when `edit` and the limit change what it holds. A rewrite another writer forced to run again edits
// the new text, and its result is the one returned.
fn change_stash<T>(file: &Path, mut edit: impl FnMut(&mut Vec<Value>) -> T) -> io::Result<(T, Vec<Value>)> {
    let mut result = None;
    rewrite(file, |text| {
        let mut entries = parse_stash(text);
        let value = edit(&mut entries);
        let entries = last(entries, MAX_STASH_ENTRIES);
        let next = (!holds(text, &entries)).then(|| body(entries.iter()));
        result = Some((value, entries));
        next
    })?;
    result.ok_or_else(|| io::Error::other("prompt-stash.jsonl was not read"))
}

fn stash_file(state: &Path) -> PathBuf {
    state.join("prompt-stash.jsonl")
}

/// One `frecency.jsonl` entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visit {
    pub frequency: f64,
    pub last_open: f64,
}

/// `parseFrecency`: the latest line per path, newest first, at most 1000. Lines are kept as written.
pub fn parse_frecency(text: &str) -> Vec<Value> {
    let mut latest: IndexMap<String, Value> = IndexMap::new();
    for entry in lines(text) {
        if let Some(path) = entry.get("path").and_then(Value::as_str) {
            latest.insert(path.to_string(), entry);
        }
    }
    let mut entries: Vec<Value> = latest.into_values().collect();
    entries.sort_by(|a, b| last_open(b).total_cmp(&last_open(a)));
    entries.truncate(MAX_FRECENCY_ENTRIES);
    entries
}

fn last_open(entry: &Value) -> f64 {
    entry.get("lastOpen").and_then(Value::as_f64).unwrap_or(f64::NAN)
}

/// `useFrecency`: how often and how recently files were opened, by absolute path, in memory.
/// [`save_frecency`] writes a visit to the file.
#[derive(Debug)]
pub struct Frecency {
    state: PathBuf,
    cwd: PathBuf,
    data: IndexMap<String, Visit>,
}

impl Frecency {
    /// Loads `<state>/frecency.jsonl` and, under the lock, rewrites it with one line per path, the
    /// newest 1000, when that changes it.
    pub fn load(state: &Path, cwd: &Path) -> Self {
        let file = frecency_file(state);
        let data = load_healed(state, &file, parse_frecency)
            .unwrap_or_else(|| parse_frecency(&crate::read_lossy(&file).unwrap_or_default()))
            .iter()
            .filter_map(|entry| Some((entry.get("path")?.as_str()?.to_string(), visit(entry)?)))
            .collect();
        Self { state: state.to_path_buf(), cwd: cwd.to_path_buf(), data }
    }

    pub fn data(&self) -> &IndexMap<String, Visit> {
        &self.data
    }

    pub fn score(&self, path: &str, now: i64) -> f64 {
        self.data
            .get(&resolve(Flavor::NATIVE, &self.cwd, path))
            .map_or(0.0, |visit| visit.frequency / (1.0 + (now as f64 - visit.last_open) / 86_400_000.0))
    }

    pub fn update(&mut self, path: &str, now: i64) {
        match save_frecency(&self.state, &self.cwd, path, now) {
            Ok((path, visit)) => self.record(path, visit),
            Err(error) => log::warn!("frecency.jsonl: {error}"),
        }
    }

    /// Puts a visit [`save_frecency`] wrote in memory, keeping the newest 1000 paths.
    pub fn record(&mut self, path: String, visit: Visit) {
        self.data.insert(path, visit);
        if self.data.len() <= MAX_FRECENCY_ENTRIES {
            return;
        }
        self.data.sort_by(|_, a, _, b| b.last_open.total_cmp(&a.last_open));
        self.data.truncate(MAX_FRECENCY_ENTRIES);
    }
}

/// `updateFrecency(path)`'s write at the time `now`, under the lock: counts one more than the file's
/// latest line for the path, which another client may have written since the load, and appends the
/// line. It never trims; [`Frecency::load`] does. Returns the absolute path and its visit.
pub fn save_frecency(state: &Path, cwd: &Path, path: &str, now: i64) -> Result<(String, Visit), lock::Error> {
    let file = frecency_file(state);
    let path = resolve(Flavor::NATIVE, cwd, path);
    let visit = with_lock(state, &file, || {
        let frequency = last_line(&file, TAIL_CHUNK, |entry| {
            (entry.get("path").and_then(Value::as_str) == Some(&path)).then_some(entry)
        })
        .ok()
        .flatten()
        .and_then(|entry| visit(&entry))
        .map_or(0.0, |visit| visit.frequency);
        let visit = Visit { frequency: frequency + 1.0, last_open: now as f64 };
        append_text(&file, &(line(&path, &visit) + "\n"))?;
        Ok(visit)
    })?;
    Ok((path, visit))
}

fn frecency_file(state: &Path) -> PathBuf {
    state.join("frecency.jsonl")
}

fn visit(entry: &Value) -> Option<Visit> {
    Some(Visit { frequency: entry.get("frequency")?.as_f64()?, last_open: entry.get("lastOpen")?.as_f64()? })
}

fn line(path: &str, visit: &Visit) -> String {
    let mut map = Map::new();
    map.insert("path".into(), Value::String(path.into()));
    map.insert("frequency".into(), jsonc::number(visit.frequency));
    map.insert("lastOpen".into(), jsonc::number(visit.last_open));
    jsonc::stringify(&Value::Object(map))
}

// `path.resolve(cwd, path)` by the rules of `flavor`: on Windows `\` separates and a rooted cwd without a drive takes
// the working directory's, as TypeScript records the path.
fn resolve(flavor: Flavor, cwd: &Path, path: &str) -> String {
    flavor.resolve(&[&cwd.to_string_lossy(), path])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str) -> Value {
        json!({"text": text, "pasted": [], "extra": 1})
    }

    #[test]
    fn history_heals_and_appends() {
        let state = opencode_util::temp::tempdir().unwrap();
        let file = state.path().join("prompt-history.jsonl");
        fs::write(&file, "{\"text\":\"a\",\"pasted\":[]}\nbroken\n{\"text\":1}\n").unwrap();
        let mut history = History::load(state.path());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"text\":\"a\",\"pasted\":[]}\n");
        assert!(history.append(prompt("b")));
        assert!(!history.append(prompt("b")));
        assert_eq!(
            history.entries(PromptHistoryScope::Global, None, None),
            [&json!({"text": "a", "pasted": []}), &prompt("b")]
        );
        for index in 0..60 {
            history.append(prompt(&index.to_string()));
        }
        assert_eq!(
            history.entries(PromptHistoryScope::Global, None, None).len(),
            MAX_HISTORY_ENTRIES
        );
    }

    fn sent(text: &str, session: &str, directory: &str) -> Value {
        json!({"text": text, "pasted": [], "sessionID": session, "directory": directory})
    }

    fn texts<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Vec<&'a str> {
        entries.into_iter().filter_map(|entry| entry["text"].as_str()).collect()
    }

    #[test]
    fn a_session_recalls_its_own_entries_a_directory_its_projects_and_global_every_one() {
        let mut history = History::default();
        history.append(sent("a-one", "ses_a", "/proj/a"));
        history.append(sent("a-one", "ses_c", "/proj/a"));
        history.append(sent("b-one", "ses_b", "/proj/b"));
        history.append(sent("a-two", "ses_c", "/proj/a"));
        history.append(prompt("home"));
        let session = |id: &str| history.entries(PromptHistoryScope::Session, Some(id), None);
        let directory = |dir: &str| history.entries(PromptHistoryScope::Directory, None, Some(dir));
        assert_eq!(texts(session("ses_a")), ["a-one"]);
        assert_eq!(texts(session("ses_b")), ["b-one"]);
        assert_eq!(texts(directory("/proj/a")), ["a-one", "a-two"]);
        assert_eq!(
            texts(history.entries(PromptHistoryScope::Global, None, None)),
            ["a-one", "b-one", "a-two", "home"]
        );
    }

    #[test]
    fn a_busy_session_or_project_does_not_evict_another_scope() {
        let mut history = History::default();
        history.append(sent("a-only", "ses_a", "/proj/a"));
        for index in 0..MAX_HISTORY_ENTRIES + 5 {
            history.append(sent(&format!("b-{index}"), "ses_b", "/proj/b"));
        }
        assert_eq!(
            texts(history.entries(PromptHistoryScope::Session, Some("ses_a"), None)),
            ["a-only"]
        );
        let busy = texts(history.entries(PromptHistoryScope::Session, Some("ses_b"), None));
        assert_eq!((busy.len(), busy[0]), (MAX_HISTORY_ENTRIES, "b-5"));
        assert_eq!(
            texts(history.entries(PromptHistoryScope::Directory, None, Some("/proj/a"))),
            ["a-only"]
        );
    }

    #[test]
    fn retention_keeps_each_scope_newest_within_the_stored_limit() {
        let sessions = MAX_STORED_HISTORY_ENTRIES / MAX_HISTORY_ENTRIES + 1;
        let text: String = (0..sessions)
            .flat_map(|session| {
                (0..=MAX_HISTORY_ENTRIES).map(move |index| {
                    jsonc::stringify(&sent(
                        &format!("{session}-{index}"),
                        &format!("ses_{session}"),
                        &format!("/proj/{session}"),
                    ))
                })
            })
            .map(|line| line + "\n")
            .collect();
        let result = parse_history(&text);
        assert_eq!(result.len(), MAX_STORED_HISTORY_ENTRIES);
        assert_eq!(result[0], sent("1-1", "ses_1", "/proj/1"));
        let newest = sessions - 1;
        assert_eq!(
            result.last(),
            Some(&sent(
                &format!("{newest}-{MAX_HISTORY_ENTRIES}"),
                &format!("ses_{newest}"),
                &format!("/proj/{newest}")
            ))
        );
        assert_eq!(
            result
                .iter()
                .filter(|entry| entry["sessionID"] == "ses_1")
                .count(),
            MAX_HISTORY_ENTRIES
        );
    }

    #[test]
    fn a_save_skips_a_repeat_of_the_files_last_line() {
        let state = opencode_util::temp::tempdir().unwrap();
        let (a, b) = (sent("sent", "ses_a", "/proj/a"), sent("sent", "ses_b", "/proj/b"));
        for entry in [&a, &a, &b, &a, &prompt("sent")] {
            save_history(state.path(), entry).unwrap();
        }
        let saved = parse_history(&fs::read_to_string(state.path().join("prompt-history.jsonl")).unwrap());
        assert_eq!(saved, [a.clone(), b, a, prompt("sent")]);
    }

    #[test]
    fn last_line_reads_backwards_like_lines() {
        let state = opencode_util::temp::tempdir().unwrap();
        let file = state.path().join("lines.jsonl");
        let texts = [
            "",
            "\n\n",
            "{\"text\":\"a\",\"pasted\":[]}\n",
            "{\"text\":\"a\",\"pasted\":[]}",
            "{\"text\":\"a\",\"pasted\":[]}\n{\"text\":\"é😀 long enough to split\",\"pasted\":[1]}\r\nbroken\n{\"text\":1}\n\n",
            "broken\n{\"text\":\"b\",\"pasted\":[]}\n{\"text\":\"c\",\"pasted\":[]}\n{\"x\n",
            "{\"text\":\"\u{ff}\",\"pasted\":[]}\n\u{ff}\n",
        ];
        for text in texts {
            fs::write(&file, text).unwrap();
            let expected = lines(text).filter(is_prompt).last();
            for chunk in 1..=text.len() as u64 + 1 {
                let found = last_line(&file, chunk, |entry| is_prompt(&entry).then_some(entry)).unwrap();
                assert_eq!(found, expected, "{text:?} in pieces of {chunk}");
            }
        }
        assert_eq!(last_line(&state.path().join("missing"), 4, Some).unwrap(), None);
    }

    #[test]
    fn a_failed_append_is_an_error() {
        let state = opencode_util::temp::tempdir().unwrap();
        for name in ["prompt-stash.jsonl", "prompt-history.jsonl", "frecency.jsonl"] {
            fs::create_dir(state.path().join(name)).unwrap();
        }
        assert!(push_stash(state.path(), &stash_entry(prompt("a"), 1)).is_err());
        assert!(save_history(state.path(), &prompt("a")).is_err());
        assert!(save_frecency(state.path(), Path::new("/w"), "a", 1).is_err());
    }

    // Every change works on what the file holds (#70886): another terminal's entry is the newest a pop takes, an entry
    // already taken is `None`, and the file keeps the newest 50, appending until then.
    #[test]
    fn stash_changes_follow_the_file() {
        let state = opencode_util::temp::tempdir().unwrap();
        let file = state.path().join("prompt-stash.jsonl");
        for n in 1..=60 {
            let (entries, trimmed) = push_stash(state.path(), &stash_entry(prompt(&n.to_string()), n)).unwrap();
            assert_eq!((entries.len(), trimmed), (n.min(50) as usize, n > 50));
            assert_eq!(parse_stash(&fs::read_to_string(&file).unwrap()), entries);
        }
        ts_stash(&file, "ts", 61);
        let (popped, entries) = update_stash(state.path(), Vec::pop).unwrap();
        assert_eq!(popped.unwrap()["prompt"]["text"], "ts");
        let oldest = entries[0].clone();
        assert_eq!(update_stash(state.path(), |entries| take_stash(entries, &oldest)).unwrap().0, Some(oldest.clone()));
        assert_eq!(update_stash(state.path(), |entries| take_stash(entries, &oldest)).unwrap().0, None);
        assert_eq!(stash_texts(&file), (13..=60).map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(fs::read_to_string(&file).unwrap(), body(load_stash(state.path()).iter()));
    }

    /// The TypeScript TUI's `push`: one appended line, without the lock.
    fn ts_stash(file: &Path, text: &str, timestamp: i64) {
        append_text(
            file,
            &format!(
                "{{\"prompt\":{{\"text\":\"{text}\",\"files\":[],\"agents\":[],\"skills\":[],\"pasted\":[]}},\"timestamp\":{timestamp}}}\n"
            ),
        )
        .unwrap();
    }

    fn stash_texts(file: &Path) -> Vec<String> {
        parse_stash(&fs::read_to_string(file).unwrap())
            .iter()
            .map(|entry| entry["prompt"]["text"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The TypeScript TUI rewrites the file from memory, without the lock, between this client's read
    /// and its replace: the change is made again against what the file now holds.
    #[test]
    fn a_rewrite_redoes_its_change_when_another_client_rewrote_the_file() {
        let state = opencode_util::temp::tempdir().unwrap();
        let file = state.path().join("prompt-stash.jsonl");
        ts_stash(&file, "a", 1);
        ts_stash(&file, "b", 2);
        let ts = fs::read_to_string(&file).unwrap().replace("\"b\"", "\"c\"").replace(":2}", ":3}");
        let mut reads = Vec::new();
        rewrite(&file, |text| {
            reads.push(text.to_owned());
            if reads.len() == 1 {
                // TS pops `b` and stashes `c`: `writeText` truncates and writes its list.
                fs::write(&file, &ts).unwrap();
            }
            let mut entries = parse_stash(text);
            entries.retain(|entry| entry["prompt"]["text"] != "a");
            Some(body(entries.iter()))
        })
        .unwrap();
        assert_eq!(reads.len(), 2);
        assert_eq!(stash_texts(&file), ["c"]);
    }

    #[test]
    fn frecency_paths_resolve_like_path_resolve() {
        let (p, w) = (Flavor::Posix, Flavor::Windows);
        // `path.posix.resolve(cwd, path)` and `path.win32.resolve(cwd, path)`.
        for (flavor, cwd, path, expected) in [
            (p, "/project", "src/main.rs", "/project/src/main.rs"),
            (p, "/project", "../x/./y.rs", "/x/y.rs"),
            (p, "/project", "/abs/z.rs", "/abs/z.rs"),
            (p, "/", "../..", "/"),
            (w, "C:\\project", "src/main.rs", "C:\\project\\src\\main.rs"),
            (w, "C:\\project", "..\\x/./y.rs", "C:\\x\\y.rs"),
            (w, "C:\\project", "D:/abs/z.rs", "D:\\abs\\z.rs"),
            (w, "C:\\project", "\\abs\\z.rs", "C:\\abs\\z.rs"),
            (w, "\\\\srv\\share\\p", "..\\..\\q.rs", "\\\\srv\\share\\q.rs"),
            (w, "c:/Project/", "src\\main.rs", "c:\\Project\\src\\main.rs"),
        ] {
            assert_eq!(resolve(flavor, Path::new(cwd), path), expected, "{flavor:?} {cwd} {path}");
        }
    }
}
