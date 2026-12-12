//! Editing a queued prompt in the composer, as Desktop's queue does (`queue.ts:70-121, 430-479`,
//! `composer/model.ts:540-560`, `editor/interaction.ts:535-540`, `editor/editor.tsx:358-362`).
//! A click on a row's words, or Mod+Up for the first row, puts the prompt in the composer and
//! keeps what the composer held; Return puts the edited prompt back in its place in the queue,
//! the other delivery (Mod+Return, the Steer hint) steers it, and Escape puts the composer back
//! as it was. If the server delivers or drops the prompt meanwhile, the composer gets its draft
//! back, with what was typed into the edit after it.

use opencode_kit::client::rewrite::{edited_admission, is_composer_file, queued_text};
use opencode_kit::client::{PathAttachment, Prompt, message_id};
use opencode_kit::model::{self, Attachment, Delivery, PromptComment};
use opencode_runtime::ContextFile;
use rune::{Key, KeyEvent, Tx};
use opencode_ui::prompt_history::Entry;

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
    /// Nothing to send: no words, files or paths.
    pub fn is_empty(&self) -> bool {
        self.entry.text.trim().is_empty() && self.files.is_empty() && self.paths.is_empty()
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
    if host.queue_ops().get(session).is_some_and(|q| q.acting(id)) {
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
    let loaded = match model::inbox_payload(id) {
        Some(payload) => {
            let text = queued_text(&payload);
            let mut files: Vec<model::Attachment> = Vec::new();
            let mut pills: Vec<(std::ops::Range<usize>, String)> = Vec::new();
            let mut by_key: std::collections::HashMap<(String, String, String), String> = std::collections::HashMap::new();
            for f in payload["files"].as_array().into_iter().flatten().filter(|f| is_composer_file(f)) {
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
                if let (Some(start), Some(end)) = (f["mention"]["start"].as_u64(), f["mention"]["end"].as_u64())
                    && let (Some(a), Some(b)) = (
                        opencode_kit::mention::utf16_to_byte(&text, start as usize),
                        opencode_kit::mention::utf16_to_byte(&text, end as usize),
                    )
                    && a < b
                    && f["mention"]["text"].as_str().is_none_or(|t| t == &text[a..b])
                {
                    pills.push((a..b, format!("attachment:{att_key}")));
                }
            }
            let paths = opencode_kit::mention::path_attachments(&payload["metadata"]).unwrap_or_default();
            for path_att in &paths {
                let att_key = opencode_kit::prompt::path_attachment_key(&path_att.path);
                for m in &path_att.mentions {
                    if let (Some(a), Some(b)) = (
                        opencode_kit::mention::utf16_to_byte(&text, m.start),
                        opencode_kit::mention::utf16_to_byte(&text, m.end),
                    ) && a < b
                        && text.get(a..b) == Some(m.text.as_str())
                    {
                        pills.push((a..b, format!("attachment:{att_key}")));
                    }
                }
            }
            pills.sort_by_key(|(r, _)| r.start);
            Draft { caret: text.len(), entry: Entry { text, pills }, files, paths, ..Default::default() }
        }
        None => {
            let files = model::user_files(id);
            let files = if files.is_empty() { item.files.clone() } else { files.to_vec() };
            let paths = opencode_kit::mention::user_path_attachments(id).to_vec();
            Draft { caret: item.text.len(), entry: Entry { text: item.text.clone(), pills: Vec::new() }, files, paths, ..Default::default() }
        }
    };
    let event = Event::EditStart { id: id.to_owned(), reverted: host.has_staged_revert(session), draft: composer_draft(host), loaded };
    super::step_queue(host, session, event);
    host.queue_ops().get(session).and_then(|q| q.editing()) == Some(id)
}

/// Mod+Up: the first queued prompt goes into the composer.
fn edit_first_queued(host: &mut dyn QueueHost) -> bool {
    let Some(id) = host.active_session_id().map(str::to_owned) else { return false };
    let Some(first) = rows(host, &id).into_iter().next() else { return false };
    edit_queued(host, &id, &first.id)
}

/// Destination mounted on Frame 0 when [`confirm_edit`] closes an open queue edit, so the caller
/// can launch the composer's words/attachments into the timeline or back into the queue strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmedEdit {
    None,
    Queued { row_key: String, also_full: bool },
    Steered { id: String },
}

