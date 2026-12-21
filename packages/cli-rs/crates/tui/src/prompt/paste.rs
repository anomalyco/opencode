//! Clipboard and terminal pastes, including collapsed text and file attachments.

use std::collections::VecDeque;

use opencode_local::cli_config::PromptPaste;
use opencode_tui_ui::prompt_input;
use opencode_tui_ui::prompt_input::paste::{Content, content};
use opentui::input::strip_ansi_sequences;
use opentui::native::ClipboardOutcome;
use serde_json::Map;

use super::attach::{self, Resolved};
use super::autocomplete::parse::measure;
use super::autocomplete::parts::{self, Kind};
use super::editor::{Inner, Mode};

use crate::prelude::*;

/// Pastes waiting while one reads files or the clipboard.
const MAX_QUEUED: usize = 16;

/// The prompt's pastes, in order.
#[derive(Default)]
pub struct Queue {
    jobs: RefCell<VecDeque<Job>>,
    busy: Cell<bool>,
}

pub(super) enum Job {
    Text(String),
    Clipboard,
    /// `prompt.stash` and `prompt.stash.pop` wait their turn too, as TS runs them through `enqueuePaste`.
    Stash,
    StashPop,
}

/// What the prompt looked like when a paste started (`enqueuePaste`'s `before`).
pub(super) struct Before {
    mode: Mode,
    text: String,
}

impl Before {
    fn of(prompt: &Inner) -> Self {
        Self { mode: prompt.mode.get(), text: prompt.textarea.text() }
    }

    pub(super) fn changed(&self, prompt: &Inner) -> bool {
        prompt.mode.get() != self.mode || prompt.textarea.text() != self.text
    }
}

pub fn connect(inner: &Rc<Inner>) {
    let weak = Rc::downgrade(inner);
    inner.textarea.on_paste(bind!(weak, |prompt, cx, text| {
        // Inserted here, after the file check, not by the textarea.
        cx.prevent_default();
        cx.stop_propagation();
        if let Some(tui) = prompt.tui.upgrade()
            && tui.router.paste(&*tui, text, opencode_plugin::interact::Pasted::Composer)
        {
            return;
        }
        if text.is_empty() {
            from_clipboard(&prompt);
            return;
        }
        enqueue(&prompt, Job::Text(unix_lines(text.to_owned())));
    }));
    // Losing composer focus ends its plugin mode and any pointer capture started there.
    let (tui, id) = (inner.tui.clone(), inner.textarea.id());
    inner.textarea.on_focus(move |_, focused| {
        if let (false, Some(tui)) = (focused, tui.upgrade()) {
            tui.router.blurred(id);
        }
    });
    let weak = Rc::downgrade(inner);
    inner.textarea.on_mouse(move |cx, event| {
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        // After the textarea moved its cursor to the click.
        cx.app().defer(bind!(weak, |prompt, cx| {
            let cursor = prompt.textarea.cursor_offset();
            let mark = prompt
                .textarea
                .extmarks_at(cursor)
                .into_iter()
                .find(|mark| matches!(prompt.parts.get(mark.id), Some((Kind::Pasted, _))));
            // End the press selection so release does not trigger copy-on-select.
            if mark.is_some_and(|mark| expand(&prompt, mark.id)) {
                cx.app().clear_selection();
            }
        }));
    });
}

pub fn from_clipboard(prompt: &Rc<Inner>) {
    enqueue(prompt, Job::Clipboard);
}

pub(super) fn enqueue(prompt: &Rc<Inner>, job: Job) {
    {
        let mut jobs = prompt.paste.jobs.borrow_mut();
        if jobs.len() >= MAX_QUEUED {
            log::warn!("paste dropped: {MAX_QUEUED} pastes are waiting");
            return;
        }
        jobs.push_back(job);
    }
    next(prompt);
}

