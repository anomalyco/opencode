//! Jump to message (Ctrl+Alt+G, ⌥⌘G on macOS), as Desktop's `DialogJumpToMessage`
//! (`session/commands/dialog-jump-to-message.tsx`, `jump-to-message.tsx`): the open session's
//! sent prompts, newest first, narrowed by what's typed, each a snippet around its match and when
//! it was sent. Choosing one puts it at the timeline's top as Previous and Next message do; one
//! the timeline hasn't loaded yet is paged back to first (`machine.rs`).

pub mod machine;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::model::{ColdChunk, Message, Transcript, prompt_extras_generation, user_created_generation};
use opencode_kit::servers::ServerKey;
use opencode_search::query::{cycle, percent_encode};
use opencode_ui::dialog as dlg;
use opencode_ui::popover::ViewportWindow;
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::widgets::{DialogSize, button, dialog_window};
use rune::{Cx, El, Key, KeyEvent, LocalTime, TextEdit, Transition, Tx, col, el, text};
use rune_kit::ButtonVariant;
use rune_kit::search::Fold;
use rune_theme_opencode::icons as ic;
use serde_json::Value;
use session_view::palette::{Pal, kit};
use session_view::style::UI;

use crate::message_nav::MessageNavHost;
use machine::{Effect, Event, State};

pub use machine::Prompt;

/// Overlay stack identifier for the Jump to message dialog (`opencode_kernel::OverlayStack`).
pub const JUMP_OVERLAY_ID: &str = "dialog.jump";

/// Off-thread request to page through all older user prompts for a session on `server`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRequest {
    pub server: ServerKey,
    pub session: String,
    pub attempt: u32,
}

/// Result of [`fetch_history`], applied on the UI thread via [`apply_history_reply`] only while
/// the dialog is still open on the same `server` and `session`.
#[derive(Clone, Debug)]
pub struct HistoryReply {
    pub server: ServerKey,
    pub session: String,
    pub attempt: u32,
    pub result: Result<Vec<Prompt>, String>,
}

/// Open-only dialog context carried inside [`State`] while the Jump to message dialog is open
/// (`dialog-jump-to-message.tsx`, `jump-to-message.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenDialog {
    pub(crate) server: ServerKey,
    pub(crate) session: String,
    pub(crate) active: Option<String>,
    restore_composer: bool,
}

#[derive(Default)]
pub struct JumpState {
    pub(crate) machine: State<OpenDialog>,
    pub search: TextEdit,
    /// Memoized filtered rows for the last queried state (interior-mutable so `&self` reads never bump the tracked slot).
    rows_cache: RefCell<Option<RowCache>>,
}

impl JumpState {
    pub fn open(&self) -> bool {
        self.machine.is_open()
    }

    pub fn is_focused(&self) -> bool {
        self.open() && self.search.focused
    }

    pub fn opening(&self) -> bool {
        self.machine.opening()
    }

    pub fn session(&self) -> &str {
        self.machine.open_data().map_or("", |d| d.session.as_str())
    }

    pub fn restore_composer(&self) -> bool {
        self.machine.open_data().is_some_and(|d| d.restore_composer)
    }

    fn active(&self) -> Option<&str> {
        self.machine.open_data().and_then(|d| d.active.as_deref())
    }

    fn set_active(&mut self, next: Option<String>) {
        if let Some(d) = self.machine.open_data_mut() {
            d.active = next;
        }
    }

    fn clear_cache(&mut self) {
        *self.rows_cache.get_mut() = None;
    }
}

/// A row: its prompt and the snippet shown (`jump-to-message.tsx` `rows`).
struct Row {
    prompt: Prompt,
    snippet: String,
}

const WINDOW_THRESHOLD: usize = 24;
pub(crate) const COMPACT_STRIDE: f32 = dlg::COMPACT_ROW_H + dlg::COMPACT_ROW_GAP;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TranscriptStamp {
    rev: u64, len: usize, ptr: usize, cold_len: usize, cold_last: usize,
    summary_version: u64, user_created_gen: u64, prompt_extras_gen: u64,
}

