//! Palette entry construction, ranking, filtering, and keyboard list navigation.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::SearchFold;
use opencode_search::case_fold::lower_query;
use opencode_search::file_rank::{file_tab_path, parse_path_and_line};
use opencode_search::query::{Highlight, cycle};
use opencode_ui::keymap::Bind;
use rune::{Chord, Key, KeyEvent, Tx};
use rustc_hash::FxHashMap;

use crate::{PaletteCommand, SwitcherHost, SwitcherMode, project_or_dir, quick_open, search_index, servers, session_index, shown};

/// `ENTRY_LIMIT`: the empty query's commands, files and recent sessions; `DialogSessionSearch`'s
/// recent sessions (`RECENT_LIMIT`); and a query's local session matches (`ENTRY_LIMIT * 10`).
pub const RECENT: usize = 5;
pub const RECENT_SESSIONS: usize = 10;
pub const MATCHES: usize = 50;

/// The palette's opening rows over a session, in this order (`palette.ts:57-60,160-165`): New
/// session, Previous and Next session, then every `featured` command, then Toggle review.
pub const COMMON: [&str; 3] = ["session.new", "previous-tab", "next-tab"];
pub const COMMON_VIEW: [&str; 1] = ["side"];

/// The opening rows on Home (`HomeCommandPalette`).
pub const HOME_COMMON: [&str; 5] = ["settings", "previous-tab", "next-tab", "previous-unread", "next-unread"];

/// Search commands' own entry: the commands-only palette doesn't list itself.
pub const COMMAND_SEARCH_ID: &str = "commands";

/// The command that opens the archived sessions' search.
pub const ARCHIVED_SEARCH_ID: &str = "sessions.archived";

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Action {
    /// A session on the server the window works against.
    Session(String),
    /// A session on another server (`⇧⌘F` searches them all).
    RemoteSession { server: ServerKey, id: String },
    /// A project on a server: picking it updates the project filter (`scope::choose`).
    Project { server: ServerKey, id: String, directory: String },
    /// Clears the active project filter inside the inline project picker.
    AllProjects,
    /// A new session in a project's folder: the first row of the Sessions tab narrowed to it.
    NewSession { server: ServerKey, directory: String },
    /// A command's id in the host command catalog.
    Command(&'static str),
    /// A workspace file's path, from the session's folder.
    File(String),
    /// A Settings row or page, by its settings search id (`settings/palette.ts`).
    Setting(String),
}

#[derive(Clone, Debug, Hash)]
pub struct Entry {
    pub key: String,
    pub action: Action,
    pub title: String,
    /// A session's project id, for its icon.
    pub project: String,
    /// A session's project, a command's description.
    pub description: String,
    /// A command's keymap entry, whose chord the row shows.
    pub hint: Option<Bind>,
    /// A plugin command's chord, which has no keymap entry.
    pub chord: Option<Chord>,
    pub group: &'static str,
    pub updated: Option<i64>,
    /// The session is open as a tab.
    pub open: bool,
    /// The session is archived: its row dims (`shell/commands/dialog.tsx:261`, `:267`).
    pub archived: bool,
}

/// Exact structural stamp invalidating [`MatchesCache`] whenever any input to [`matches_for`] moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MatchesStamp {
    mode: SwitcherMode,
    is_home: bool,
    unified: bool,
    locale: &'static str,
    sessions_ver: (u64, u64),
    projects_ver: (u64, u64),
    search_ver: (u64, u64),
    host_rev: u64,
    loaded_rev: u64,
    /// Guards against un-bumped external resizes of `pub Switcher::loaded`; every in-crate
    /// writer bumps `loaded_rev`.
    loaded_len: usize,
    files_settled_rev: u64,
    remotes_hash: u64,
    filter_hash: u64,
    picking: bool,
    command: bool,
}

/// Per-switcher cache of ranked [`matches_for`] results and [`crate::order::Order::present`] output,
/// eliminating duplicate ranking passes between `poll` and `view::dialog` on the same frame.
#[derive(Default)]
pub(crate) struct MatchesCache {
    stamp: Option<MatchesStamp>,
    /// Up to 2 cached `(query, ranked_entries)` slots: active query plus any held `shown.held(q)`.
    matches: Vec<(String, Arc<[Entry]>)>,
    /// Last presented `(query, selection_anchor, entries)` after `Order::present`.
    presented: Option<(String, Option<String>, Arc<[Entry]>)>,
}

