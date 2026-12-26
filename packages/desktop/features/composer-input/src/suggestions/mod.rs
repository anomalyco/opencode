//! The composer's suggestion machine ([`machine`], Desktop's `suggestions/machine.ts`) wired to
//! the host, as Desktop's `composer/editor/interaction.ts` wires it: typing, the composer's keys,
//! the + menu's Commands and Context, ↑/↓ and Shift+↑ become events, and the machine's effects
//! become edits of the draft, focus moves and the lists' highlight. The `@` list's rows come from
//! the host's mentions provider, the `/` list's from [`crate::slash`], and the history list's from
//! [`history`].

pub mod directory;
pub mod history;
pub mod machine;
pub mod popover;

use std::borrow::Cow;

use rune::{Key, KeyEvent, TextEdit, Tx};
use session_view::composer::history::Entry;

use crate::prompt_history::PromptHistory;
use machine::{Effect, Event, Pick, Popover, Saved};

pub use history::{history_ids, history_rows};
pub use popover::{boundary, max_height, suggest_search};

#[derive(Default)]
pub struct Suggest {
    pub state: Popover,
    /// The search field of the commands menu and of the history list.
    pub search: TextEdit,
}

/// Object-safe host boundary for the composer suggestion machine, keyboard routing, and history
/// popover.
pub trait SuggestionsHost {
    /// Read-only access to suggestion state (must not dirty `Tracked` cells).
    fn suggest(&self) -> &Suggest;
    /// Mutable access to suggestion state.
    fn suggest_mut(&mut self) -> &mut Suggest;

    /// Active composer editor (read).
    fn composer(&self) -> &TextEdit;
    /// Active composer editor (write).
    fn composer_mut(&mut self) -> &mut TextEdit;

    /// Sent prompt history store used by ↑/↓ recall and Shift+↑ history search.
    fn prompts(&self) -> &PromptHistory;

    /// The session whose sent prompts ↑/↓ recall and the history list shows; `None` off a
    /// session page, which recalls nothing.
    fn prompt_scope(&self) -> Option<String> {
        None
    }

    /// Requests the next older transcript page for the session when the ↑ walk nears its
    /// window's end; hosts without server history ignore it.
    fn request_older_history(&mut self, _tx: &mut Tx) {}