pub(crate) fn transcript_stamp(t: &Transcript, summary_version: u64) -> TranscriptStamp {
    let cold = t.cold_chunks();
    TranscriptStamp {
        rev: t.structural_rev(), len: t.messages.len(), ptr: t.messages.as_ptr() as usize,
        cold_len: cold.len(), cold_last: cold.last().map_or(0, ColdChunk::ptr_id),
        summary_version, user_created_gen: user_created_generation(), prompt_extras_gen: prompt_extras_generation(),
    }
}

pub(crate) fn compact_window(scroll_key: &str, content_key: &str, count: usize, content_h: f32, scroll_h: f32) -> Option<ViewportWindow> {
    (count > WINDOW_THRESHOLD).then(|| ViewportWindow::read(scroll_key, content_key, scroll_h).clamped(content_h, scroll_h))
}

pub(crate) fn flush_compact_gap(out: &mut Vec<El>, skipped: &mut Option<(usize, usize)>, prefix: &str) {
    if let Some((first, n)) = skipped.take() {
        let h = n as f32 * COMPACT_STRIDE - dlg::COMPACT_ROW_GAP;
        out.push(el().key(format!("{prefix}-{first}")).w_full().h(h).transition(Transition::none()));
    }
}

pub(crate) fn compact_listbox_scroll<H: 'static>(key: &'static str, label: &'static str, p: &Pal, scroll_h: f32, list: El, windowed: bool) -> El {
    if !windowed { return dlg::compact_listbox_scroll::<H>(key, label, p, scroll_h, list); }
    // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
    let viewport = col().role("listbox").label_static(label).w_full().h(scroll_h).on_scroll_offset(|_| {});
    scroller(key).bar(Bar::MenuScroll).build::<H>(p, viewport, list)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RowCacheKey {
    has_history: bool, attempt: u32, history_len: usize, history_ptr: usize, shown_len: usize,
    transcript: Option<TranscriptStamp>, locale_tag: &'static str,
}

struct RowCache {
    key: RowCacheKey, server: ServerKey, session: Box<str>, revert: Option<Box<str>>, query: Box<str>,
    // Machine history is only replaced or moved whole, never mutated in place.
    history_ends: [Option<(Box<str>, usize, i64)>; 3], shown: Weak<[(String, String)]>,
    any: bool, rows: Rc<[Row]>,
}

/// Opens the dialog over the open session (`session.jumpToMessage`, disabled without one).
pub fn open(host: &mut dyn MessageNavHost, tx: &mut Tx) -> bool {
    let Some(sid) = host.displayed_session_id().or_else(|| host.active_session_id()).map(str::to_owned) else {
        return false;
    };
    tx.instant();
    let was_open = host.jump().open();
    let prev_restore = host.jump().restore_composer();
    if was_open {
        close(host, false);
    }
    let shell_restore = host.before_jump_open();
    let restore = if was_open { prev_restore } else { shell_restore };
    let return_focus = tx.focused().map(str::to_owned);
    {
        let j = host.jump_mut();
        j.clear_cache();
        j.search = TextEdit::new("");
        j.search.focused = true;
    }
    let server = host.active_server();
    host.on_overlay_opened(JUMP_OVERLAY_ID, return_focus);
    step_jump(host, Event::Start(OpenDialog { server, session: sid, active: None, restore_composer: restore }), tx);
    let first = rows(host).first().map(|r| r.prompt.id.clone());
    host.jump_mut().set_active(first);
    true
}

/// Closes the Jump to message dialog, notifying `OverlayStack` and restoring composer focus when asked.
pub fn close(host: &mut dyn MessageNavHost, restore_focus: bool) {
    if !host.jump().open() {
        return;
    }
    let effects = host.jump_mut().machine.step(Event::Disposed);
    let restore_composer = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Closed(open) => Some(open.restore_composer),
            _ => None,
        })
        .unwrap_or(false);
    leave(host, restore_focus, restore_composer);
}

fn leave(host: &mut dyn MessageNavHost, restore_focus: bool, restore_composer: bool) {
    {
        let j = host.jump_mut();
        j.clear_cache();
        j.search.focused = false;
        j.search.cancel_composition();
    }
    host.on_overlay_closed(JUMP_OVERLAY_ID);
    if restore_focus {
        host.restore_composer_focus(restore_composer);
    }
}