impl MatchesCache {
    pub(crate) fn clear(&mut self) {
        self.stamp = None;
        self.matches.clear();
        self.matches.shrink_to_fit();
        self.presented = None;
    }

    fn sync_stamp(&mut self, stamp: MatchesStamp) {
        if self.stamp != Some(stamp) {
            self.stamp = Some(stamp);
            self.matches.clear();
            self.presented = None;
        }
    }
}

fn matches_stamp(host: &dyn SwitcherHost) -> Option<MatchesStamp> {
    let host_rev = host.palette_data_rev()?;
    let sw = host.switcher();
    let mut rh = DefaultHasher::new();
    sw.remotes.len().hash(&mut rh);
    for r in &sw.remotes {
        r.rev.hash(&mut rh);
    }
    Some(MatchesStamp {
        mode: sw.mode,
        is_home: host.is_home(),
        unified: host.unified_search(),
        locale: opencode_i18n::locale().id(),
        sessions_ver: host.sessions_version(),
        projects_ver: host.projects_version(),
        search_ver: host.session_search().version(),
        host_rev,
        loaded_rev: sw.loaded_rev,
        loaded_len: sw.loaded.len(),
        files_settled_rev: sw.files_settled_rev,
        remotes_hash: rh.finish(),
        filter_hash: {
            let mut fh = DefaultHasher::new();
            sw.filter.hash(&mut fh);
            fh.finish()
        },
        picking: crate::scope::picking(host),
        command: sw.is_command_mode(host.unified_search()),
    })
}

/// Which of a server's sessions a search lists (`createServerSessionEntries`' `includeArchived`,
/// `shell/commands/palette.ts:272-274`, `:386`, `:435-441`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listed {
    /// The sessions that aren't archived: the palette, and a session search with nothing typed
    /// (its recent rows never list an archived session).
    Active,
    /// The archived ones alone (the Inbox's former Archived search).
    Archived,
    /// Both: a typed session search also finds archived sessions
    /// (`session-search.tsx:30`, anomalyco/opencode#66356).
    Both,
}

impl Listed {
    /// What the list shows for `q` typed in `mode`.
    pub(crate) fn of(mode: SwitcherMode, q: &str) -> Listed {
        if q.trim().is_empty() && mode != SwitcherMode::Archived { Listed::Active } else { Listed::asked(mode) }
    }

    /// What a server is asked for in `mode` (it is asked once something is typed).
    pub(crate) fn asked(mode: SwitcherMode) -> Listed {
        match mode {
            SwitcherMode::Archived => Listed::Archived,
            SwitcherMode::Sessions | SwitcherMode::QuickOpen => Listed::Both,
            SwitcherMode::All | SwitcherMode::Commands => Listed::Active,
        }
    }

    /// Whether a session that is `archived` or not is among them.
    pub(crate) fn has(self, archived: bool) -> bool {
        match self {
            Listed::Active => !archived,
            Listed::Archived => archived,
            Listed::Both => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move { Next, Previous, NextSection, PreviousSection, First, Last }

/// `needle`'s letters appear in `hay` in order, as the server's fuzzy file search matches them.
fn subsequence(hay: &str, needle: &str) -> bool {
    let mut letters = hay.chars();
    needle.chars().all(|c| letters.any(|h| h == c))
}

/// Pre-folded query matching case- and accent-insensitively via [`SearchFold`] (keeping accents
/// that appear in the query), with a zero-allocation fast path for ASCII haystacks.
pub(crate) struct FoldQuery<'a> {
    fold: SearchFold,
    folded: Cow<'a, str>,
    ascii: bool,
}

impl<'a> FoldQuery<'a> {
    /// Folds `q` without trimming whitespace, borrowing it when already lowercase ASCII.
    #[inline]
    pub(crate) fn new(q: &'a str) -> Self {
        if q.is_ascii() {
            return Self {
                fold: SearchFold::default(),
                folded: lower_query(q),
                ascii: true,
            };
        }
        let fold = SearchFold::for_query(q);
        let folded = fold.fold(q);
        let ascii = folded.is_ascii();
        Self { fold, folded: Cow::Owned(folded), ascii }
    }

    /// Returns whether `hay` contains `q` under [`SearchFold`].
    #[inline]
    pub(crate) fn matches(&self, hay: &str) -> bool {
        if self.folded.is_empty() {
            return true;
        }
        if hay.is_ascii() {
            return self.ascii && opencode_search::case_fold::contains_fold(hay, &self.folded);
        }
        self.fold.fold(hay).contains(&*self.folded)
    }
}

fn folded_pair(hay: &str, needle_lower: &str) -> (String, String) {
    // Lowercasing `İ` leaves `i` + combining dot above, which would otherwise count as an accent.
    let needle: Cow<'_, str> = if needle_lower.contains("i\u{307}") {
        Cow::Owned(needle_lower.replace("i\u{307}", "i"))
    } else {
        Cow::Borrowed(needle_lower)
    };
    let fold = SearchFold::for_query(&needle);
    (fold.fold(hay), fold.fold(&needle))
}

/// Case- and accent-insensitive subsequence match against an already-lowercased `needle_lower`.
fn subsequence_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        let mut bytes = hay.bytes();
        return needle_lower.bytes().all(|n| bytes.any(|h| h.to_ascii_lowercase() == n));
    }
    let (hay, needle) = folded_pair(hay, needle_lower);
    subsequence(&hay, &needle)
}