/// Return (`queue`) or the other delivery (`steer`) while a queued prompt is open: it goes
/// back as the composer has it (`edit.confirm`).
pub fn confirm_edit(host: &mut dyn QueueHost, alternate: bool) -> ConfirmedEdit {
    let Some(session) = host.active_session_id().map(str::to_owned) else {
        return ConfirmedEdit::None;
    };
    let Some(original) = host.queue_ops().get(&session).and_then(|q| q.editing()).map(str::to_owned) else {
        return ConfirmedEdit::None;
    };
    let origin = host
        .queue_ops()
        .get(&session)
        .map_or_else(|| original.clone(), |q| q.origin(&original));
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
    let prompt = Prompt {
        text: opencode_kit::prompt::path_lines(&wire.text, &refs),
        files: wire.files.into_iter().chain(inline).collect(),
        agents: wire.agents,
        skills: wire.skills,
        display_text: Some(wire.display),
        attachments: refs,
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
    let draft = composer_draft(host);
    let was_empty = draft.is_empty();
    let event = Event::EditConfirm {
        delivery: if alternate { Delivery::Steer } else { Delivery::Queue },
        reverted: host.has_staged_revert(&session),
        prompt: draft,
        admission: edited_admission(&session, &payload, &prompt),
        ids,
        now: host.clock(),
    };
    super::step_queue(host, &session, event);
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
    let current = rows(host, &session);
    let Some((k, _)) = current.iter().enumerate().find(|(_, r)| {
        r.id == original || first_new_id.as_deref().is_some_and(|nid| r.id == nid)
    }) else {
        return ConfirmedEdit::None;
    };
    let parked = !host.queue_can_wait(&session) && k == 0;
    let also_full = !parked && !opencode_ui::style::hover_none();
    ConfirmedEdit::Queued { row_key: format!("queued-{origin}"), also_full }
}

/// Parks an open edit in `session` when its composer swaps out (`show_draft`): saves the user's
/// typed edit in `Edit.draft` and puts `Edit.stash` back into the composer so `Restore` parks the
/// session's real unsent draft.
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

/// Closes an open edit in `session` (e.g. when its tab closes), restoring `Edit.stash` to the
/// composer or parked draft.
pub fn leave_edit(host: &mut dyn QueueHost, session: &str) {
    if host.queue_ops().get(session).and_then(|q| q.editing()).is_some() {
        super::step_queue(host, session, Event::Leave);
    }
}

/// Closes every open edit across all sessions (window close or app quit), restoring each session's
/// real unsent draft before persistence flushes.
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

/// Steps [`Event::Leave`] on a removed `(session, queue)` entry and applies any resulting
/// [`Effect::Restore`] directly onto `host` (used when dropping a server's queue map).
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
    });
    if changed {
        let text = merged_text(&stash.entry.text, &current.entry.text);
        Draft {
            caret: text.len(),
            entry: Entry { text, pills: Vec::new() },
            files: [stash.files, current.files].concat(),
            paths: [stash.paths, current.paths].concat(),
            context: stash.context,
            quotes: stash.quotes,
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
        Effect::Merge { text, files, paths } if shown => {
            let merged = merged_text(&host.composer().text, &text);
            let caret = merged.len();
            let composer = host.composer_mut();
            composer.replace_text(merged);
            composer.set_caret(caret);
            if !opencode_ui::style::touch_controls() {
                composer.focused = true;
            }
            host.extend_composer_attachments(files, paths);
        }
        // Another page shows: the words land in the session's saved draft.
        Effect::Merge { text, files, paths } => {
            host.merge_parked_draft(session, text, files, paths);
        }
        Effect::Load(_) | Effect::Park(_) | Effect::Resume(_) => {}
        other => return Some(other),
    }
    None
}