fn step_jump(host: &mut dyn MessageNavHost, event: Event<OpenDialog>, tx: &mut Tx) {
    let effects = host.jump_mut().machine.step(event);
    for effect in effects {
        match effect {
            Effect::HistoryLoad { attempt } => load_history(host, attempt, tx),
            Effect::OpenLoad { .. } => {
                let sid = host.jump().session().to_owned();
                if projection_partial(host, &sid) { tx.wake_after(Duration::ZERO); } else { host.read_toward_place(&sid, tx); }
            }
            Effect::Jump { id, open } => {
                leave(host, false, open.restore_composer);
                if !(super::jump_to(host, &open.session, &id, tx) && super::focuses_timeline(tx)) {
                    host.restore_composer_focus(open.restore_composer);
                }
            }
            Effect::Closed(open) => {
                leave(host, false, open.restore_composer);
            }
            // A read already on its way lands with an attempt the machine no longer takes.
            Effect::Cancel => {}
        }
    }
}

/// Older prompts for the picker only: paging them into the timeline would move the reader.
/// A session whose first page holds all of it has none.
fn load_history(host: &mut dyn MessageNavHost, attempt: u32, tx: &mut Tx) {
    let sid = host.jump().session().to_owned();
    let server = host
        .jump()
        .machine
        .open_data()
        .map(|d| d.server.clone())
        .unwrap_or_else(|| host.active_server());
    if host.all_pages_loaded(&sid) || !host.is_live() {
        step_jump(host, Event::HistoryLoaded { attempt, history: Vec::new() }, tx);
        return;
    }
    if !host.spawn_history_load(HistoryRequest { server, session: sid, attempt }) {
        step_jump(host, Event::HistoryFailed { attempt }, tx);
    }
}

/// Executes [`HistoryRequest`] off the UI thread against the live [`Server`].
pub async fn fetch_history(server: &Server, request: &HistoryRequest) -> HistoryReply {
    let attachment = opencode_i18n::t!("common.attachment");
    HistoryReply {
        server: request.server.clone(),
        session: request.session.clone(),
        attempt: request.attempt,
        result: history(server, &request.session, attachment).await,
    }
}

/// Applies a completed [`HistoryReply`] back onto `host` on the UI thread.
pub fn apply_history_reply(host: &mut dyn MessageNavHost, reply: HistoryReply, tx: &mut Tx) {
    let matches_open = host.jump().machine.open_data().is_some_and(|d| {
        d.server == reply.server && d.session == reply.session && d.server == host.active_server()
    });
    if !matches_open {
        return;
    }
    let event = match reply.result {
        Ok(history) => Event::HistoryLoaded { attempt: reply.attempt, history },
        Err(_) => Event::HistoryFailed { attempt: reply.attempt },
    };
    step_jump(host, event, tx);
    if host.jump().open() && host.jump().active().is_none() {
        let first = rows(host).first().map(|r| r.prompt.id.clone());
        host.jump_mut().set_active(first);
    }
}

/// Every prompt the dialog can list: the older history, then the timeline's own, which
/// win by id; none with no words, none still waiting to send, none past a revert.
pub fn prompts(host: &dyn MessageNavHost) -> Vec<Prompt> {
    let jump = host.jump();
    let Some(open) = jump.machine.open_data() else {
        return Vec::new();
    };
    let sid = open.session.as_str();
    let shown = super::prompt_list(host, sid);
    prompts_from(jump.machine.history(), &shown, host.transcript(sid), host.session_revert(sid))
}

fn prompts_from(history: &[Prompt], shown: &[(String, String)], transcript: Option<&Transcript>, revert: Option<&str>) -> Vec<Prompt> {
    let mut all: Vec<Prompt> = history.to_vec();
    if let Some(t) = transcript
        && !shown.is_empty()
    {
        let shown_ids: HashSet<&str> = shown.iter().map(|(s, _)| s.as_str()).collect();
        let mut index: HashMap<&str, usize> = HashMap::with_capacity(history.len() + shown_ids.len());
        for (i, p) in history.iter().enumerate() {
            // Preserve first-match semantics matching `iter_mut().find`.
            index.entry(p.id.as_str()).or_insert(i);
        }
        for m in &t.messages {
            if let Message::User { id, text } = m
                && shown_ids.contains(id.as_str())
            {
                let p = Prompt { id: id.clone(), text: text.as_cow().into_owned(), created: created(id) };
                match index.get(id.as_str()).copied() {
                    Some(slot) => all[slot] = p,
                    None => {
                        index.insert(id.as_str(), all.len());
                        all.push(p);
                    }
                }
            }
        }
    }
    if let Some(r) = revert {
        if let Some(pos) = all.iter().position(|p| p.id == r) {
            all.truncate(pos);
        } else if let Some(t) = transcript
            && t.contains_id(r)
        {
            let vis: HashSet<&str> = t.visible_user_message_ids(Some(r)).into_iter().collect();
            all.retain(|p| vis.contains(p.id.as_str()) || !t.contains_id(&p.id));
        } else {
            all.retain(|p| p.id.as_str() < r);
        }
    }
    all.retain(|p| !p.text.trim().is_empty());
    all
}