    /// Whether the composer is currently in shell (`!`) mode.
    fn shell_mode(&self) -> bool {
        false
    }
    /// Whether the open page has a composer (a draft or a non-subagent session).
    fn has_composer(&self) -> bool {
        true
    }
    /// Whether an open menu, picker, switcher, or settings overlay currently owns ↑/↓ keys.
    fn history_key_blocked(&self) -> bool {
        false
    }
    /// Whether the composer holds non-text attachments or quotes (makes `+ -> Commands` open the
    /// command menu with its own search field instead of inline `/`).
    fn composer_has_attachments_or_quotes(&self) -> bool {
        false
    }
    /// Whether picking or dismissing a popover should focus the composer editor.
    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        !session_view::style::touch_controls() || tx.by_keys()
    }

    /// Selectable `@` mention row keys for `query`, filtering out stale non-recent file rows.
    fn mention_suggestion_ids(&self, query: &str) -> Vec<String> {
        let _ = query;
        Vec::new()
    }
    /// Selectable `/` slash command row IDs for the active query.
    fn slash_suggestion_ids(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether a `@` context query containing whitespace should auto-close (not waiting on
    /// pending session search results and currently matching zero mention rows).
    fn mention_whitespace_empty(&self, query: &str) -> bool {
        let _ = query;
        false
    }

    /// Selectable rows of an open directory list (`/cd`), in order.
    fn directory_suggestion_ids(&self, query: &str) -> Vec<String> {
        let _ = query;
        Vec::new()
    }
    /// Whether the listed directory rows answer an earlier query, so the keys can't highlight
    /// or pick them (`isMentionFileStale`).
    fn directory_stale(&self, query: &str) -> bool {
        let _ = query;
        true
    }
    /// Whether slash command `name` completes its argument as a directory (its `slashComplete`).
    fn is_directory_command(&self, name: &str) -> bool {
        let _ = name;
        false
    }
    /// Synchronizes the directory search with the open list's query, or closes it.
    fn sync_directory_search(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    /// Closes the directory search when the draft is replaced.
    fn close_directory_search(&mut self) {}

    /// Inserts the picked `@` mention pill for `key`.
    fn pick_mention(&mut self, key: &str) {
        let _ = key;
    }
    /// Runs or inserts the picked `/` command `id` (`menu`: chosen from the commands menu).
    fn pick_command(&mut self, id: &str, menu: bool, tx: &mut Tx) {
        let _ = (id, menu, tx);
    }
    /// Synchronizes `@` mention catalog/file/session searches with the active query.
    fn sync_mention_search(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    /// Closes active `@` mention searches when the draft is replaced.
    fn close_mention_search(&mut self) {}
    /// Called when the draft matches a `/` command trigger (for example, waking dormant command
    /// plugins).
    fn on_command_trigger(&mut self) {}
}

/// The entry as the draft, the caret at its end.
fn put_end(entry: &Entry, edit: &mut TextEdit) {
    entry.put(edit, entry.text.len());
}

/// A row id's list: the history list's rows are `history:<index>`.
fn history_index(id: &str) -> Option<usize> {
    id.strip_prefix("history:")?.parse().ok()
}

/// The `@` before the caret and the query after it. Closed, the query is one run of non-space
/// characters; open, single spaces join words (and one may trail), so multi-word session titles
/// stay searchable. The `@` starts the text or follows whitespace.
pub fn mention_trigger(before: &str, open: bool) -> Option<(usize, &str)> {
    if !open {
        let token = before.rsplit_once(char::is_whitespace).map_or(before, |(_, tail)| tail);
        let rest = token.strip_prefix('@')?;
        if rest.contains('@') {
            return None;
        }
        return Some((before.len() - token.len(), rest));
    }
    let mut prev_space = false;
    for (at, ch) in before.char_indices().rev() {
        if ch == '@' {
            if prev_space || before[..at].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                return None;
            }
            return Some((at, &before[at + 1..]));
        }
        if ch == ' ' {
            if prev_space {
                return None;
            }
            prev_space = true;
        } else if ch.is_whitespace() {
            return None;
        } else {
            prev_space = false;
        }
    }
    None
}

/// Pre-computed suggestion IDs that [`suggest_with_ids`] may reuse during its post-step refresh
/// when stepping leaves the open list, its query, and directory staleness unchanged.
#[derive(Clone, Copy)]
enum ReusedIds<'a> {
    None,
    All(&'a [String]),
    /// `id` was just verified against the active history list, so if the highlight stays
    /// `Active::Chosen(id)`, `Event::Results` is a no-op without building the full ID list.
    HistoryMember(&'a str),
}

/// Steps the machine and carries out what it asks; whether it took the key.
pub fn suggest(host: &mut dyn SuggestionsHost, event: Event<'_>, tx: &mut Tx) -> bool {
    suggest_with_ids(host, event, ReusedIds::None, tx)
}

fn suggest_with_ids(host: &mut dyn SuggestionsHost, event: Event<'_>, reused_ids: ReusedIds<'_>, tx: &mut Tx) -> bool {
    if machine::is_noop(&host.suggest().state, &event) {
        return false;
    }
    let was = host.suggest().state.is_open();
    let before = match reused_ids {
        ReusedIds::None => None,
        ReusedIds::All(_) | ReusedIds::HistoryMember(_) => ListIdentity::of(host),
    };
    let step = machine::step(&mut host.suggest_mut().state, event);
    let open = host.suggest().state.is_open();
    // The lists come, go and refilter in the frame of the key that did it.
    if was || open {
        tx.instant();
    }
    let mut list_mutated = false;
    for effect in step.effects {
        list_mutated |= !matches!(effect, Effect::Preview(_) | Effect::Reveal(_));
        apply_suggestion(host, effect, tx);
    }
    if was || host.suggest().state.is_open() {
        let (reused, before) = if list_mutated { (ReusedIds::None, None) } else { (reused_ids, before.as_ref()) };
        refresh_suggestions_with_ids(host, reused, before, tx);
    }
    step.handled
}

fn apply_suggestion(host: &mut dyn SuggestionsHost, effect: Effect, tx: &mut Tx) {
    match effect {
        Effect::AddText(t) => host.composer_mut().insert(t),
        Effect::RemoveTextBefore(t) => {
            let composer = host.composer_mut();
            let caret = composer.text.floor_char_boundary(composer.range().1.min(composer.text.len()));
            if composer.text[..caret].ends_with(t) {
                let start = composer.text.floor_char_boundary(caret.saturating_sub(t.len()));
                composer.set_selection(start, caret);
                composer.insert("");
            }
        }
        Effect::SetText(text) => put_end(&Entry { text, pills: Vec::new() }, host.composer_mut()),
        Effect::Mention(key) => host.pick_mention(&key),
        Effect::Command { id, menu } => {
            host.pick_command(&id, menu, tx);
            if !host.suggest().state.is_open() && directory_argument(&host.composer().text, host).is_some() {
                suggest_input(host, tx);
            }
        }
        Effect::FocusEditor => {
            host.suggest_mut().search.focused = false;
            if host.auto_focus_composer(tx) {
                host.composer_mut().focused = true;
            }
        }
        Effect::FocusSearch => {
            let keep_keyboard = host.composer().focused || host.auto_focus_composer(tx);
            let s = host.suggest_mut();
            s.search = TextEdit::new("");
            s.search.focused = keep_keyboard;
            host.composer_mut().focused = false;
        }
        Effect::Preview(id) => {
            let shell = host.shell_mode();
            let scope = host.prompt_scope();
            if let Some(entry) = history_index(&id).and_then(|i| host.prompts().entries(scope.as_deref(), shell).get(i).cloned()) {
                put_end(&entry, host.composer_mut());
                // Show the beginning of each previewed prompt (`editor.tsx:125-133`).
                tx.scroll_to_instant("editor-scroll", 0.0, 0.0);
            }
        }
        Effect::Apply { index, caret } => {
            let shell = host.shell_mode();
            let scope = host.prompt_scope();
            if let Some(entry) = host.prompts().entries(scope.as_deref(), shell).get(index).cloned() {
                let caret = caret.unwrap_or(entry.text.len());
                entry.put(host.composer_mut(), caret);
                tx.follow_edge();
                host.suggest_mut().search.focused = false;
                if host.auto_focus_composer(tx) {
                    host.composer_mut().focused = true;
                }
            }
        }
        Effect::Restore { saved, focus } => {
            saved.entry.put(host.composer_mut(), saved.caret);
            tx.follow_edge();
            if focus {
                host.suggest_mut().search.focused = false;
                if host.auto_focus_composer(tx) {
                    host.composer_mut().focused = true;
                }
            }
        }
        Effect::Select { id, complete } => {
            let pick = match &host.suggest().state {
                Popover::History { .. } => history_index(&id).map(Pick::History),
                Popover::Context(_) => Some(Pick::Mention(id)),
                Popover::CommandInline(_) | Popover::CommandMenu(_) => Some(Pick::Command(id)),
                Popover::Directory { .. } => Some(Pick::Directory { path: id, complete }),
                Popover::Closed | Popover::Browsing { .. } => None,
            };
            if let Some(pick) = pick {
                suggest(host, Event::Picked(pick), tx);
            }
        }
        Effect::Reveal(id) => {
            let (scroll, row) = match &host.suggest().state {
                Popover::Context(_) => ("mentions-scroll", format!("mention-{id}")),
                Popover::History { .. } => ("history-scroll", format!("history-row-{id}")),
                Popover::Directory { .. } => ("directory-scroll", format!("directory-{id}")),
                _ => ("commands-scroll", format!("command-{id}")),
            };
            tx.scroll_into_view_in(scroll, row);
        }
    }
}

/// The rows the keys can highlight, in order: a stale file search's aren't.
pub fn suggestion_ids(host: &dyn SuggestionsHost) -> Vec<String> {
    match &host.suggest().state {
        Popover::Context(list) => host.mention_suggestion_ids(&list.query),
        Popover::CommandInline(_) | Popover::CommandMenu(_) => host.slash_suggestion_ids(),
        Popover::Directory { list, .. } if !host.directory_stale(&list.query) => host.directory_suggestion_ids(&list.query),
        Popover::History { list, .. } => history_ids(host, &list.query),
        Popover::Closed | Popover::Browsing { .. } | Popover::Directory { .. } => Vec::new(),
    }
}

/// Whether `id` is among the rows the keys can currently highlight, checking history entries by
/// index without cloning prompt text or building the full history ID list.
pub fn has_suggestion_id(host: &dyn SuggestionsHost, id: &str) -> bool {
    match &host.suggest().state {
        Popover::History { list, .. } => history::has_history_id(host, &list.query, id),
        _ => suggestion_ids(host).iter().any(|x| x == id),
    }
}

/// After anything that can change the open list's rows: the highlight follows them
/// (`popover.results`), the `@` searches follow the query, and a mention with a space
/// that finds nothing ends, so `@` can still start prose.
pub fn refresh_suggestions(host: &mut dyn SuggestionsHost, tx: &mut Tx) {
    refresh_suggestions_with_ids(host, ReusedIds::None, None, tx);
}

/// Syncs searches and applies `reused_ids` when `before` still matches the open list, query,
/// and directory staleness after syncing (otherwise rebuilds via [`suggestion_ids`]), then
/// auto-closes an empty whitespace `@` mention query.
fn refresh_suggestions_with_ids(
    host: &mut dyn SuggestionsHost,
    reused_ids: ReusedIds<'_>,
    before: Option<&ListIdentity>,
    tx: &mut Tx,
) {
    host.sync_mention_search(tx);
    host.sync_directory_search(tx);
    if !host.suggest().state.is_open() {
        return;
    }
    let unchanged = before.is_some_and(|id| id.matches(host));
    let skip_results = unchanged
        && matches!(
            reused_ids,
            ReusedIds::HistoryMember(id)
                if matches!(
                    &host.suggest().state,
                    Popover::History { list, .. } if matches!(&list.active, machine::Active::Chosen(a) if a.as_str() == id)
                )
        );
    if !skip_results {
        let first_history;
        let ids: Option<Cow<'_, [String]>> = match (reused_ids, &host.suggest().state) {
            (ReusedIds::All(ids), _) if unchanged => Some(Cow::Borrowed(ids)),
            // `machine::results` for `Popover::History` keeps any active row that still matches
            // (both `First` and `Chosen`) and otherwise selects the first match.
            (_, Popover::History { list, .. })
                if list.active.id().is_some_and(|id| history::has_history_id(host, &list.query, id)) =>
            {
                None
            }
            (_, Popover::History { list, .. }) => {
                first_history = history::first_history_id(host, &list.query);
                Some(Cow::Borrowed(first_history.as_slice()))
            }
            _ => Some(Cow::Owned(suggestion_ids(host))),
        };
        if let Some(ids) = ids {
            let step = machine::step(&mut host.suggest_mut().state, Event::Results(&ids));
            for effect in step.effects {
                apply_suggestion(host, effect, tx);
            }
        }
    }
    let auto_close = matches!(
        &host.suggest().state,
        Popover::Context(list) if list.query.chars().any(char::is_whitespace) && host.mention_whitespace_empty(&list.query)
    );
    if auto_close {
        tx.instant();
        machine::step(&mut host.suggest_mut().state, Event::Close);
        host.sync_mention_search(tx);
    }
}

/// Stack-backed short UTF-8 buffer so `suggest_input` releases the immutable borrow on
/// `host.composer()` without heap-allocating active `@` / `/` / `/cd` tokens.
enum SmallStr {
    Inline { len: usize, buf: [u8; 128] },
    Heap(String),
}

impl SmallStr {
    fn new(s: &str) -> Self {
        if s.len() <= 128 {
            let mut buf = [0u8; 128];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            Self::Inline { len: s.len(), buf }
        } else {
            Self::Heap(s.to_owned())
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => std::str::from_utf8(&buf[..*len]).unwrap_or(""),
            Self::Heap(s) => s.as_str(),
        }
    }
}

/// The composer's text changed by typing (`input.changed`).
pub fn suggest_input(host: &mut dyn SuggestionsHost, tx: &mut Tx) {
    let is_context_open = matches!(host.suggest().state, Popover::Context(_));
    let (context_match, command, directory) = {
        let composer = host.composer();
        let caret = composer.text.floor_char_boundary(composer.range().1.min(composer.text.len()));
        let before = &composer.text[..caret];
        let context_match: Option<&str> = mention_trigger(before, is_context_open)
            .filter(|(at, _)| !composer.pills().any(|(r, _)| r.start <= *at && *at < r.end))
            .map(|(_, q)| q);
        let (command, directory): (Option<&str>, Option<(&str, &str)>) = if let Some(rest) = composer.text.strip_prefix('/') {
            if rest.find(char::is_whitespace).is_some() {
                (None, directory_argument(&composer.text, host))
            } else {
                (Some(rest), None)
            }
        } else {
            (None, None)
        };
        let (closed, open) = if is_context_open {
            (None, context_match)
        } else {
            (context_match, None)
        };
        let ev = Event::Input { context: closed, context_open: open, command, directory };
        if machine::is_noop(&host.suggest().state, &ev) {
            return;
        }
        (
            context_match.map(SmallStr::new),
            command.map(SmallStr::new),
            directory.map(|(c, q)| (SmallStr::new(c), SmallStr::new(q))),
        )
    };
    // The `/` list offers the commands a plugin enables.
    if command.is_some() {
        host.on_command_trigger();
    }
    let (closed, open) = if is_context_open {
        (None, context_match.as_ref().map(SmallStr::as_str))
    } else {
        (context_match.as_ref().map(SmallStr::as_str), None)
    };
    suggest(
        host,
        Event::Input {
            context: closed,
            context_open: open,
            command: command.as_ref().map(SmallStr::as_str),
            directory: directory.as_ref().map(|(c, q)| (c.as_str(), q.as_str())),
        },
        tx,
    );
}

/// The command and typed argument when the draft is `/name rest` and `name` completes as a
/// directory (`input.changed`, Desktop's `directoryCommands`).
fn directory_argument<'a>(text: &'a str, host: &dyn SuggestionsHost) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix('/')?;
    let space = rest.find(char::is_whitespace)?;
    let name = &rest[..space];
    if !host.is_directory_command(name) {
        return None;
    }
    Some((name, rest[space..].trim_start()))
}

