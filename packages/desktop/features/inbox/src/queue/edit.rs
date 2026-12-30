//! Editing a queued prompt in the composer, as Desktop's queue does (`queue.ts:70-121, 430-479`,
//! `composer/model.ts:540-560`, `editor/interaction.ts:535-540`, `editor/editor.tsx:358-362`).

use opencode_kit::client::rewrite::{edited_admission, is_composer_file, queued_comments, queued_text};
use opencode_kit::client::{PathAttachment, Prompt, message_id};
use opencode_kit::mention::CatalogMention;
use opencode_kit::model::{self, Attachment, Delivery, PromptComment};
use opencode_runtime::ContextFile;
use opencode_ui::prompt_history::Entry;
use rune::{Key, KeyEvent, Tx};

use super::QueueHost;
use super::machine::{Effect, Event, Queue, Row};
use super::view::row_label;

/// What the composer holds, or held before an edit opened (`EditStash`): its words and pills,
/// caret, files, paths, context, quotes and mode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub entry: Entry,
    pub caret: usize,
    pub files: Vec<Attachment>,
    pub paths: Vec<PathAttachment>,
    pub context: Vec<ContextFile>,
    pub quotes: Vec<PromptComment>,
    pub shell: bool,
}

impl Draft {
    /// Nothing to send: no words, files, paths or quotes.
    pub fn is_empty(&self) -> bool {
        self.entry.text.trim().is_empty() && self.files.is_empty() && self.paths.is_empty() && self.quotes.is_empty()
    }
}

/// The queued prompt open in the composer (`ActiveEdit`). `stash` is the draft the composer held
/// before the first row opened; `draft` keeps typed edits across tab switches; `loaded` is what
/// the row originally put in the composer.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub id: String,
    pub loaded: Draft,
    pub draft: Draft,
    pub stash: Draft,
}

/// A failed edit's words join the draft an open edit stashed (`mergePrompt`).
pub(super) fn merge(into: &mut Draft, prompt: Draft) {
    into.entry.text = merged_text(&into.entry.text, &prompt.entry.text);
    into.caret = into.entry.text.len();
    into.files.extend(prompt.files);
    into.paths.extend(prompt.paths);
    for q in prompt.quotes {
        if !into.quotes.contains(&q) {
            into.quotes.push(q);
        }
    }
}

/// `appendPrompt`: a paragraph break between two prompts with words; a prompt of only files adds
/// none.
pub fn merged_text(draft: &str, prompt: &str) -> String {
    match (draft.trim_end().is_empty(), prompt.trim().is_empty()) {
        (true, _) => prompt.to_owned(),
        (false, true) => draft.to_owned(),
        (false, false) => format!("{}\n\n{prompt}", draft.trim_end()),
    }
}

fn merged_entry(mut draft: Entry, prompt: Entry) -> Entry {
    match (draft.text.trim_end().is_empty(), prompt.text.trim().is_empty()) {
        (true, _) => prompt,
        (false, true) => draft,
        (false, false) => {
            let prefix_len = draft.text.trim_end().len();
            let text = merged_text(&draft.text, &prompt.text);
            let shift = prefix_len.saturating_add(2);
            draft.pills.retain(|(r, _)| r.end <= prefix_len);
            for (r, id) in prompt.pills {
                let (start, end) = (r.start.saturating_add(shift), r.end.saturating_add(shift));
                if text.get(start..end).is_some() {
                    draft.pills.push((start..end, id));
                }
            }
            Entry { text, pills: draft.pills }
        }
    }
}

fn file_uri_path(uri: &str) -> Option<String> {
    let raw = uri.strip_prefix("file://")?;
    if raw.is_empty() || raw.contains(['?', '#']) {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|&b| (b as char).to_digit(16)),
                bytes.get(i + 2).and_then(|&b| (b as char).to_digit(16)),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    let is_drive = |s: &str| s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    // `opencode_kit::path::encode_path` prepends `/` before a Windows drive (`file:///C:/...`)
    // and strips the leading `//` from UNC paths (`file://server/share/...`).
    if let Some(rest) = decoded.strip_prefix('/') {
        return Some(if is_drive(rest) { rest.to_owned() } else { decoded });
    }
    if is_drive(&decoded) {
        return Some(decoded);
    }
    Some(format!("//{decoded}"))
}