fn history_stamp(machine: &State<OpenDialog>) -> (bool, u32) {
    match machine {
        State::Closed { last } | State::Loading { attempt: last, .. } | State::Failed { attempt: last, .. } => (false, *last),
        State::Ready { attempt, .. } | State::Opening { attempt, .. } => (true, *attempt),
    }
}

/// The prompts whose words hold the query, newest first, each as a snippet: 16 before the
/// match (from a word's start) to 90 on or 16 past it, with `…` where it was cut.
fn cached_rows(host: &dyn MessageNavHost) -> (bool, Rc<[Row]>) {
    let jump = host.jump();
    let Some(open) = jump.machine.open_data() else { return (false, Rc::from([])) };
    let (sid, query, locale_tag) = (open.session.as_str(), jump.search.text.trim(), opencode_i18n::locale().tag());
    let (shown, transcript, revert) = (super::prompt_list(host, sid), host.transcript(sid), host.session_revert(sid));
    let history = jump.machine.history();
    let (has_history, attempt) = history_stamp(&jump.machine);
    let stamp_opt = match transcript {
        Some(t) => host.transcript_summary_version(sid).map(|sv| Some(transcript_stamp(t, sv))),
        None => Some(None),
    };
    let h_ends = [history.first(), history.get(history.len() / 2), history.last()]
        .map(|p| p.map(|p| (p.id.as_str(), p.text.len(), p.created)));
    let key = stamp_opt.map(|t_stamp| RowCacheKey {
        has_history, attempt, history_len: history.len(), history_ptr: history.as_ptr() as usize,
        shown_len: shown.len(), transcript: t_stamp, locale_tag,
    });
    if let Some(key) = key
        && let Ok(guard) = jump.rows_cache.try_borrow()
        && let Some(c) = guard.as_ref()
        && c.key == key && c.server == open.server && c.session.as_ref() == sid && c.revert.as_deref() == revert && c.query.as_ref() == query
        && (shown.is_empty() || (c.shown.strong_count() > 0 && std::ptr::eq(c.shown.as_ptr(), Rc::as_ptr(&shown))))
        && c.history_ends.iter().zip(&h_ends).all(|(a, b)| a.as_ref().map(|(id, len, at)| (id.as_ref(), *len, *at)) == *b)
    {
        return (c.any, Rc::clone(&c.rows));
    }
    let fold = Fold::for_language(locale_tag);
    let mut list = prompts_from(history, &shown, transcript, revert);
    let any = !list.is_empty();
    list.sort_by_key(|a| std::cmp::Reverse(a.created));
    let mut words_buf = String::new();
    let built: Vec<Row> = list
        .into_iter()
        .filter_map(|prompt| {
            words_buf.clear();
            for word in prompt.text.split_whitespace() {
                if !words_buf.is_empty() { words_buf.push(' '); }
                words_buf.push_str(word);
            }
            let (at, match_chars, words_chars) = if query.is_empty() {
                let len = if words_buf.is_ascii() { words_buf.len() } else { words_buf.chars().count() };
                (0, 0, len)
            } else {
                let matches = fold.find(&words_buf, query);
                let m = matches.first()?;
                let at = words_buf[..m.start].chars().count();
                let match_chars = words_buf[m.start..m.end].chars().count();
                (at, match_chars, at + match_chars + words_buf[m.end..].chars().count())
            };
            Some(Row { prompt, snippet: snippet_window(&words_buf, words_chars, at, match_chars) })
        })
        .collect();
    let rows: Rc<[Row]> = Rc::from(built);
    if let Some(key) = key
        && let Ok(mut guard) = jump.rows_cache.try_borrow_mut()
    {
        *guard = Some(RowCache {
            key, server: open.server.clone(), session: sid.into(), revert: revert.map(Into::into), query: query.into(),
            history_ends: h_ends.map(|e| e.map(|(id, len, at)| (id.into(), len, at))),
            shown: Rc::downgrade(&shown), any, rows: Rc::clone(&rows),
        });
    }
    (any, rows)
}