/// Case- and accent-insensitive substring check against an already-lowercased `needle_lower`.
#[inline]
pub(crate) fn contains_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        return opencode_search::case_fold::contains_fold(hay, needle_lower);
    }
    let (hay, needle) = folded_pair(hay, needle_lower);
    hay.contains(needle.as_str())
}

/// Case- and accent-insensitive prefix check against an already-lowercased `needle_lower`.
fn starts_with_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        return hay.as_bytes().get(..needle_lower.len()).is_some_and(|p| p.eq_ignore_ascii_case(needle_lower.as_bytes()));
    }
    let (hay, needle) = folded_pair(hay, needle_lower);
    hay.starts_with(needle.as_str())
}

fn matches_lower(e: &Entry, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let (id, group) = match &e.action {
        Action::Session(id) | Action::RemoteSession { id, .. } => (id.as_str(), ""),
        Action::Command(_) | Action::Setting(_) => ("", e.group),
        Action::File(path) => (path.as_str(), e.group),
        Action::Project { .. } | Action::AllProjects | Action::NewSession { .. } => ("", ""),
    };
    if let Some(exact) = crate::parse_session_id(q)
        && id == exact
    {
        return true;
    }
    [e.title.as_str(), e.description.as_str(), id, group].iter().any(|t| contains_fold(t, q))
}

/// `matchesCommandPaletteEntry`: a case-insensitive substring of the title, description, id or,
/// for commands, the group name (the server matches sessions by title, so "Session" must not
/// match every session).
pub fn matches(e: &Entry, q: &str) -> bool {
    let q = q.trim();
    q.is_empty() || matches_lower(e, &lower_query(q))
}

/// `rankCommandPaletteEntries`: commands lead, then projects, sessions (those whose title holds
/// `q` ahead of those only their messages or a looser match found, then open tabs first, then
/// the newest), settings and files.
pub fn rank(entries: Vec<Entry>, q: &str) -> Vec<Entry> {
    let kind = |e: &Entry| match e.action {
        Action::Command(_) => 0u8,
        Action::Project { .. } | Action::AllProjects | Action::NewSession { .. } => 1,
        Action::Session(_) | Action::RemoteSession { .. } => 2,
        Action::Setting(_) => 3,
        Action::File(_) => 4,
    };
    let q_lower = lower_query(q.trim());
    let titled = |e: &Entry| !q_lower.is_empty() && contains_fold(&e.title, &q_lower);
    let sessions = |a: &Entry, b: &Entry| {
        if kind(a) == 2 && kind(b) == 2 { titled(b).cmp(&titled(a)).then(b.open.cmp(&a.open)).then(b.updated.cmp(&a.updated)) } else { std::cmp::Ordering::Equal }
    };
    let mut indexed: Vec<(usize, Entry)> = entries.into_iter().enumerate().collect();
    indexed.sort_unstable_by(|(ia, a), (ib, b)| kind(a).cmp(&kind(b)).then_with(|| sessions(a, b)).then_with(|| ia.cmp(ib)));
    indexed.into_iter().map(|(_, e)| e).collect()
}