/// Rebuilds a composer [`Draft`] from a queued inbox item and its stored payload. When
/// `include_mentions` is set (for undo, where the prompt leaves the queue and will be sent fresh),
/// file, folder-reference, agent, and skill mentions are also restored as inline pills.
pub(super) fn queued_draft(item: &model::InboxItem, include_mentions: bool) -> Draft {
    let id = item.id.as_str();
    match model::inbox_payload(id) {
        Some(payload) => {
            let text = queued_text(&payload);
            let refs = CatalogMention::read(&payload["metadata"]["catalogMentions"]);
            let display_byte = |offset| CatalogMention::display_byte(&refs, &text, offset);
            let mention_range = |m: &serde_json::Value| {
                let a = display_byte(m["start"].as_u64()? as usize)?;
                let b = display_byte(m["end"].as_u64()? as usize)?;
                (a < b && m["text"].as_str().is_none_or(|t| text.get(a..b) == Some(t))).then_some(a..b)
            };
            let mut files: Vec<model::Attachment> = Vec::new();
            let mut pills: Vec<(std::ops::Range<usize>, String)> = Vec::new();
            let mut by_key: std::collections::HashMap<(String, String, String), String> = std::collections::HashMap::new();
            for f in payload["files"].as_array().into_iter().flatten() {
                if !is_composer_file(f) {
                    if include_mentions
                        && let Some(range) = mention_range(&f["mention"])
                        && let Some(uri) = f["source"]["uri"].as_str().or_else(|| f["uri"].as_str())
                        && let Some(path) = file_uri_path(uri)
                    {
                        let kind = if f["mime"].as_str() == Some("application/x-directory") { "reference" } else { "file" };
                        pills.push((range, format!("{kind}:{path}")));
                    }
                    continue;
                }
                let Some(att) = model::parse_attachment(f) else { continue };
                let payload_key = f["uri"]
                    .as_str()
                    .or_else(|| f["source"]["uri"].as_str())
                    .or_else(|| f["data"].as_str())
                    .unwrap_or("")
                    .to_owned();
                let dedupe_key = (att.mime.clone(), att.name.clone(), payload_key);
                let att_key = match by_key.get(&dedupe_key) {
                    Some(existing) => existing.clone(),
                    None => {
                        let k = opencode_kit::prompt::inline_attachment_key(&att);
                        by_key.insert(dedupe_key, k.clone());
                        files.push(att);
                        k
                    }
                };
                if let Some(range) = mention_range(&f["mention"]) {
                    pills.push((range, format!("attachment:{att_key}")));
                }
            }
            if include_mentions {
                if files.is_empty() {
                    let stored = model::user_files(id);
                    files = if stored.is_empty() { item.files.clone() } else { stored.to_vec() };
                }
                for a in payload["agents"].as_array().into_iter().flatten() {
                    if let Some(name) = a["name"].as_str()
                        && let Some(range) = mention_range(&a["mention"])
                    {
                        pills.push((range, format!("agent:{name}")));
                    }
                }
                for s in payload["skills"].as_array().into_iter().flatten() {
                    if let Some(sid) = s["id"].as_str()
                        && let Some(range) = mention_range(&s["mention"])
                    {
                        pills.push((range, format!("skill:{sid}")));
                    }
                }
            }
            let paths = opencode_kit::mention::path_attachments(&payload["metadata"]).unwrap_or_default();
            for path_att in &paths {
                let att_key = opencode_kit::prompt::path_attachment_key(&path_att.path);
                for m in &path_att.mentions {
                    if let (Some(a), Some(b)) = (
                        display_byte(m.start),
                        display_byte(m.end),
                    ) && a < b
                        && text.get(a..b) == Some(m.text.as_str())
                    {
                        pills.push((a..b, format!("attachment:{att_key}")));
                    }
                }
            }
            pills.extend(refs.iter().filter_map(|m| Some((m.display_range(&text)?, m.target.key()))));
            pills.sort_by_key(|(r, _)| r.start);
            let quotes = queued_comments(&payload);
            let quotes = if quotes.is_empty() { model::user_comments(id).to_vec() } else { quotes };
            Draft { caret: text.len(), entry: Entry { text, pills }, files, paths, quotes, ..Default::default() }
        }
        None => {
            let files = model::user_files(id);
            let files = if files.is_empty() { item.files.clone() } else { files.to_vec() };
            let paths = opencode_kit::mention::user_path_attachments(id).to_vec();
            let quotes = model::user_comments(id).to_vec();
            Draft { caret: item.text.len(), entry: Entry { text: item.text.clone(), pills: Vec::new() }, files, paths, quotes, ..Default::default() }
        }
    }
}