fn rows(host: &dyn MessageNavHost) -> Rc<[Row]> { cached_rows(host).1 }

fn snippet_window(words: &str, words_chars: usize, at: usize, needle_chars: usize) -> String {
    let prefix = at.saturating_sub(16);
    let mut start = prefix;
    if prefix > 0 {
        for (offset, c) in words.chars().skip(prefix).take(at - prefix).enumerate() {
            if c == ' ' {
                start = prefix + offset + 1;
                break;
            }
        }
    }
    let end = words_chars.min((start + 90).max(at + needle_chars + 16));
    let byte_start = char_byte_index(words, start);
    let byte_end = byte_start + char_byte_index(&words[byte_start..], end - start);
    let body = &words[byte_start..byte_end];
    let lead = if start > 0 { '…'.len_utf8() } else { 0 };
    let trail = if end < words_chars { '…'.len_utf8() } else { 0 };
    let mut snippet = String::with_capacity(body.len() + lead + trail);
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(body);
    if end < words_chars {
        snippet.push('…');
    }
    snippet
}

fn char_byte_index(s: &str, char_idx: usize) -> usize {
    if s.is_ascii() {
        char_idx.min(s.len())
    } else {
        s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
    }
}

fn choose(host: &mut dyn MessageNavHost, id: &str, tx: &mut Tx) {
    if !host.jump().open() {
        return;
    }
    tx.instant();
    let sid = host.jump().session().to_owned();
    let partial = projection_partial(host, &sid);
    let loaded = if partial { super::has_prompt(host, &sid, id) } else { host.transcript(&sid).is_some_and(|t| t.messages.iter().any(|m| matches!(m, Message::User { id: x, .. } if x == id))) };
    if partial && !loaded { tx.wake_after(Duration::ZERO); }
    let now = host.clock();
    step_jump(host, Event::Selected { id: id.to_owned(), loaded, now }, tx);
}

/// Key handler while Jump to message is open: Escape closes, arrows cycle rows, Enter jumps.
pub fn key(host: &mut dyn MessageNavHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.jump().open() || host.jump().search.is_composing() {
        return false;
    }
    if ev.key == Key::Escape {
        tx.instant();
        close(host, true);
        return true;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        if host.jump().machine.opening() {
            return true;
        }
        tx.instant();
        let list = rows(host);
        if !list.is_empty() {
            let cur = host.jump().active().and_then(|id| list.iter().position(|r| r.prompt.id == id));
            let next = cycle(list.len(), cur, step);
            let id = list[next].prompt.id.clone();
            if next == 0 {
                tx.scroll_to_y("jump-scroll", 0.0);
            } else {
                tx.scroll_into_view_in("jump-scroll", format!("jump-row-{id}"));
            }
            host.jump_mut().set_active(Some(id));
        }
        return true;
    }
    match ev.key {
        // While a prompt opens the list holds still (`disabled={props.opening}`).
        Key::Down | Key::Up | Key::Enter if host.jump().machine.opening() => true,
        Key::Enter if !ev.mods.shift => {
            let list = rows(host);
            let chosen = host
                .jump()
                .active()
                .and_then(|id| list.iter().find(|r| r.prompt.id == id))
                .or_else(|| list.first())
                .map(|r| r.prompt.id.clone());
            if let Some(id) = chosen {
                choose(host, &id, tx);
            }
            true
        }
        _ => false,
    }
}

/// When prompt `id` was sent: as read with it, else from its id's time.
fn created(id: &str) -> i64 {
    opencode_kit::model::user_created(id)
        .or_else(|| opencode_kit::mention::user_created(id))
        .or_else(|| {
            let hex = id.strip_prefix("msg_")?.get(..12)?;
            u64::from_str_radix(hex, 16).ok().map(|v| (v >> 12) as i64).filter(|&v| v > 1_500_000_000_000)
        })
        .unwrap_or(0)
}