/// `searchListMove`: arrows (and macOS Ctrl+N/P via `nav_step_tx`) step and wrap, ⌘ or ⌥ with
/// arrows jump sections, Home and End go to the ends. Other Shift and Ctrl keys stay with the field.
pub fn move_for(ev: &KeyEvent, tx: &Tx) -> Option<Move> {
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        return Some(if step > 0 { Move::Next } else { Move::Previous });
    }
    let mac = tx.key_platform() == rune::KeyPlatform::Mac;
    if ev.mods.shift || ev.mods.ctrl || (ev.mods.logo && !(mac && ev.mods.cmd)) {
        return None;
    }
    let section = ev.mods.alt || (mac && ev.mods.cmd);
    match ev.key {
        Key::Down if section => Some(Move::NextSection),
        Key::Up if section => Some(Move::PreviousSection),
        Key::Home if ev.mods == Default::default() => Some(Move::First),
        Key::End if ev.mods == Default::default() => Some(Move::Last),
        _ => None,
    }
}

/// `searchListTarget`: the row a move lands on, given each row's section. A section move lands
/// on a section's first row; up goes to the start of the current section first.
pub fn target(sections: &[&str], index: usize, mv: Move) -> Option<usize> {
    let count = sections.len();
    if count == 0 {
        return None;
    }
    let index = index.min(count - 1);
    let start = |at: usize| (0..=at).rev().find(|&i| i == 0 || sections[i - 1] != sections[i]).unwrap_or(0);
    Some(match mv {
        Move::First => 0,
        Move::Last => count - 1,
        Move::Next => cycle(count, Some(index), 1),
        Move::Previous => cycle(count, Some(index), -1),
        Move::PreviousSection => {
            let current = start(index);
            if index > current { current } else { start(current.checked_sub(1).unwrap_or(count - 1)) }
        }
        Move::NextSection => {
            let current = start(index);
            (current + 1..count).find(|&i| sections[i] != sections[current]).unwrap_or(0)
        }
    })
}

/// The project name a row shows: the project's, or the directory's last part.
pub fn project_label(host: &dyn SwitcherHost, s: &SessionInfo) -> String {
    project_or_dir(host.project_for_session(s), &s.directory)
}

/// Deduplicates root sessions in `sessions` plus `extra` (strictly newer `updated` winning so
/// live `sessions` beat equal-timestamp cached `extra` rows) and sorts once by `active_ms`
/// descending, then by UTF-16 code units of `id`.
fn merged_roots_by<'a>(
    sessions: &'a [SessionInfo],
    extra: &'a [SessionInfo],
    active_ms: impl Fn(&SessionInfo) -> i64,
) -> Vec<&'a SessionInfo> {
    let cap = sessions.iter().filter(|s| s.parent.is_none()).count().saturating_add(extra.len());
    let mut by_id: FxHashMap<&'a str, &'a SessionInfo> = FxHashMap::with_capacity_and_hasher(cap, Default::default());
    for s in sessions.iter().filter(|s| s.parent.is_none()).chain(extra) {
        if by_id.get(s.id.as_str()).is_none_or(|old| s.updated > old.updated) {
            by_id.insert(&s.id, s);
        }
    }
    let mut all: Vec<(i64, &'a SessionInfo)> = by_id.into_values().map(|s| (active_ms(s), s)).collect();
    // Newest activity first, then by id, a code unit at a time (unique IDs make this a strict total order).
    all.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.encode_utf16().cmp(b.1.id.encode_utf16())));
    all.into_iter().map(|(_, s)| s).collect()
}

/// Loaded root sessions and `extra` server matches, newest metadata winning, newest first.
pub fn merged_roots<'a>(sessions: &'a [SessionInfo], extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
    merged_roots_by(sessions, extra, SessionInfo::active_ms)
}

/// Convenience wrapper over [`merged_roots`] reading the host's loaded sessions and ordering by
/// the host's recency timestamp (`SwitcherHost::session_active_ms`).
pub fn merged_roots_for<'a>(host: &'a dyn SwitcherHost, extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
    merged_roots_by(host.sessions(), extra, |s| host.session_active_ms(s))
}

/// The session whose folder the palette searches for files: Desktop lists files only where
/// the palette opens over a session (`DialogCommandPalette`), not on Home.
pub(crate) fn files_session(host: &dyn SwitcherHost) -> Option<&str> {
    let sw = host.switcher();
    let unified = host.unified_search();
    let mode_ok = if unified { sw.mode == SwitcherMode::Sessions } else { sw.mode == SwitcherMode::All };
    if mode_ok && !crate::scope::picking(host) && !sw.is_command_mode(unified) {
        host.active_session_id()
    } else {
        None
    }
}