/// The queued prompt open in the composer of the open session.
pub fn editing(host: &dyn QueueHost) -> Option<&str> {
    let id = host.active_session_id()?;
    host.queue_ops().get(id).and_then(|q| q.editing())
}

/// The open session's queue rows, as the strip shows them.
pub fn rows(host: &dyn QueueHost, session: &str) -> Vec<Row> {
    let items: Vec<&model::InboxItem> = host.inboxes().get(session).map(|i| i.queued().collect()).unwrap_or_default();
    match host.queue_ops().get(session) {
        Some(q) => q.rows(&items, row_label),
        None => Queue::default().rows(&items, row_label),
    }
}

/// The session's raw server queued rows filtered only by `gone` (`queuedPromptRows(items, [], gone)`).
pub fn base_rows(host: &dyn QueueHost, session: &str) -> Vec<Row> {
    let items: Vec<&model::InboxItem> = host.inboxes().get(session).map(|i| i.queued().collect()).unwrap_or_default();
    match host.queue_ops().get(session) {
        Some(q) => q.base_rows(&items, row_label),
        None => Queue::default().base_rows(&items, row_label),
    }
}

/// A row's words: the queued prompt goes into the composer (`edit.start`).
pub fn edit_queued(host: &mut dyn QueueHost, session: &str, id: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    { super::rewrite_bridge::edit_queued(host, session, id) }
    #[cfg(not(target_arch = "wasm32"))]
    { edit_queued_impl(host, session, id) }
}

#[inline(never)]
pub(super) fn edit_queued_impl(host: &mut dyn QueueHost, session: &str, id: &str) -> bool {
    if super::core_ops::is_acting(host, session, id) {
        return false;
    }
    if host.has_pending_draft_blobs(session) {
        host.toast_say(
            opencode_i18n::t!("rune.send.loadingAttachments.title").into(),
            opencode_i18n::t!("rune.send.loadingAttachments.description").into(),
        );
        return false;
    }
    let Some(item) = host.inboxes().get(session).and_then(|i| i.queued().find(|i| i.id == id)).cloned() else { return false };
    let loaded = queued_draft(&item, false);
    let event = Event::EditStart { id: id.to_owned(), reverted: host.has_staged_revert(session), draft: super::core_ops::composer_draft(host), loaded };
    super::core_ops::step_queue(host, session, event);
    host.queue_ops().get(session).and_then(|q| q.editing()) == Some(id)
}

/// Mod+Up: the first queued prompt goes into the composer.
fn edit_first_queued(host: &mut dyn QueueHost) -> bool {
    let Some(id) = host.active_session_id().map(str::to_owned) else { return false };
    let Some(first) = rows(host, &id).into_iter().next() else { return false };
    if edit_queued(host, &id, &first.id) { return true; }
    #[cfg(target_arch = "wasm32")]
    { super::rewrite_bridge::has_pending_edit(&id, &first.id) }
    #[cfg(not(target_arch = "wasm32"))]
    { false }
}

/// The projected prompt after a queue edit, including any rewritten id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmedEdit {
    None,
    Queued { id: String },
    Steered { id: String },
}

/// Return (`queue`) or the other delivery (`steer`) while a queued prompt is open: it goes
/// back as the composer has it (`edit.confirm`).
pub fn confirm_edit(host: &mut dyn QueueHost, alternate: bool) -> ConfirmedEdit {
    #[cfg(target_arch = "wasm32")]
    { super::rewrite_bridge::confirm_edit(host, alternate) }
    #[cfg(not(target_arch = "wasm32"))]
    { confirm_edit_impl(host, alternate) }
}