fn next(prompt: &Rc<Inner>) {
    if prompt.paste.busy.get() {
        return;
    }
    let Some(job) = prompt.paste.jobs.borrow_mut().pop_front() else { return };
    prompt.paste.busy.set(true);
    let before = Before::of(prompt);
    match job {
        Job::Text(text) => paste_input_text(prompt, text, before),
        Job::Stash => super::stash::save(prompt, before),
        Job::StashPop => super::stash::restore(prompt, before),
        Job::Clipboard => {
            read_clipboard(
                &prompt.app,
                bind!(prompt, |prompt, outcome| {
                    match content(outcome) {
                        Err(message) => {
                            error(&prompt, &message);
                            finish(&prompt);
                        }
                        Ok(_) if before.changed(&prompt) => finish(&prompt),
                        Ok(Some(Content::Image { mime, data })) => {
                            let uri = format!("data:{mime};base64,{data}");
                            if let Err(message) = attachment(&prompt, &uri, Some("clipboard"), None) {
                                error(&prompt, &message);
                            }
                            finish(&prompt);
                        }
                        Ok(Some(Content::Text(text))) => paste_input_text(&prompt, text, before),
                        Ok(None) => finish(&prompt),
                    }
                }),
            );
        }
    }
}

pub(super) fn finish(prompt: &Rc<Inner>) {
    prompt.paste.busy.set(false);
    next(prompt);
}

fn error(prompt: &Inner, message: &str) {
    if let Some(tui) = prompt.tui.upgrade() {
        tui.toasts.error(message.to_owned());
    }
}

/// Reads the clipboard, or a test sink's queued outcome while one is capturing.
fn read_clipboard(app: &App, done: impl FnOnce(ClipboardOutcome) + 'static) {
    if let Some(sink) = crate::features::links::testing::sink() {
        let outcome = sink.clipboard.borrow_mut().pop_front().unwrap_or(ClipboardOutcome::Empty);
        app.defer(move |_| done(outcome));
        return;
    }
    app.read_clipboard_as(&["image/png", "text/plain"], move |_, outcome| done(outcome));
}

/// `text` with each CRLF and lone CR as LF, in one pass, and moved through untouched when it has neither.
fn unix_lines(text: String) -> String {
    if !text.contains('\r') {
        return text;
    }
    let mut pieces = text.split('\r');
    let mut out = String::with_capacity(text.len());
    out.push_str(pieces.next().unwrap_or_default());
    for piece in pieces {
        out.push('\n');
        out.push_str(piece.strip_prefix('\n').unwrap_or(piece));
    }
    out
}

fn paste_input_text(prompt: &Rc<Inner>, text: String, before: Before) {
    // Only an escape or a C1 control starts a sequence `strip_ansi_sequences` removes.
    let escaped =
        ['\x1b', '\u{90}', '\u{98}', '\u{9b}', '\u{9d}', '\u{9e}', '\u{9f}'].iter().any(|c| text.contains(*c));
    let normalized = unix_lines(if escaped { strip_ansi_sequences(&text) } else { text });
    let pasted = normalized.trim();
    let windows = cfg!(windows);
    let video = prompt.tui.upgrade().is_some_and(|tui| tui.rich_media());
    if !attach::may_attach(pasted, windows, video) {
        insert(prompt, &normalized, pasted);
        finish(prompt);
        return;
    }
    let input = pasted.to_owned();
    prompt.app.spawn(
        async move {
            tokio::task::spawn_blocking(move || {
                let resolved = attach::resolve(&input, windows, video);
                let oversized =
                    resolved.is_none().then(|| video.then(|| attach::oversized_video(&input, windows))).flatten();
                (resolved, oversized.flatten())
            })
            .await
            .unwrap_or_default()
        },
        bind!(prompt, |prompt, _, (resolved, oversized)| {
            if before.changed(&prompt) {
                finish(&prompt);
                return;
            }
            if let (Some(file), Some(tui)) = (oversized, prompt.tui.upgrade()) {
                let name = std::path::Path::new(&file).file_name().map(|name| name.to_string_lossy().into_owned());
                let message = format!(
                    "{} is over the attachment size limit, so its path was pasted as text",
                    name.unwrap_or(file)
                );
                tui.toasts.show(ToastOptions::new(Variant::Warning, message));
            }
            match resolved {
                Some(resolved) => {
                    for file in resolved {
                        let result = match file {
                            Resolved::Text { content, filename } => {
                                let name = if filename.is_empty() { "image" } else { &filename };
                                paste_text(&prompt, &content, &format!("[SVG: {name}]"));
                                Ok(())
                            }
                            Resolved::File { uri, filename, path } => {
                                attachment(&prompt, &uri, Some(&filename), Some(&path))
                            }
                        };
                        if let Err(message) = result {
                            error(&prompt, &message);
                        }
                    }
                }
                None => insert(&prompt, &normalized, normalized.trim()),
            }
            finish(&prompt);
        }),
    );
}