fn cached_matches_with_stamp(host: &dyn SwitcherHost, q: &str, stamp: Option<MatchesStamp>) -> Arc<[Entry]> {
    let Some(stamp) = stamp else {
        return Arc::from(matches_for(host, q));
    };
    let sw = host.switcher();
    if let Some(hit) = {
        let cache = sw.matches_cache.borrow();
        (cache.stamp == Some(stamp))
            .then(|| cache.matches.iter().find(|(cq, _)| cq == q).map(|(_, rows)| Arc::clone(rows)))
            .flatten()
    } {
        return hit;
    }
    let built: Arc<[Entry]> = Arc::from(matches_for(host, q));
    let mut cache = sw.matches_cache.borrow_mut();
    cache.sync_stamp(stamp);
    if cache.matches.len() >= 2 {
        cache.matches.remove(0);
    }
    cache.matches.push((q.to_owned(), Arc::clone(&built)));
    built
}

/// Cached [`matches_for`] keyed on `(q, mode, data_rev / versions)` so `poll` and `view::dialog`
/// share one ranking pass per frame in `O(1)`.
pub(crate) fn cached_matches_for(host: &dyn SwitcherHost, q: &str) -> Arc<[Entry]> {
    cached_matches_with_stamp(host, q, matches_stamp(host))
}

/// Shared zero-clone view of [`entries`] read directly by `view::dialog` in `O(1)`.
pub(crate) fn entries_cached(host: &dyn SwitcherHost) -> Arc<[Entry]> {
    let sw = host.switcher();
    let q = sw.query();
    let stamp = matches_stamp(host);
    let rows = cached_matches_with_stamp(host, q, stamp);
    if let Some(was) = sw.shown.held(q).filter(|_| rows.is_empty() && searching(host)) {
        return cached_matches_with_stamp(host, was, stamp);
    }
    let Some(stamp) = stamp else {
        return Arc::from(sw.order.borrow_mut().present(q, rows.to_vec(), &sw.active));
    };
    let anchor = match &sw.active {
        Highlight::Chosen { key, .. } => Some(key.as_str()),
        Highlight::First => None,
    };
    if let Some(hit) = {
        let cache = sw.matches_cache.borrow();
        (cache.stamp == Some(stamp))
            .then(|| {
                cache
                    .presented
                    .as_ref()
                    .filter(|(pq, pa, _)| pq == q && pa.as_deref() == anchor)
                    .map(|(_, _, p)| Arc::clone(p))
            })
            .flatten()
    } {
        return hit;
    }
    let presented: Arc<[Entry]> = Arc::from(sw.order.borrow_mut().present(q, rows.to_vec(), &sw.active));
    let mut cache = sw.matches_cache.borrow_mut();
    cache.sync_stamp(stamp);
    cache.presented = Some((q.to_owned(), anchor.map(str::to_owned), Arc::clone(&presented)));
    presented
}

/// The list: the typed query's matches; while it's searched with none yet, the rows on screen
/// before it (`shown.rs`).
pub fn entries(host: &dyn SwitcherHost) -> Vec<Entry> {
    entries_cached(host).to_vec()
}

/// The highlighted row's key: the one picked under this query, else the first.
pub fn active(host: &dyn SwitcherHost, entries: &[Entry]) -> Option<String> {
    host.switcher().active.resolve(entries.iter().map(|e| e.key.as_str()))
}

/// What shows where the rows would be when there are none.
pub(crate) fn empty(host: &dyn SwitcherHost) -> shown::Empty {
    let sw = host.switcher();
    sw.shown.empty(sw.query(), searching(host), sw.failed_now())
}