#[inline(never)]
pub(super) fn confirm_edit_impl(host: &mut dyn QueueHost, alternate: bool) -> ConfirmedEdit {
    let Some(session) = host.active_session_id().map(str::to_owned) else {
        return ConfirmedEdit::None;
    };
    let Some(original) = host.queue_ops().get(&session).and_then(|q| q.editing()).map(str::to_owned) else {
        return ConfirmedEdit::None;
    };
    let wire = host.edit_wire();
    let mut refs = host.composer_paths().to_vec();
    for r in &mut refs {
        r.mentions = wire
            .attachment_mentions
            .get(&opencode_kit::prompt::path_attachment_key(&r.path))
            .cloned()
            .unwrap_or_default();
    }
    let inline = opencode_kit::prompt::attachment_inputs_with_mentions(host.composer_files(), &wire.attachment_mentions);
    let draft = super::core_ops::composer_draft(host);
    let was_empty = draft.is_empty();
    let body = opencode_kit::prompt::path_lines(&wire.text, &refs);
    let prompt = Prompt {
        text: opencode_kit::quote::model_text(&body, &draft.quotes),
        files: wire.files.into_iter().chain(inline).collect(),
        agents: wire.agents,
        skills: wire.skills,
        display_text: Some(wire.display),
        catalog_mentions: wire.catalog_mentions,
        attachments: refs,
        comments: draft.quotes.clone(),
        ..Default::default()
    };
    let payload = model::inbox_payload(&original).unwrap_or_else(|| {
        serde_json::json!({
            "text": host.inboxes().get(&session).and_then(|i| i.items.iter().find(|i| i.id == original)).map(|i| i.text.clone()).unwrap_or_default()
        })
    });
    let ids: Vec<String> = (0..host.inboxes().get(&session).map_or(0, |i| i.queued().count()).max(1))
        .map(|_| message_id())
        .collect();
    let first_new_id = ids.first().cloned();
    let event = Event::EditConfirm {
        delivery: if alternate { Delivery::Steer } else { Delivery::Queue },
        reverted: host.has_staged_revert(&session),
        prompt: draft,
        admission: edited_admission(&payload, &prompt, &wire.text),
        ids,
        now: host.clock(),
    };
    super::core_ops::step_queue(host, &session, event);
    if was_empty || host.queue_ops().get(&session).and_then(|q| q.editing()).is_some() {
        return ConfirmedEdit::None;
    }
    if alternate {
        let is_steered = |cid: &str| {
            host.inboxes()
                .get(&session)
                .is_some_and(|i| i.items.iter().any(|it| it.id == cid && it.delivery == Delivery::Steer))
        };
        if let Some(nid) = first_new_id.as_ref().filter(|nid| is_steered(nid)) {
            return ConfirmedEdit::Steered { id: nid.clone() };
        }
        if is_steered(&original) {
            return ConfirmedEdit::Steered { id: original };
        }
    }
    let current = super::core_ops::rows(host, &session);
    let Some(row) = current.iter().find(|r| {
        r.id == original || first_new_id.as_deref().is_some_and(|nid| r.id == nid)
    }) else {
        return ConfirmedEdit::None;
    };
    super::core_ops::bump_edit_gen(host, session, &row.id);
    ConfirmedEdit::Queued { id: row.id.clone() }
}

/// Parks an open edit in `session` when its composer swaps out (`show_draft`).
pub fn park_edit(host: &mut dyn QueueHost, session: &str) {
    if host.queue_ops().get(session).and_then(|q| q.editing()).is_none() {
        return;
    }
    let draft = composer_draft(host);
    let Some(queue) = host.queue_ops_mut().get_mut(session) else { return };
    for effect in queue.step(Event::EditPark { draft }, &[], &[]) {
        if let Effect::Park(stash) = effect {
            put_draft(host, stash, false);
        }
    }
}

/// Resumes a parked edit in `session` after its draft swaps into the composer (`show_draft`).
pub fn resume_edit(host: &mut dyn QueueHost, session: &str) {
    if host.queue_ops().get(session).and_then(|q| q.editing()).is_none() {
        return;
    }
    let stash = composer_draft(host);
    let Some(queue) = host.queue_ops_mut().get_mut(session) else { return };
    for effect in queue.step(Event::EditResume { stash }, &[], &[]) {
        if let Effect::Resume(draft) = effect {
            put_draft(host, draft, false);
        }
    }
}

/// Closes an open edit in `session` (e.g. when its tab closes).
pub fn leave_edit(host: &mut dyn QueueHost, session: &str) {
    if host.queue_ops().get(session).and_then(|q| q.editing()).is_some() {
        super::step_queue(host, session, Event::Leave);
    }
}

/// Closes every open edit across all sessions (window close or app quit).
pub fn leave_edits(host: &mut dyn QueueHost) {
    let editing_sessions: Vec<String> = host
        .queue_ops()
        .iter()
        .filter(|(_, q)| q.editing().is_some())
        .map(|(s, _)| s.clone())
        .collect();
    for session in editing_sessions {
        super::step_queue(host, &session, Event::Leave);
    }
}

/// Steps [`Event::Leave`] on a removed `(session, queue)` entry.
pub fn leave_removed_queue(host: &mut dyn QueueHost, session: &str, queue: &mut Queue) {
    for effect in queue.step(Event::Leave, &[], &[]) {
        let _ = apply_draft_effect(host, session, effect);
    }
}

