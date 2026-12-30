//! Atomic prompt extmarks for file, agent, and skill mentions.

use opencode_api::generated::{PromptAgentAttachment, PromptInputSkillAttachment};
use opentui::widget::{ExtmarkId, ExtmarkOptions};

use opencode_tui_ui::prompt_input;

use crate::prelude::*;
use crate::prompt::editor::Inner;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Agent,
    Skill,
    Pasted,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::File, Kind::Agent, Kind::Skill, Kind::Pasted];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Kind::File => "files",
            Kind::Agent => "agents",
            Kind::Skill => "skills",
            Kind::Pasted => "pasted",
        }
    }

    fn scope(self) -> &'static str {
        match self {
            Kind::File => "extmark.file",
            Kind::Agent => "extmark.agent",
            Kind::Skill => "extmark.skill",
            Kind::Pasted => "extmark.paste",
        }
    }

    fn range(self) -> &'static str {
        match self {
            Kind::Pasted => "source",
            _ => "mention",
        }
    }
}

#[derive(Default)]
pub struct Parts {
    marks: RefCell<Vec<(ExtmarkId, Kind, usize)>>,
    /// The parts of removed chips by mark ID, so undo and redo can restore them (TS keeps a chip's part as its
    /// extmark data, `ChipData`).
    dropped: RefCell<Vec<Dropped>>,
}

struct Dropped {
    id: ExtmarkId,
    kind: Kind,
    /// The chip's text, which the restored mark must cover.
    label: String,
    part: Value,
}

impl Parts {
    pub fn clear(&self) {
        self.marks.borrow_mut().clear();
        self.dropped.borrow_mut().clear();
    }

    pub fn track(&self, mark: ExtmarkId, kind: Kind, index: usize) {
        self.marks.borrow_mut().push((mark, kind, index));
    }

    pub fn get(&self, mark: ExtmarkId) -> Option<(Kind, usize)> {
        self.marks.borrow().iter().find(|(id, _, _)| *id == mark).map(|&(_, kind, index)| (kind, index))
    }
}

/// Replaces the text from offset `start` to the cursor with `@text`, plus a space unless one follows,
/// marks `@text`, and records `part` under its mention (`insertPart`). A file already attached by
/// URI keeps its entry; a skill already attached is not inserted again.
pub fn insert(prompt: &Inner, start: u32, text: &str, kind: Kind, part: Value) {
    if kind == Kind::Skill && has(prompt, Kind::Skill, "id", &part["id"]) {
        return;
    }
    let textarea = &prompt.textarea;
    let cursor = textarea.cursor_offset();
    let next = textarea.buffer().range(cursor, cursor + 1).unwrap_or_default();
    let mention = format!("@{text}");
    let inserted = if next == " " { mention.clone() } else { format!("{mention} ") };
    replace(textarea, start, cursor, &inserted);
    let end = prompt_input::after(textarea, start, &mention);
    let id = textarea.add_extmark(start..end, options(prompt, kind));
    let mut parts = prompt.prompt.borrow_mut();
    let list = parts.as_object_mut().map(|prompt| prompt.entry(kind.key()).or_insert_with(|| json!([])));
    let Some(Value::Array(list)) = list else { return };
    let range = json!({ "start": start, "end": end, "text": mention });
    if kind == Kind::File
        && let Some(existing) = list.iter_mut().find(|file| file["uri"] == part["uri"])
    {
        if existing.get("mention").is_some_and(Value::is_object) {
            existing["mention"] = range;
        }
        return;
    }
    let mut part = part;
    part["mention"] = range;
    list.push(part);
    prompt.parts.marks.borrow_mut().push((id, kind, list.len() - 1));
}

/// Insert the selected skill at the cursor unless the prompt already includes it.
pub fn insert_skill(prompt: &Inner, id: &str) {
    if has(prompt, Kind::Skill, "id", &json!(id)) {
        return;
    }
    let mention = format!("@{id}");
    let start = prompt.textarea.cursor_offset();
    prompt.textarea.insert(format!("{mention} "));
    let end = prompt_input::after(&prompt.textarea, start, &mention);
    let mark = prompt.textarea.add_extmark(start..end, options(prompt, Kind::Skill));
    let mut info = prompt.prompt.borrow_mut();
    info["text"] = Value::String(prompt.textarea.text());
    if !info["skills"].is_array() {
        info["skills"] = json!([]);
    }
    let Some(skills) = info["skills"].as_array_mut() else { return };
    skills.push(json!({ "id": id, "mention": { "start": start, "end": end, "text": mention } }));
    prompt.parts.marks.borrow_mut().push((mark, Kind::Skill, skills.len() - 1));
}