fn insert(prompt: &Inner, normalized: &str, pasted: &str) {
    let lines = pasted.matches('\n').count() + 1;
    let compact = prompt
        .tui
        .upgrade()
        .is_none_or(|tui| tui.settings.info().prompt.and_then(|prompt| prompt.paste) != Some(PromptPaste::Full));
    // Count UTF-16 units for the paste threshold.
    if (lines >= 3 || pasted.encode_utf16().count() > 150) && compact {
        // The same text pasted right after its mark expands it.
        let cursor = prompt.textarea.cursor_offset();
        let repeat = prompt.textarea.extmarks().into_iter().find(|mark| {
            (mark.end == cursor || mark.end + 1 == cursor)
                && prompt.parts.get(mark.id).is_some_and(|(kind, index)| {
                    kind == Kind::Pasted && prompt.prompt.borrow()["pasted"][index]["text"].as_str() == Some(pasted)
                })
        });
        if let Some(mark) = repeat
            && expand(prompt, mark.id)
        {
            return;
        }
        paste_text(prompt, pasted, &format!("[Pasted ~{lines} lines]"));
        return;
    }
    prompt.textarea.insert(normalized);
}

fn paste_text(prompt: &Inner, text: &str, label: &str) {
    let textarea = &prompt.textarea;
    clear_selection(textarea);
    let start = textarea.cursor_offset();
    textarea.insert(format!("{label} "));
    let end = prompt_input::after(textarea, start, label);
    let mark = textarea.add_extmark(start..end, parts::styled(prompt, "extmark.paste"));
    let mut info = prompt.prompt.borrow_mut();
    info["text"] = Value::String(textarea.text());
    if !info["pasted"].is_array() {
        info["pasted"] = json!([]);
    }
    let Some(pasted) = info["pasted"].as_array_mut() else { return };
    pasted.push(json!({ "text": text, "source": { "start": start, "end": end, "text": label } }));
    prompt.parts.track(mark, Kind::Pasted, pasted.len() - 1);
}

fn attachment(prompt: &Inner, uri: &str, filename: Option<&str>, path: Option<&str>) -> Result<(), String> {
    let files = prompt.prompt.borrow()["files"].as_array().cloned().unwrap_or_default();
    let label = attach::label(&files, uri, filename)?;
    let textarea = &prompt.textarea;
    clear_selection(textarea);
    let start = textarea.cursor_offset();
    textarea.insert(format!("{label} "));
    let end = prompt_input::after(textarea, start, &label);
    let mark = textarea.add_extmark(start..end, parts::styled(prompt, "extmark.paste"));
    let mut part = Map::new();
    part.insert("uri".into(), uri.into());
    if let Some(name) = filename {
        part.insert("name".into(), name.into());
    }
    if let Some(path) = path {
        part.insert("path".into(), path.into());
    }
    part.insert("mention".into(), json!({ "start": start, "end": end, "text": label }));
    {
        let mut info = prompt.prompt.borrow_mut();
        info["text"] = Value::String(textarea.text());
        if !info["files"].is_array() {
            info["files"] = json!([]);
        }
        if let Some(files) = info["files"].as_array_mut() {
            files.push(Value::Object(part));
            prompt.parts.track(mark, Kind::File, files.len() - 1);
        }
    }
    prompt.parts_changed();
    Ok(())
}