/// A search for the typed query is still out: the server's sessions (live, after its pause)
/// or the folder's files.
pub(crate) fn searching(host: &dyn SwitcherHost) -> bool {
    let sw = host.switcher();
    if crate::scope::picking(host) || sw.is_command_mode(host.unified_search()) {
        return false;
    }
    let q = sw.query();
    // A source that hasn't heard the typed query yet is about to search it.
    let sessions = asks_sessions(host, q) && (sw.sessions.query() != Some(q) || sw.sessions.loading());
    // A large list's index is still building for a typed query.
    let index = sw.mode != SwitcherMode::Commands && !(sw.mode == SwitcherMode::QuickOpen && host.unified_search()) && !q.trim().is_empty() && search_index::is_building_for_switcher(host);
    let files = files_session(host).is_some() && {
        let clean = parse_path_and_line(q).0;
        !clean.is_empty() && (sw.files.query() != Some(clean.as_str()) || sw.files.loading())
    };
    sessions || index || files || servers::remotes_searching(host, q)
}

/// Whether the server's session search asks about `q`: live, not on commands or projects alone,
/// and typed, the archived list (archived sessions aren't loaded, so it lists the newest with
/// no query), or narrowed to a project (whose older sessions may not be loaded).
pub(crate) fn asks_sessions(host: &dyn SwitcherHost, q: &str) -> bool {
    let mode = host.switcher().mode;
    let unified = host.unified_search();
    mode != SwitcherMode::Commands
        && !(mode == SwitcherMode::QuickOpen && unified)
        && !crate::scope::picking(host)
        && !host.switcher().is_command_mode(unified)
        && host.live_server().is_some()
        && (!q.is_empty() || mode == SwitcherMode::Archived || (mode == SwitcherMode::Sessions && host.unified_search()) || crate::scope::active(host).is_some())
}

/// Everything matching `q`: commands, sessions, settings and files.
pub(crate) fn matches_for(host: &dyn SwitcherHost, q: &str) -> Vec<Entry> {
    if let Some(pq) = crate::scope::pick_query(host) {
        return crate::scope::picker_entries(host, pq);
    }
    let sw = host.switcher();
    let all = host.palette_commands_arc();
    let commands_group = opencode_i18n::t!("palette.group.commands");
    let command = |c: &PaletteCommand| Entry {
        hint: c.hint,
        chord: c.chord,
        ..row(format!("command:{}", c.id), Action::Command(c.id), c.title.clone(), c.description.clone(), commands_group)
    };
    if let Some(cq) = sw.command_query(host.unified_search()) {
        let q_lower = lower_query(cq);
        let query = LowerQuery::new(&q_lower);
        let match_all = cq.is_empty() || query.matches(commands_group);
        let cmds = all
            .iter()
            .filter(|c| c.id != COMMAND_SEARCH_ID && (match_all || query.matches(&c.title) || query.matches(&c.description)))
            .map(command);
        return if cq.is_empty() { cmds.collect() } else { cmds.chain(settings_entries(host, cq, &q_lower)).collect() };
    }
    if sw.mode == SwitcherMode::Commands {
        let trimmed = q.trim();
        let query = FoldQuery::new(trimmed);
        // `Action::Command` has `id = ""` in `matches_lower`, so `parse_session_id` cannot match it.
        let match_all = trimmed.is_empty() || query.matches(commands_group);
        return all
            .iter()
            .filter(|c| c.id != COMMAND_SEARCH_ID && (match_all || query.matches(&c.title) || query.matches(&c.description)))
            .map(command)
            .collect();
    }
    // The unified dialog's Projects tab: projects alone, their sessions have a tab of their own.
    if sw.mode == SwitcherMode::QuickOpen && host.unified_search() {
        return quick_open::projects(host, q);
    }
    if sw.mode == SwitcherMode::Sessions && host.unified_search() {
        let active_group = if q.is_empty() { opencode_i18n::t!("palette.group.recentSessions") } else { opencode_i18n::t!("home.sessions.search.sessions") };
        let archived_group = opencode_i18n::t!("sidebar.inbox.section.archived");
        let active = searched_sessions(host, q, active_group, Listed::Active, session_index::session_matches(host, q, active_group, Listed::Active));
        let archived = searched_sessions(host, q, archived_group, Listed::Archived, session_index::session_matches(host, q, archived_group, Listed::Archived));
        let files = if q.is_empty() { recent_files(host) } else { found_files(host, q) };
        return crate::scope::new_session(host, q, active_group).into_iter().chain(active).chain(archived).chain(files).collect();
    }
    let archived = sw.mode == SwitcherMode::Archived;
    let group = match () {
        _ if archived => opencode_i18n::t!("sidebar.inbox.section.archived"),
        _ if q.is_empty() => opencode_i18n::t!("palette.group.recentSessions"),
        _ => opencode_i18n::t!("command.category.session"),
    };
    let listed = Listed::of(sw.mode, q);
    // A project's tasks live in its inbox.
    let sessions = session_index::session_matches(host, q, group, listed);
    match sw.mode {
        // Without the unified dialog (`unified_search`), as before it: the recent rows end with the
        // way to the archived ones (beyond Desktop, `palette.ts:435-441`), and Quick Open lists
        // projects ahead of their sessions (`DialogSessionSearch`'s `items`).
        SwitcherMode::Sessions if q.is_empty() && !host.unified_search() => {
            return searched_sessions(host, q, group, listed, sessions).into_iter().chain(archived_entry(host)).collect();
        }
        SwitcherMode::QuickOpen => return quick_open::projects(host, q).into_iter().chain(searched_sessions(host, q, group, listed, sessions)).collect(),
        SwitcherMode::Sessions | SwitcherMode::Archived => {
            let found = searched_sessions(host, q, group, listed, sessions);
            return crate::scope::new_session(host, q, group).into_iter().chain(found).collect();
        }
        SwitcherMode::All | SwitcherMode::Commands => {}
    }
    let all_sessions = if !host.switcher().remotes.is_empty() {
        // Merge every online visible server's sessions (`createAllServerSessionEntries`, `opencode#67779`).
        every_server(host, q, group, listed, sessions, RECENT)
    } else {
        sessions
    };
    if q.is_empty() {
        // `preferredCommandEntries` over a session; Home's first five (`HomeCommandPalette`).
        let common: Vec<Entry> = if host.is_home() {
            HOME_COMMON.iter().filter_map(|id| all.iter().find(|c| c.id == *id)).map(command).collect()
        } else {
            let pick = |ids: &[&str]| ids.iter().filter_map(|id| all.iter().find(|c| c.id == *id)).collect::<Vec<_>>();
            pick(&COMMON).into_iter().chain(all.iter().filter(|c| c.featured)).chain(pick(&COMMON_VIEW)).map(command).collect()
        };
        return common.into_iter().chain(recent_files(host)).chain(all_sessions.into_iter().take(RECENT)).collect();
    }
    let trimmed = q.trim();
    let q_lower = lower_query(trimmed);
    let query = FoldQuery::new(trimmed);
    let match_all_commands = trimmed.is_empty() || query.matches(commands_group);
    let found: Vec<Entry> = all
        .iter()
        .filter(|c| match_all_commands || query.matches(&c.title) || query.matches(&c.description))
        .map(command)
        .chain(quick_open::projects(host, q).into_iter().take(if host.unified_search() && crate::scope::active(host).is_none() { RECENT } else { 0 }))
        .chain(all_sessions)
        .chain(settings_entries(host, q, &q_lower))
        .chain(found_files(host, q))
        .collect();
    rank(found, q)
}