/// Escape cancels an open edit; Mod+Up opens the first queued prompt.
pub fn key(host: &mut dyn QueueHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !ev.mods.shift && !ev.mods.alt;
    if ev.key == Key::Escape && plain && !ev.mods.cmd && !ev.mods.ctrl && editing(host).is_some() {
        let Some(id) = host.active_session_id().map(str::to_owned) else { return false };
        tx.instant();
        super::step_queue(host, &id, Event::EditCancel);
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    if ev.key == Key::Escape
        && plain
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !super::rewrite_bridge::is_ready()
        && super::rewrite_bridge::has_pending()
        && let Some(id) = host.active_session_id().map(str::to_owned)
        && super::rewrite_bridge::cancel_pending_edit(host, &id)
    {
        tx.instant();
        return true;
    }
    if ev.key == Key::Up && plain && (ev.mods.cmd || ev.mods.ctrl) {
        tx.instant();
        return edit_first_queued(host);
    }
    false
}

/// What the composer holds (`EditStash`).
pub fn composer_draft(host: &dyn QueueHost) -> Draft {
    Draft {
        entry: Entry::of(host.composer()),
        caret: host.composer().range().1,
        files: host.composer_files().to_vec(),
        paths: host.composer_paths().to_vec(),
        context: host.composer_context().to_vec(),
        quotes: host.composer_quotes(),
        shell: host.composer_shell(),
    }
}

/// The composer takes `draft`, focused with the caret at `caret`.
fn put_draft(host: &mut dyn QueueHost, draft: Draft, focus: bool) {
    if draft.shell != host.composer_shell() {
        host.sync_composer_shell(draft.shell);
    }
    let caret = draft.caret.min(draft.entry.text.len());
    draft.entry.put(host.composer_mut(), caret);
    host.set_composer_attachments(draft.files, draft.paths);
    host.set_composer_context(draft.context);
    host.set_composer_quotes(draft.quotes);
    if focus && !opencode_ui::style::touch_controls() {
        host.composer_mut().focused = true;
    }
}

fn restored_draft(stash: Draft, current: Draft, keep: Option<Draft>) -> Draft {
    let changed = keep.is_some_and(|k| {
        current.entry.text.trim() != k.entry.text.trim()
            || current.files != k.files
            || current.paths != k.paths
            || current.quotes != k.quotes
    });
    if changed {
        let text = merged_text(&stash.entry.text, &current.entry.text);
        let mut quotes = stash.quotes;
        for q in current.quotes {
            if !quotes.contains(&q) {
                quotes.push(q);
            }
        }
        Draft {
            caret: text.len(),
            entry: Entry { text, pills: Vec::new() },
            files: [stash.files, current.files].concat(),
            paths: [stash.paths, current.paths].concat(),
            context: stash.context,
            quotes,
            shell: stash.shell,
        }
    } else {
        stash
    }
}

/// Carries out the queue's composer effects for `session`; the others go back to the caller.
pub(super) fn apply_draft_effect(host: &mut dyn QueueHost, session: &str, effect: Effect) -> Option<Effect> {
    let shown = host.composer_holds_session(session);
    match effect {
        Effect::Load(draft) if shown => {
            put_draft(host, draft, true);
        }
        Effect::Park(stash) if shown => {
            put_draft(host, stash, false);
        }
        Effect::Resume(draft) if shown => {
            put_draft(host, draft, false);
        }
        Effect::Restore(r) if shown => {
            let current = composer_draft(host);
            put_draft(host, restored_draft(r.stash, current, r.keep), r.focus);
        }
        Effect::Restore(r) => {
            host.set_parked_draft(session, restored_draft(r.stash, r.edited, r.keep));
        }
        Effect::Merge { text, pills, files, paths, quotes } if shown => {
            let merged = merged_entry(Entry::of(host.composer()), Entry { text, pills });
            let caret = merged.text.len();
            let composer = host.composer_mut();
            merged.put(composer, caret);
            if !opencode_ui::style::touch_controls() {
                composer.focused = true;
            }
            host.extend_composer_attachments(files, paths);
            if !quotes.is_empty() {
                let mut existing = host.composer_quotes();
                for q in quotes {
                    if !existing.contains(&q) {
                        existing.push(q);
                    }
                }
                host.set_composer_quotes(existing);
            }
        }
        Effect::Merge { text, pills, files, paths, quotes } => {
            host.merge_parked_draft(session, Entry { text, pills }, files, paths, quotes);
        }
        Effect::Load(_) | Effect::Park(_) | Effect::Resume(_) => {}
        other => return Some(other),
    }
    None
}