/// Deletes the selection an insert would replace, so that the cursor is where the label lands. TS takes the cursor
/// first and marks the wrong text when a selection ends after the cursor.
fn clear_selection(textarea: &Textarea) {
    if textarea.view().selection().ok().flatten().is_some() {
        textarea.perform(EditorAction::Backspace);
    }
}

fn expand(prompt: &Inner, mark: opentui::widget::ExtmarkId) -> bool {
    let textarea = &prompt.textarea;
    let Some(extmark) = textarea.extmark(mark) else { return false };
    let Some((Kind::Pasted, index)) = prompt.parts.get(mark) else { return false };
    let Some(text) = prompt.prompt.borrow()["pasted"][index]["text"].as_str().map(str::to_owned) else { return false };
    // The edit removes the mark, so undo brings it back with the label.
    parts::replace(textarea, extmark.start, extmark.end, &text);
    true
}

pub fn expanded_text(prompt: &Inner) -> String {
    let textarea = &prompt.textarea;
    let info = prompt.prompt.borrow();
    let index = |offset| prompt_input::index_at(textarea, offset);
    let ranges = textarea
        .extmarks()
        .into_iter()
        .filter_map(|mark| match prompt.parts.get(mark.id)? {
            (Kind::Pasted, at) => {
                Some((index(mark.start), index(mark.end), info["pasted"][at]["text"].as_str()?.to_owned()))
            }
            _ => None,
        })
        .collect();
    expand_tracked(&textarea.text(), ranges)
}

/// The text a copy of the mouse selection puts on the clipboard: with the prompt focused, its paste labels
/// become their text (the prompt textarea's `getClipboardText`). A selection inside the prompt expands the pastes
/// it holds by offset, so a repeated label maps to its own paste.
pub fn clipboard_text(tui: &crate::app::Tui, text: &str) -> String {
    let Some(prompt) = tui.prompt.current.borrow().upgrade() else { return text.to_owned() };
    if !prompt.focused() {
        return text.to_owned();
    }
    let textarea = &prompt.textarea;
    let range = textarea.view().selection().ok().flatten();
    let info = prompt.prompt.borrow();
    let Some((start, end)) = range.filter(|_| text == textarea.selected_text()) else {
        return expand_placeholders(text, info["pasted"].as_array().map(Vec::as_slice).unwrap_or_default());
    };
    // Byte indices in `text`, which is the textarea's text from `start`.
    let base = prompt_input::index_at(textarea, start);
    let index = |offset| prompt_input::index_at(textarea, offset) - base;
    let ranges = textarea
        .extmarks()
        .into_iter()
        .filter(|mark| mark.start >= start && mark.end <= end)
        .filter_map(|mark| match prompt.parts.get(mark.id)? {
            (Kind::Pasted, at) => {
                Some((index(mark.start), index(mark.end), info["pasted"][at]["text"].as_str()?.to_owned()))
            }
            _ => None,
        })
        .collect();
    expand_tracked(text, ranges)
}

/// `expandPastedTextPlaceholders`: each paste's label, found in order of where the paste sits, becomes its
/// text.
fn expand_placeholders(text: &str, pasted: &[Value]) -> String {
    let mut parts: Vec<&Value> = pasted.iter().collect();
    parts.sort_by(|a, b| {
        let start = |part: &Value| part["source"]["start"].as_f64().unwrap_or(0.0);
        start(a).total_cmp(&start(b))
    });
    let mut cursor = 0;
    let mut result = String::new();
    for part in parts {
        let (Some(label), Some(content)) = (part["source"]["text"].as_str(), part["text"].as_str()) else { continue };
        let Some(index) = text[cursor..].find(label).map(|index| index + cursor) else { continue };
        result.push_str(&text[cursor..index]);
        result.push_str(content);
        cursor = index + label.len();
    }
    result + &text[cursor..]
}