/// `sessions` and every other server's matches: those whose title holds `q` first, then newest
/// first; with no query, the newest `limit`.
fn every_server(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed, sessions: Vec<Entry>, limit: usize) -> Vec<Entry> {
    let tag = servers::own_tag(host);
    let located = sessions.into_iter().map(|e| Entry { description: servers::located(&e.description, tag.as_deref()), ..e });
    let mut rows: Vec<(usize, Entry)> = located.chain(servers::remote_matches(host, q, group, listed)).enumerate().collect();
    if q.is_empty() && rows.len() > limit {
        rows.select_nth_unstable_by(limit, cmp_updated_desc);
        rows.truncate(limit);
    }
    let q_lower = lower_query(q.trim());
    let titled = |e: &Entry| !q_lower.is_empty() && contains_fold(&e.title, &q_lower);
    rows.sort_unstable_by(|a, b| titled(&b.1).cmp(&titled(&a.1)).then_with(|| cmp_updated_desc(a, b)));
    rows.into_iter().map(|(_, e)| e).collect()
}

fn cmp_updated_desc((ia, a): &(usize, Entry), (ib, b): &(usize, Entry)) -> std::cmp::Ordering {
    b.updated.cmp(&a.updated).then_with(|| ia.cmp(ib))
}

/// The session search's rows: every server's, newest first, or the newest with no query.
fn searched_sessions(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed, sessions: Vec<Entry>) -> Vec<Entry> {
    let recent = recent_limit(host);
    if !host.switcher().remotes.is_empty() {
        // Every server's sessions, newest first (`session-search.tsx:73-79`).
        return every_server(host, q, group, listed, sessions, recent);
    }
    if q.is_empty() {
        return sessions.into_iter().take(recent).collect();
    }
    rank(sessions, q)
}