/// Snapshot of the open popover's list kind, query, and directory staleness (excluding `active`)
/// used to verify a transition did not invalidate pre-computed IDs before reusing them.
enum ListIdentity {
    Context(SmallStr),
    CommandInline(SmallStr),
    CommandMenu(SmallStr),
    Directory { command: SmallStr, query: SmallStr, stale: bool },
    History(SmallStr),
}

impl ListIdentity {
    fn of(host: &dyn SuggestionsHost) -> Option<Self> {
        match &host.suggest().state {
            Popover::Context(list) => Some(Self::Context(SmallStr::new(&list.query))),
            Popover::CommandInline(list) => Some(Self::CommandInline(SmallStr::new(&list.query))),
            Popover::CommandMenu(list) => Some(Self::CommandMenu(SmallStr::new(&list.query))),
            Popover::Directory { command, list } => Some(Self::Directory {
                command: SmallStr::new(command),
                query: SmallStr::new(&list.query),
                stale: host.directory_stale(&list.query),
            }),
            Popover::History { list, .. } => Some(Self::History(SmallStr::new(&list.query))),
            Popover::Closed | Popover::Browsing { .. } => None,
        }
    }

    fn matches(&self, host: &dyn SuggestionsHost) -> bool {
        match (self, &host.suggest().state) {
            (Self::Context(q), Popover::Context(list))
            | (Self::CommandInline(q), Popover::CommandInline(list))
            | (Self::CommandMenu(q), Popover::CommandMenu(list))
            | (Self::History(q), Popover::History { list, .. }) => q.as_str() == list.query.as_str(),
            (Self::Directory { command, query, stale }, Popover::Directory { command: c, list }) => {
                command.as_str() == c.as_str()
                    && query.as_str() == list.query.as_str()
                    && *stale == host.directory_stale(&list.query)
            }
            _ => false,
        }
    }
}