/// `expandPromptInputPastedText`: the prompt with its pastes' text in place, and the mentions after
/// each paste moved by the length it gained, for the external editor. `index` gives the byte index of an offset in
/// the prompt's text, from the buffer that shows it; the pasted text is in no buffer, so [`measure`] counts it.
pub fn expand_prompt(app: &App, prompt: &Value, index: impl Fn(u32) -> usize) -> Value {
    let ranges: Vec<(u32, u32, String)> = prompt["pasted"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|part| {
            let offset = |key: &str| part["source"][key].as_f64().map(|value| value as u32);
            Some((offset("start")?, offset("end")?, part["text"].as_str()?.to_owned()))
        })
        .collect();
    let mut next = prompt.clone();
    for key in ["files", "agents", "skills"] {
        let Some(list) = next[key].as_array_mut() else { continue };
        for part in list {
            let Some(start) = part["mention"]["start"].as_f64() else { continue };
            let shift: i64 = ranges
                .iter()
                .filter(|(_, end, _)| f64::from(*end) <= start)
                .map(|(start, end, text)| i64::from(measure(app, text)) - i64::from(end - start))
                .sum();
            for edge in ["start", "end"] {
                if let Some(value) = part["mention"][edge].as_f64() {
                    part["mention"][edge] = json!(value as i64 + shift);
                }
            }
        }
    }
    let text = prompt["text"].as_str().unwrap_or_default();
    let ranges = ranges.into_iter().map(|(start, end, part)| (index(start), index(end), part)).collect();
    next["text"] = Value::String(expand_tracked(text, ranges));
    next
}

/// Replaces each `(start, end)` byte range of `text` with its text, right to left so earlier indices
/// stay valid.
fn expand_tracked(text: &str, mut ranges: Vec<(usize, usize, String)>) -> String {
    ranges.sort_by_key(|range| std::cmp::Reverse(range.0));
    ranges
        .into_iter()
        .fold(text.to_owned(), |result, (start, end, part)| format!("{}{part}{}", &result[..start], &result[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_labels_become_their_text_in_paste_order() {
        let pasted = [
            json!({ "text": "B", "source": { "start": 20, "text": "[Pasted ~3 lines]" } }),
            json!({ "text": "A", "source": { "start": 0, "text": "[Pasted ~3 lines]" } }),
            json!({ "text": "gone", "source": { "start": 40, "text": "[Pasted ~9 lines]" } }),
        ];
        assert_eq!(expand_placeholders("[Pasted ~3 lines] and [Pasted ~3 lines]!", &pasted), "A and B!");
        assert_eq!(expand_placeholders("plain", &pasted), "plain");
    }

    #[test]
    fn the_editor_sees_pastes_expanded_and_mentions_moved() {
        let prompt = json!({
            "text": "[Pasted ~3 lines] see @a.ts",
            "pasted": [{ "text": "x\ny\nz", "source": { "start": 0, "end": 17, "text": "[Pasted ~3 lines]" } }],
            "files": [{ "uri": "file:///a.ts", "mention": { "start": 22, "end": 27, "text": "@a.ts" } }],
            "agents": [],
        });
        let expanded = expand_prompt(&opentui::testing::TestApp::new(10, 2), &prompt, |offset| offset as usize);
        assert_eq!(expanded["text"], "x\ny\nz see @a.ts");
        assert_eq!(expanded["files"][0]["mention"]["start"], 10);
        assert_eq!(expanded["files"][0]["mention"]["end"], 15);
    }
}