/// How many of the newest sessions an empty query lists: the unified dialog's session tabs are
/// where to look over them; the palette lists a few under its commands.
pub(crate) fn recent_limit(host: &dyn SwitcherHost) -> usize {
    let tab = matches!(host.switcher().mode, SwitcherMode::Sessions | SwitcherMode::Archived);
    if tab && host.unified_search() { MATCHES } else { RECENT_SESSIONS }
}

/// The "Show archived sessions" command as the empty session search's last row, under Archived.
fn archived_entry(host: &dyn SwitcherHost) -> Option<Entry> {
    let all = host.palette_commands_arc();
    let c = all.iter().find(|c| c.id == ARCHIVED_SEARCH_ID)?;
    let group = opencode_i18n::t!("sidebar.inbox.section.archived");
    Some(Entry { hint: c.hint, chord: c.chord, ..row(format!("command:{}", c.id), Action::Command(c.id), c.title.clone(), String::new(), group) })
}

/// Settings' rows for the query (`createSettingsPaletteEntries`): the settings search's best
/// five, servers and projects left out, a title starting with the query first.
fn settings_entries(host: &dyn SwitcherHost, q: &str, value: &str) -> Vec<Entry> {
    let found = host.palette_settings(q);
    let mut prefix = Vec::with_capacity(5);
    let mut other = Vec::with_capacity(5);
    for e in found {
        if starts_with_fold(&e.title, value) {
            prefix.push(e);
            if prefix.len() == 5 {
                break;
            }
        } else if other.len() < 5 {
            other.push(e);
        }
    }
    let need = 5 - prefix.len();
    prefix
        .into_iter()
        .chain(other.into_iter().take(need))
        .map(|e| {
            let description = if e.where_ == e.title { String::new() } else { e.where_ };
            row(format!("setting:{}", e.id), Action::Setting(e.id), e.title, description, opencode_i18n::t!("palette.group.settings"))
        })
        .collect()
}

/// `recentFileEntries`: the files open in the side panel, the shown one first.
fn recent_files(host: &dyn SwitcherHost) -> Vec<Entry> {
    let Some(sid) = files_session(host) else { return Vec::new() };
    let Some((active_key, all_keys)) = host.side_tab_keys(sid) else { return Vec::new() };
    let path = |key: &str| key.strip_prefix("file:").and_then(file_tab_path);
    let active = active_key.and_then(path);
    let mut paths: Vec<String> = active.clone().into_iter().collect();
    paths.extend(all_keys.iter().filter_map(|k| path(k)).filter(|p| Some(p) != active.as_ref()));
    paths.into_iter().take(RECENT).map(file_entry).collect()
}

/// The server's files for the query (`file.searchFiles`). Until it answers this query, the
/// files it found before whose letters still come in order (its search is fuzzy), in its
/// order, then the folder's known files that contain the query, so rows hold their places
/// between keystrokes.
fn found_files(host: &dyn SwitcherHost, q: &str) -> Vec<Entry> {
    let Some(sid) = files_session(host) else { return Vec::new() };
    let clean = parse_path_and_line(q).0;
    let found = host.switcher().files.settled();
    if found.is_some_and(|f| f.query == clean) {
        return found.into_iter().flat_map(|f| f.items.iter().cloned()).map(file_entry).collect();
    }
    let needle = lower_query(&clean);
    let found = found.into_iter().flat_map(|f| f.items.iter()).filter(|p| subsequence_fold(p, &needle));
    let known = host.local_workspace_files(sid, &clean, MATCHES);
    let mut out: Vec<String> = Vec::new();
    for p in found.chain(known.iter()) {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    out.into_iter().take(MATCHES).map(file_entry).collect()
}

fn file_entry(path: String) -> Entry {
    row(format!("file:{path}"), Action::File(path.clone()), path, String::new(), opencode_i18n::t!("palette.group.files"))
}

/// A row with no project, chord or time that isn't an open or archived session.
fn row(key: String, action: Action, title: String, description: String, group: &'static str) -> Entry {
    Entry { key, action, title, project: String::new(), description, hint: None, chord: None, group, updated: None, open: false, archived: false }
}