/// Every sent prompt of session `sid`, 200 a page (`loadHistory`): its words, then its files,
/// agents and skills that aren't mentions in them.
pub async fn history(server: &Server, sid: &str, attachment: &str) -> Result<Vec<Prompt>, String> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursor_retried = false;
    loop {
        let after = cursor.as_deref().map(|c| format!("&cursor={}", percent_encode(c))).unwrap_or_default();
        // Matches `packages/app/src/session/dialog-jump-to-message.tsx:121` (30 s per page,
        // with `experimental-media-uri` so large attachments stay refs).
        let page = match server
            .read_media_refs_within(&format!("/api/session/{sid}/message?type=user&limit=200{after}"), Duration::from_secs(30))
            .await
        {
            Ok(page) => page,
            Err(e) if cursor.is_some() && !cursor_retried && e.is_invalid_cursor_error() => {
                cursor = None;
                cursor_retried = true;
                out.clear();
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let data = page["data"].as_array();
        let raw_len = data.map_or(0, Vec::len);
        for m in data.into_iter().flatten().filter(|m| m["type"] == "user") {
            out.push(Prompt {
                id: m["id"].as_str().unwrap_or_default().to_owned(),
                text: words(m, attachment),
                created: m["time"]["created"].as_i64().unwrap_or(0),
            });
        }
        cursor = page["cursor"]["next"].as_str().map(str::to_owned);
        if raw_len < 200 || cursor.is_none() {
            return Ok(out);
        }
    }
}

fn push_word_line(out: &mut String, prefix: Option<char>, s: &str) {
    if prefix.is_none() && s.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    if let Some(p) = prefix {
        out.push(p);
    }
    out.push_str(s);
}

fn words(m: &Value, attachment: &str) -> String {
    // `mention` is an object `{ start, end, text }` when present (`packages/app/src/session/commands/dialog-jump-to-message.tsx:31-33`).
    let list = |k: &str| m[k].as_array().into_iter().flatten().filter(|x| x["mention"].is_null());
    let mut out = String::new();
    if let Some(t) = m["text"].as_str() {
        push_word_line(&mut out, None, t);
    }
    for f in list("files") {
        push_word_line(&mut out, None, f["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(attachment));
    }
    for a in list("agents") {
        if let Some(n) = a["name"].as_str() {
            push_word_line(&mut out, Some('@'), n);
        }
    }
    for s in list("skills") {
        if let Some(n) = s["name"].as_str() {
            push_word_line(&mut out, None, n);
        }
    }
    out
}

fn projection_partial(host: &dyn MessageNavHost, sid: &str) -> bool { host.timeline_rows(sid).is_some_and(|r| r.is_partial()) }
/// Each frame: a dialog whose session isn't open any more closes, and a prompt being opened
/// lands once the timeline holds it, or fails when there's nothing older left or its time is up.
pub fn poll(host: &mut dyn MessageNavHost, tx: &mut Tx) -> bool {
    if !host.jump().open() {
        return false;
    }
    let sid = host.jump().session().to_owned();
    let server_changed = host
        .jump()
        .machine
        .open_data()
        .is_some_and(|d| d.server != host.active_server());
    if server_changed || host.displayed_session_id().or_else(|| host.active_session_id()) != Some(sid.as_str()) {
        close(host, false);
        return true;
    }
    let (attempt, target, due) = match &host.jump().machine {
        State::Opening { attempt, target, due, .. } => (*attempt, target.clone(), *due),
        _ => return false,
    };
    let shown = super::has_prompt(host, &sid, &target);
    let partial = !shown && projection_partial(host, &sid);
    let held = !shown && !partial && host.transcript(&sid).is_some_and(|t| super::is_hot_user(t, &target));
    let event = if shown {
        Event::Opened { attempt }
    } else if host.clock() >= due || held || (!partial && host.all_pages_loaded(&sid)) {
        // Loaded but not a prompt the timeline shows (a steer still waiting), or nothing older.
        Event::OpenFailed { attempt }
    } else {
        if partial { tx.wake_after(Duration::ZERO); } else { host.read_toward_place(&sid, tx); tx.wake_after(Duration::from_millis(100)); }
        return false;
    };
    step_jump(host, event, tx);
    true
}

// --- Thin non-generic callback helpers invoked by `view` ---

fn on_query_change(host: &mut dyn MessageNavHost, tx: &mut Tx) {
    tx.instant();
    let first = rows(host).first().map(|r| r.prompt.id.clone());
    host.jump_mut().set_active(first);
}

fn key_or_shortcut(host: &mut dyn MessageNavHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key(host, ev, tx) || host.handle_shortcut(ev, tx)
}

fn clear_search(host: &mut dyn MessageNavHost, tx: &mut Tx) {
    tx.instant();
    {
        let j = host.jump_mut();
        j.search = TextEdit::new("");
        j.search.focused = true;
    }
    let first = rows(host).first().map(|r| r.prompt.id.clone());
    host.jump_mut().set_active(first);
}

fn on_row_hover(host: &mut dyn MessageNavHost, id: &str, inside: bool, tx: &mut Tx) {
    let next = inside.then_some(id);
    if !host.jump().open() || host.jump().machine.opening() || host.jump().active() == next {
        tx.live_only();
        return;
    }
    tx.instant();
    host.jump_mut().set_active(next.map(str::to_owned));
}

fn on_retry(host: &mut dyn MessageNavHost, tx: &mut Tx) {
    tx.instant();
    step_jump(host, Event::Retry, tx);
}

// --- Display helpers ---

/// `getRelativeTime` (`shell/time.ts`): "Just now", "5m ago", "3h ago", "2d ago", then the local
/// date ("Nov 3", with its year when not this year's).
fn relative_time(now: i64, then: i64) -> String {
    let s = (now - then).div_euclid(1000);
    let m = s.div_euclid(60);
    let h = s.div_euclid(3600);
    let d = s.div_euclid(86_400);
    if s < 60 {
        return opencode_i18n::t!("common.time.justNow").into();
    }
    if m < 60 {
        return opencode_i18n::t!("common.time.minutesAgo.short", count = m);
    }
    if h < 24 {
        return opencode_i18n::t!("common.time.hoursAgo.short", count = h);
    }
    if d < 7 {
        return opencode_i18n::t!("common.time.daysAgo.short", count = d);
    }
    let (at, today) = (LocalTime::at(then), LocalTime::at(now));
    let style = if at.year == today.year { opencode_i18n::date::Style::MonthDay } else { opencode_i18n::date::Style::MonthDayYear };
    opencode_i18n::date::format(style, session_view::turn_errors::moment(at))
}

fn row_shell(p: &Pal, r: &Row, fold: &Fold, query: &str, is_active: bool, now_ms: i64) -> El {
    let at = r.prompt.created;
    let time = (at > 0).then(|| {
        let full = opencode_i18n::date::format(opencode_i18n::date::Style::MonthDayYearTime, session_view::turn_errors::moment(LocalTime::at(at)));
        text(relative_time(now_ms, at)).key("time").font(dlg::COMPACT_TIME_STYLE).color(p.muted).help(full)
    });
    let base = text(r.snippet.clone()).font(UI).color(p.text).truncate_fade();
    let line = match fold.find(&r.snippet, query).first() {
        Some(m) => base.spans(vec![rune::Span::new(m.start, m.end).color(p.accent)]),
        None => base,
    }
    .key("text")
    .grow(1.0)
    .shrink()
    .min_w(0.0);
    dlg::compact_option_row(p, format!("jump-row-{}", r.prompt.id), r.snippet.clone(), is_active, 12.0).child(line).children(time)
}

/// Desktop's `JumpToMessage` (`jump-to-message.tsx`) in `<Dialog size="large" fit>`, as Fork from
/// message draws it: large, as tall as its rows up to the size's height.
pub fn view<H: MessageNavHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> [El; 2] {
    let host: &dyn MessageNavHost = s;
    let win = dialog_window(cx, host.zoom());
    let size = DialogSize::Large;
    let (w, max_h) = (size.width(win[0]), size.height(win[1]));
    let (any, list_rows) = cached_rows(host);
    let opening = host.jump().machine.opening();
    let status = host.jump().machine.status().map(|k| opencode_i18n::I18N.text(k));
    let active = host.jump().active();
    let query = host.jump().search.text.trim().to_owned();
    let typed = !host.jump().search.text.is_empty();
    let now_ms = host.now_ms();

    let search_input = dlg::combobox_field(dlg::compact_search_field(&host.jump().search, p, "jump-input", opencode_i18n::t!("common.search.placeholder")), active.map(|id| format!("jump-row-{id}")))
        .label_static(opencode_i18n::t!("dialog.jump.title"))
        .spellcheck(host.spellcheck())
        .on_edit(|s: &mut H| &mut s.jump_mut().search)
        .on_input_change(|s: &mut H, tx: &mut Tx| on_query_change(s, tx))
        .on_input_key(|s: &mut H, ev, tx| key_or_shortcut(s, ev, tx));
    let clear = (typed && !opening).then(|| dlg::compact_clear_button(p, "jump-clear", &ic::CLOSE).on_press(|s: &mut H, tx: &mut Tx| clear_search(s, tx)));
    let search = dlg::compact_search_row("jump-field", dlg::COMPACT_SEARCH_ROW_WIDE, dlg::compact_search_icon(p), search_input, clear);

    let max_scroll_h = (max_h - dlg::COMPACT_HEAD_H - dlg::COMPACT_SECTION_H).max(0.0);
    let (list, scroll_h, windowed) = if list_rows.is_empty() {
        let empty = status.unwrap_or(if any { opencode_i18n::t!("dialog.jump.noMatches") } else { opencode_i18n::t!("dialog.jump.empty") });
        (dlg::compact_empty_results(p, "jump-results", "jump-empty", empty), dlg::COMPACT_EMPTY_H.min(max_scroll_h), false)
    } else {
        let content_h = dlg::compact_rows_height(list_rows.len());
        let scroll_h = content_h.min(max_scroll_h);
        let window = compact_window("jump-scroll", "jump-results", list_rows.len(), content_h, scroll_h);
        let fold = Fold::for_language(opencode_i18n::locale().tag());
        let mut children = Vec::with_capacity(if window.is_some() { 40 } else { list_rows.len() });
        let mut skipped: Option<(usize, usize)> = None;
        for (idx, r) in list_rows.iter().enumerate() {
            let is_active = active == Some(r.prompt.id.as_str());
            if !is_active && !window.is_none_or(|w| w.contains(idx as f32 * COMPACT_STRIDE, dlg::COMPACT_ROW_H)) {
                match &mut skipped { Some((_, n)) => *n += 1, None => skipped = Some((idx, 1)) }
                continue;
            }
            flush_compact_gap(&mut children, &mut skipped, "jump-gap");
            let (pick, hover_id) = (r.prompt.id.clone(), r.prompt.id.clone());
            let item = row_shell(p, r, &fold, &query, is_active, now_ms).position_in_set(idx + 1, list_rows.len())
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_row_hover(s, &hover_id, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| choose(s, &pick, tx));
            children.push(item);
        }
        flush_compact_gap(&mut children, &mut skipped, "jump-gap");
        (dlg::compact_results_col("jump-results").children(children), scroll_h, window.is_some())
    };

    // The description, or the machine's note once there are rows to keep it beside; Retry after
    // a history that didn't load.
    let note = match status {
        Some(note) if !list_rows.is_empty() => note,
        _ => opencode_i18n::t!("dialog.jump.description"),
    };
    let retry = matches!(host.jump().machine, State::Failed { .. }).then(|| {
        button(opencode_i18n::t!("common.retry"), ButtonVariant::Neutral)
            .on_press(|s: &mut H, tx: &mut Tx| on_retry(s, tx))
            .build(&kit(p))
            .key("jump-retry")
    });
    let scroll = compact_listbox_scroll::<H>("jump-scroll", opencode_i18n::t!("dialog.jump.title"), p, scroll_h, list, windowed);
    let section = dlg::compact_section_bar(p, "jump-desc", note, retry);
    let card = dlg::CompactCard { dialog: "jump-dialog", label: opencode_i18n::t!("dialog.jump.title"), search: "jump-search", divider: "jump-divider" };
    let dialog = dlg::compact_dialog_card(p, card, [w, dlg::COMPACT_HEAD_H + dlg::COMPACT_SECTION_H + scroll_h], search, Some(section), scroll)
        .modal(true, |s: &mut H| close(s, true));
    let [scrim, card] = dlg::compact_modal_layer("jump-scrim", p, size, win, dialog);
    [scrim, card.raise()]
}