/// Restore mention extmarks for the displayed prompt.
pub fn restore(prompt: &Inner) {
    prompt.textarea.clear_extmarks();
    prompt.parts.clear();
    let info = prompt.prompt.borrow().clone();
    for kind in Kind::ALL {
        let list = info.get(kind.key()).and_then(Value::as_array).cloned().unwrap_or_default();
        for (index, part) in list.iter().enumerate() {
            let mention = &part[kind.range()];
            if mention["text"].as_str().is_none_or(str::is_empty) {
                continue;
            }
            let offset = |key: &str| mention[key].as_f64().unwrap_or_default() as u32;
            let id = prompt.textarea.add_extmark(offset("start")..offset("end"), options(prompt, kind));
            prompt.parts.marks.borrow_mut().push((id, kind, index));
        }
    }
}

/// Reapply mention styles without changing text, selection, or edit history.
pub fn restyle(prompt: &Inner, old: &Theme, new: &Theme) {
    const SCOPES: [&str; 4] = ["extmark.file", "extmark.agent", "extmark.skill", "extmark.paste"];
    let (old, new) = (opencode_tui_ui::code::syntax_theme(old), opencode_tui_ui::code::syntax_theme(new));
    let mut marks = prompt.textarea.extmarks();
    marks.sort_by_key(|mark| mark.id);
    let mut tracked = prompt.parts.marks.borrow_mut();
    for mark in marks {
        let Some(scope) =
            SCOPES.iter().find(|scope| mark.options.style.is_some() && old.get(scope) == mark.options.style)
        else {
            continue;
        };
        let mut options = mark.options;
        options.style = new.get(scope);
        prompt.textarea.remove_extmark(mark.id);
        let id = prompt.textarea.add_extmark(mark.range(), options);
        if let Some(entry) = tracked.iter_mut().find(|(tracked, _, _)| *tracked == mark.id) {
            entry.0 = id;
        }
    }
}

/// Copies the marks' ranges into their parts and drops parts whose marks an edit removed
/// (`syncExtmarksWithPromptParts`). Files without a mention stay.
pub fn sync(prompt: &Inner) {
    let mut marks = prompt.textarea.extmarks();
    marks.sort_by_key(|mark| mark.id);
    let mut mapped = prompt.parts.marks.borrow().clone();
    let mut info = prompt.prompt.borrow_mut();
    let mut dropped = prompt.parts.dropped.borrow_mut();
    let gone = mapped.iter().filter(|(id, _, _)| !marks.iter().any(|mark| mark.id == *id));
    dropped.extend(gone.filter_map(|&(id, kind, index)| {
        let part = info[kind.key()].get(index)?.clone();
        Some(Dropped { id, kind, label: part[kind.range()]["text"].as_str()?.to_owned(), part })
    }));
    // Undo and redo bring back a removed chip's mark with its id; it is the chip again while its text is there
    // (`rebindChip`). A file attached again since keeps its own part: the restored chip moves no mention.
    for mark in &marks {
        let Some(at) = dropped.iter().position(|chip| chip.id == mark.id) else { continue };
        if prompt.textarea.buffer().range(mark.start, mark.end).unwrap_or_default() != dropped[at].label {
            continue;
        }
        let chip = dropped.remove(at);
        let attached = |list: &Value| {
            list.as_array().is_some_and(|files| files.iter().any(|file| file["uri"] == chip.part["uri"]))
        };
        if chip.kind == Kind::File && attached(&info[Kind::File.key()]) {
            continue;
        }
        if !info[chip.kind.key()].is_array() {
            info[chip.kind.key()] = json!([]);
        }
        let Some(list) = info[chip.kind.key()].as_array_mut() else { continue };
        list.push(chip.part);
        mapped.push((mark.id, chip.kind, list.len() - 1));
    }
    drop(dropped);
    // The parts move into their new places; only the marks' ranges change.
    let mut taken = Kind::ALL.map(|kind| match info.get_mut(kind.key()) {
        Some(Value::Array(list)) => std::mem::take(list).into_iter().map(Some).collect(),
        _ => Vec::new(),
    });
    let mut lists: [Vec<(Option<ExtmarkId>, Value)>; 4] = Default::default();
    for mark in &marks {
        let Some(&(_, kind, index)) = mapped.iter().find(|(id, _, _)| *id == mark.id) else { continue };
        let Some(slot) = taken[kind as usize].get_mut(index) else { continue };
        if !slot.as_ref().is_some_and(|part| part.get(kind.range()).is_some_and(Value::is_object)) {
            continue;
        }
        let Some(mut part) = slot.take() else { continue };
        part[kind.range()]["start"] = json!(mark.start);
        part[kind.range()]["end"] = json!(mark.end);
        lists[kind as usize].push((Some(mark.id), part));
    }
    // `preserveMentionlessPromptAttachments`: mentionless files keep their places, and mentioned
    // ones are filled in order from the marks.
    let [files, agents, skills, pasted] = lists;
    let [current, ..] = taken;
    let files = if info.get("files").is_some_and(Value::is_array) {
        let mut tracked = files.into_iter();
        current
            .into_iter()
            .filter_map(|file| match file {
                Some(file) if file["mention"]["text"].as_str().is_none_or(str::is_empty) => Some((None, file)),
                _ => tracked.next(),
            })
            .collect()
    } else {
        files
    };
    let mut next = Vec::new();
    for (kind, list) in Kind::ALL.into_iter().zip([files, agents, skills, pasted]) {
        let had = info.get(kind.key()).is_some();
        for (index, (id, _)) in list.iter().enumerate() {
            if let Some(id) = id {
                next.push((*id, kind, index));
            }
        }
        if had || !list.is_empty() {
            info[kind.key()] = Value::Array(list.into_iter().map(|(_, part)| part).collect());
        }
    }
    *prompt.parts.marks.borrow_mut() = next;
}