/// The composer's keys while a list is open (`onKeyDown`); PageUp and PageDown, which the
/// lists don't page, stay with them. Short-circuits when closed so Backspace/Escape never
/// dirty the host's `Tracked` suggestion slot.
pub fn suggest_key(host: &mut dyn SuggestionsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.suggest().state.is_open() {
        return false;
    }
    let key = keys(ev, tx);
    let composing = host.composer().is_composing();
    let handled = if matches!(key, machine::Key::Step(_)) {
        // Build `ids` before syncing searches so `handled` matches pre-sync membership;
        // `suggest_with_ids` reuses `&ids` only if list, query, and directory staleness hold.
        let ids = suggestion_ids(host);
        suggest_with_ids(host, Event::Key { key, ids: &ids, composing }, ReusedIds::All(&ids), tx)
    } else {
        // `machine::key_down` reads `ids` only for `Key::Step(_)`.
        suggest(host, Event::Key { key, ids: &[], composing }, tx)
    };
    if handled {
        return true;
    }
    let plain = !(ev.mods.shift || ev.mods.alt || ev.mods.ctrl || ev.mods.cmd);
    plain && matches!(ev.key, Key::PageUp | Key::PageDown)
}

#[inline(never)]
fn history_key_in(
    host: &mut dyn SuggestionsHost,
    ev: &KeyEvent,
    tx: &mut Tx,
    open: fn(&mut Tx),
) -> bool {
    let (up, down) = (ev.key == Key::Up, ev.key == Key::Down);
    if !(up || down) || ev.mods.alt || ev.mods.ctrl || ev.mods.cmd || !host.composer().focused || !host.has_composer() {
        return false;
    }
    // The menus and pickers use the arrows themselves while open.
    if host.history_key_blocked() {
        return false;
    }
    if host.composer().anchor != host.composer().focus || host.composer().is_composing() {
        return false;
    }
    if ev.mods.shift {
        return up && open_history(host, tx, open);
    }
    let browsing = matches!(host.suggest().state, Popover::Browsing { .. });
    if host.suggest().state.is_open() {
        return false;
    }
    let (len, caret) = {
        let composer = host.composer();
        (composer.text.len(), composer.focus)
    };
    if !session_view::composer::history::can_step(up, len, caret, browsing) {
        return false;
    }
    let scope = host.prompt_scope();
    let entries = host.prompts().entries(scope.as_deref(), host.shell_mode()).len();
    let want_older = up
        && !host.shell_mode()
        && match &host.suggest().state {
            Popover::Browsing { index, .. } => *index + 1 == 40 || *index + 1 >= entries,
            Popover::Closed => entries == 0,
            _ => false,
        };
    if want_older {
        host.request_older_history(tx);
    }
    let draft = {
        let composer = host.composer();
        Saved { entry: Entry::of(composer), caret }
    };
    let stepped = suggest(host, Event::HistoryStep { up, len, caret, entries, draft }, tx);
    if stepped {
        tx.follow_edge();
    }
    stepped
}

/// ↑ and ↓ recall sent prompts (`history.step`); Shift+↑ on an empty draft opens the
/// history list (`history.open`).
#[inline]
pub fn history_key<H: SuggestionsHost + 'static>(host: &mut H, ev: &KeyEvent, tx: &mut Tx) -> bool {
    history_key_in(host, ev, tx, |tx: &mut Tx| {
        tx.read_layout("composer", |host: &mut H, rect, tx| apply_open_history(host, rect, tx));
    })
}

/// Shift+↑: the history list over an empty draft, its newest entry previewed.
fn open_history(host: &dyn SuggestionsHost, tx: &mut Tx, schedule: fn(&mut Tx)) -> bool {
    let scope = host.prompt_scope();
    if host.suggest().state.is_open() || host.prompts().entries(scope.as_deref(), host.shell_mode()).is_empty() || !host.composer().text.is_empty() {
        return false;
    }
    // Hold the empty editor's height while previewing a prompt. Read it
    // before this key commits so typing and sending need no feedback pass.
    schedule(tx);
    true
}

#[inline(never)]
fn apply_open_history(host: &mut dyn SuggestionsHost, rect: Option<[f32; 4]>, tx: &mut Tx) {
    let composer = host.composer();
    let saved = Saved { entry: Entry::of(composer), caret: composer.focus };
    let height = rect.map(|r| r[3].round()).filter(|h| h.is_finite() && *h > 0.0);
    let s = host.suggest_mut();
    s.search = TextEdit::new("");
    s.search.focused = true;
    host.composer_mut().focused = false;
    suggest(host, Event::HistoryOpen { first: "history:0".into(), saved, height }, tx);
}