pub fn has(prompt: &Inner, kind: Kind, field: &str, value: &Value) -> bool {
    prompt.prompt.borrow()[kind.key()].as_array().is_some_and(|list| list.iter().any(|part| &part[field] == value))
}

pub fn agents(entry: &Value) -> Option<Vec<PromptAgentAttachment>> {
    serde_json::from_value(entry.get(Kind::Agent.key())?.clone()).ok()
}

pub fn skills(entry: &Value) -> Option<Vec<PromptInputSkillAttachment>> {
    serde_json::from_value::<Vec<_>>(entry.get(Kind::Skill.key())?.clone()).ok().filter(|skills| !skills.is_empty())
}

/// Finds skill mentions typed as plain `@skill-id` text instead of picked from the `@` popup (`typedSkillMentions`).
/// A token counts when whitespace-delimited, naming a known skill (ignoring trailing prose punctuation), outside
/// fenced code blocks, not already attached, and not overlapping an existing mention. Ranges are cell offsets
/// produced by `measure`.
pub fn typed_skill_mentions(entry: &Value, skill_ids: &[&str], measure: impl Fn(&str) -> u32) -> Vec<Value> {
    let text = entry["text"].as_str().unwrap_or_default();
    let fenced = fenced_code_ranges(text);
    let known: std::collections::HashSet<&str> = skill_ids.iter().copied().collect();
    let mut attached: std::collections::HashSet<&str> =
        entry["skills"].as_array().into_iter().flatten().filter_map(|skill| skill["id"].as_str()).collect();
    let taken: Vec<(u32, u32)> = [Kind::File, Kind::Agent, Kind::Skill]
        .into_iter()
        .flat_map(|kind| entry[kind.key()].as_array().into_iter().flatten())
        .filter_map(|part| {
            let mention = part.get("mention")?.as_object()?;
            Some((mention.get("start")?.as_f64()? as u32, mention.get("end")?.as_f64()? as u32))
        })
        .collect();
    const PUNCT: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"'];
    let mut result = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find('@') {
        let at = cursor + rel;
        cursor = at + 1;
        if fenced.iter().any(|&(start, end)| at >= start && at < end) {
            continue;
        }
        if text[..at].chars().next_back().is_some_and(|ch| !ch.is_whitespace()) {
            continue;
        }
        let after = at + 1;
        let end_byte = text[after..].find(char::is_whitespace).map_or(text.len(), |i| after + i);
        let token = &text[after..end_byte];
        let id = if known.contains(token) { token } else { token.trim_end_matches(PUNCT) };
        if id.is_empty() || !known.contains(id) || attached.contains(id) {
            continue;
        }
        let mention = format!("@{id}");
        let start = measure(&text[..at]);
        let end = start + measure(&mention);
        if taken.iter().any(|&(s, e)| s < end && e > start) {
            continue;
        }
        attached.insert(id);
        result.push(json!({ "id": id, "mention": { "start": start, "end": end, "text": mention } }));
    }
    result
}

/// Byte ranges of CommonMark-style fenced code blocks: 0-3 leading spaces, 3+ backticks with no backtick later on
/// the line or 3+ tildes, closed by the same character with at least its length and only whitespace around it. An
/// unclosed fence runs to the end of the text, as in Markdown.
fn fenced_code_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<(usize, &str)> = None;
    let mut offset = 0;
    for line in text.split('\n') {
        if let Some(fence) = fence_run(line) {
            if let Some((start, open_fence)) = open {
                if fence.as_bytes()[0] == open_fence.as_bytes()[0]
                    && fence.len() >= open_fence.len()
                    && line.trim() == fence
                {
                    ranges.push((start, offset + line.len()));
                    open = None;
                }
            } else {
                open = Some((offset, fence));
            }
        }
        offset += line.len() + 1;
    }
    if let Some((start, _)) = open {
        ranges.push((start, text.len()));
    }
    ranges
}