/// The + menu's Commands (`commands.open`).
pub fn open_commands(host: &mut dyn SuggestionsHost, tx: &mut Tx) {
    let populated = !host.composer().text.trim().is_empty() || host.composer_has_attachments_or_quotes();
    let bare = host.composer().text == "/";
    suggest(host, Event::CommandsOpen { populated, bare }, tx);
}

/// The + menu's Context (`context.open`).
pub fn open_context(host: &mut dyn SuggestionsHost, tx: &mut Tx) {
    let needs_space = {
        let composer = host.composer();
        let start = composer.text.floor_char_boundary(composer.range().0.min(composer.text.len()));
        composer.text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
    };
    suggest(host, Event::ContextOpen { needs_space }, tx);
}

/// The draft's shell mode changed (`mode.shell`, `mode.normal`, `mode.synced`): only a
/// cancelled history preview has anything to do.
pub fn suggest_mode(host: &mut dyn SuggestionsHost) {
    let shell = host.shell_mode();
    let state = &host.suggest().state;
    if matches!(state, Popover::Closed)
        || (!shell
            && matches!(
                state,
                Popover::Context(_) | Popover::CommandInline(_) | Popover::CommandMenu(_) | Popover::Directory { .. }
            ))
    {
        return;
    }
    let effects = machine::step(&mut host.suggest_mut().state, Event::ModeSynced { shell }).effects;
    for effect in effects {
        if let Effect::Restore { saved, .. } = effect {
            saved.entry.put(host.composer_mut(), saved.caret);
        }
    }
}