/// The fence run on a line, if the line opens or closes a fenced code block.
fn fence_run(line: &str) -> Option<&str> {
    let indent = line.bytes().take(3).take_while(|&byte| byte == b' ').count();
    let rest = line.get(indent..)?;
    let marker = rest.chars().next().filter(|marker| matches!(marker, '`' | '~'))?;
    let run = rest.len() - rest.trim_start_matches(marker).len();
    if run < 3 || (marker == '`' && rest[run..].contains('`')) {
        return None;
    }
    Some(&rest[..run])
}

pub use opencode_tui_ui::prompt_input::replace;

/// An atomic mark in the kind's `extmark.*` style.
fn options(prompt: &Inner, kind: Kind) -> ExtmarkOptions {
    styled(prompt, kind.scope())
}

/// An atomic mark in the style of `scope`: pasted attachments are files in the `extmark.paste` style.
pub(crate) fn styled(prompt: &Inner, scope: &str) -> ExtmarkOptions {
    let options = ExtmarkOptions::default().atomic();
    let Some(tui) = prompt.tui.upgrade() else { return options };
    match opencode_tui_ui::code::syntax_theme(&tui.page()).get(scope) {
        Some(style) => options.style(style),
        None => options,
    }
}

#[cfg(test)]
#[test]
fn typed_skill_mentions_match_plain_tokens() {
    let ids = |list: Vec<Value>| {
        list.into_iter()
            .map(|v| {
                (
                    v["id"].as_str().unwrap().to_owned(),
                    v["mention"]["start"].as_u64().unwrap(),
                    v["mention"]["end"].as_u64().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let run = |entry: Value, known: &[&str]| ids(typed_skill_mentions(&entry, known, |s| s.len() as u32));
    assert_eq!(
        run(json!({ "text": "use @triage, @v1.2. and @triage" }), &["triage", "v1.2"]),
        vec![("triage".into(), 4, 11), ("v1.2".into(), 13, 18)]
    );
    assert_eq!(run(json!({ "text": "@tri @triagex me@triage @unknown @" }), &["triage"]), vec![]);
    assert_eq!(
        run(
            json!({ "text": "@triage @audit", "skills": [{ "id": "triage" }], "files": [{ "mention": { "start": 8, "end": 14 } }] }),
            &["triage", "audit"]
        ),
        vec![]
    );
    assert_eq!(
        run(json!({ "text": "explain, do not follow:\n```text\n@triage run\n```" }), &["triage", "audit"]),
        vec![]
    );
    assert_eq!(run(json!({ "text": "~~~\n@triage\n~~~ \n```\n@audit" }), &["triage", "audit"]), vec![]);
    assert_eq!(
        run(json!({ "text": "````md\n```\n@audit\n````\n@triage" }), &["triage", "audit"]),
        vec![("triage".into(), 23, 30)]
    );
    assert_eq!(
        run(json!({ "text": "```\n@audit\n```\nuse @triage" }), &["triage", "audit"]),
        vec![("triage".into(), 19, 26)]
    );
    assert_eq!(
        run(json!({ "text": "```ts``` is inline\nuse @triage" }), &["triage", "audit"]),
        vec![("triage".into(), 23, 30)]
    );
    assert_eq!(
        run(json!({ "text": "   ```\n@audit\n   ```\n@triage" }), &["triage", "audit"]),
        vec![("triage".into(), 21, 28)]
    );
    assert_eq!(
        run(json!({ "text": "    ```\n@triage\n    ```" }), &["triage", "audit"]),
        vec![("triage".into(), 8, 15)]
    );
    assert_eq!(run(json!({ "text": "```\n@audit\n~~~\n@triage" }), &["triage", "audit"]), vec![]);
    assert_eq!(run(json!({ "text": "```\n@triage\n``` end\n@audit" }), &["triage", "audit"]), vec![]);
    assert_eq!(
        run(json!({ "text": "```\r\n@triage\r\n```\r\n@audit" }), &["triage", "audit"]),
        vec![("audit".into(), 19, 25)]
    );
    assert_eq!(
        run(json!({ "text": "```\n@triage\n```\n@triage" }), &["triage", "audit"]),
        vec![("triage".into(), 16, 23)]
    );
}