/// Another draft replaced this one (`history.reset`): every list closes, and its searches.
pub fn suggest_drop(host: &mut dyn SuggestionsHost) {
    if !matches!(host.suggest().state, Popover::Closed) {
        machine::step(&mut host.suggest_mut().state, Event::HistoryReset);
    }
    host.close_mention_search();
    host.close_directory_search();
}

/// Something was attached or a comment added (`draft.edited`): recalled history is now the draft.
pub fn suggest_edited(host: &mut dyn SuggestionsHost) {
    if matches!(host.suggest().state, Popover::Browsing { .. }) {
        machine::step(&mut host.suggest_mut().state, Event::DraftEdited);
    }
}

/// The search field of the commands menu or the history list changed (`popover.query`).
pub fn suggest_query(host: &mut dyn SuggestionsHost, tx: &mut Tx) {
    let query = SmallStr::new(&host.suggest().search.text);
    suggest(host, Event::Query(query.as_str()), tx);
}

/// The pointer moved over a row (`popover.active`); a stale row isn't offered.
pub fn suggest_pointed(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    if host.suggest().state.active() == Some(id) {
        tx.live_only();
        return;
    }
    if matches!(host.suggest().state, Popover::History { .. }) {
        if !has_suggestion_id(host, id) {
            tx.live_only();
            return;
        }
        suggest_with_ids(host, Event::Pointed(id), ReusedIds::HistoryMember(id), tx);
        return;
    }
    let ids = suggestion_ids(host);
    if !ids.iter().any(|x| x == id) {
        tx.live_only();
        return;
    }
    suggest_with_ids(host, Event::Pointed(id), ReusedIds::All(&ids), tx);
}

/// A row's press (`popover.select`).
pub fn suggest_pick(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    apply_suggestion(host, Effect::Select { id: id.to_owned(), complete: false }, tx);
}

/// Each frame: focus left the history list's search, for the draft (`popover.close`, the
/// preview stays to edit) or anywhere else (`popover.dismiss`, the draft comes back), as
/// Desktop's list hears `pointerdown` and `focusin` outside it.
pub fn poll_suggestions(host: &mut dyn SuggestionsHost, tx: &mut Tx) -> bool {
    let s = host.suggest();
    if !s.state.is_history() || s.search.focused {
        return false;
    }
    let in_draft = host.composer().focused;
    suggest(host, if in_draft { Event::Close } else { Event::Dismiss }, tx);
    true
}

/// How the machine tells a key apart (`key.down`): Ctrl+N and Ctrl+P step as the arrows do.
fn keys(ev: &KeyEvent, tx: &Tx) -> machine::Key {
    use machine::Key as K;
    if let Some(step) = session_view::popover::nav_step_tx(ev, true, tx) {
        return K::Step(step);
    }
    // `prompt.stop`'s other keys (^G) cancel the list; its Escape stays Escape.
    if ev.key != Key::Escape && opencode_ui::keymap::Bind::Stop.matches_tx(ev, tx) {
        return K::Cancel;
    }
    let bare_enter = ev.key == Key::Enter
        && ev.mods == rune::Mods::default()
        && !tx.key_modifier_state().hyper()
        && !tx.key_modifier_state().xkb_meta();
    let accepts = bare_enter
        || opencode_ui::keymap::Bind::PROMPT
            .into_iter()
            .any(|b| b != opencode_ui::keymap::Bind::Newline && b.matches_tx(ev, tx));
    match &ev.key {
        Key::Escape => K::Escape,
        Key::Backspace => K::Backspace,
        Key::Tab => K::Tab,
        _ if accepts => K::Enter,
        _ => K::Other,
    }
}
