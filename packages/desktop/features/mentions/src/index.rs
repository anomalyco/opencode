//! The `@` popover's rows for a query, as Desktop's `contextList` builds them
//! (`composer/editor/interaction.ts:290-334`) over `composer/model.ts`'s sources: references, skills
//! and subagents (`context`, `:226-259`), sessions (`searchSessions`, `:360-407`), the files open in
//! the session's side tabs (`recent`, `:87-92`) and the server's file search (`searchContextFiles`,
//! `:408-415`). fuzzysort filters the first three and the open files by their label; sessions and
//! searched files are already matched and keep their order after them (`skipFilter`); then the rows
//! group as skills, agents, sessions, references, resources, open files and files
//! (`sortGroupsBy`). A query with a space lists only sessions. A frame asking for the same rows
//! again gets the list it built.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::file_rank::file_tab_path;

use crate::fuzzysort::{self, Target, rank_session_title};
use crate::wire::session_id_ok;
use crate::{FILE_LIMIT, Item, Kind, MentionsHost, Reference, SESSIONS, search, shown_path, title_of};

/// Host-supplied cache invalidation stamp for loaded sessions, projects, and open tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionsStamp {
    /// Identity and version of the host's sessions collection (e.g. `(Tracked::id, Tracked::version)`).
    pub sessions: (u64, u64),
    /// Identity and version of the host's projects collection.
    pub projects: (u64, u64),
    /// Version of the host's open tabs collection.
    pub tabs_version: u64,
    /// Number of open tabs.
    pub tabs_len: usize,
}

#[derive(Default)]
pub(crate) struct Cache {
    sessions: Option<Sessions>,
    items: Option<(ItemsKey, Rc<[Item]>)>,
}

#[derive(Clone, PartialEq, Eq)]
struct SessionsKey {
    server: ServerKey,
    route: Option<String>,
    directory: String,
    counts: (usize, usize, usize),
    /// Moves when a session is added, renamed or updated: the sessions' and projects' cells (a
    /// window holds another server's when it moves to it) and versions, and the tabs' version.
    stamp: ((u64, u64), (u64, u64), u64),
}

struct Session {
    id: String,
    title: String,
    description: String,
    local: bool,
    open: bool,
    updated: i64,
}

struct Sessions {
    key: SessionsKey,
    rows: Vec<Session>,
}

#[derive(Clone, PartialEq, Eq)]
enum FilesKey {
    Live { query: String, root: Option<search::FileRoot>, len: usize },
    Fixture { version: u64, len: usize },
}

impl FilesKey {
    fn matches_live(&self, query: &str, root: Option<&search::FileRoot>, len: usize) -> bool {
        matches!(self, Self::Live { query: q, root: r, len: l } if q == query && r.as_ref() == root && *l == len)
    }

    fn matches_fixture(&self, version: u64, len: usize) -> bool {
        matches!(self, Self::Fixture { version: v, len: l } if *v == version && *l == len)
    }

    fn estimated_bytes(&self) -> usize {
        match self {
            Self::Live { query, root, .. } => query
                .capacity()
                .saturating_add(root.as_ref().map_or(0, search::FileRoot::estimated_bytes)),
            Self::Fixture { .. } => 0,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ItemsKey {
    query: String,
    sessions: SessionsKey,
    /// The file search's answer (its query and length), or the fixture's version and file count.
    files: FilesKey,
    catalog: (usize, usize, usize),
    context_stamp: (u64, u64, u64),
    recent: Vec<String>,
    /// Current prompt attachments `(id, label, detail)` for `@` attachment mentions (`opencode#68157`).
    attachments: Vec<(String, String, String)>,
}

/// `sortGroupsBy`'s order (`interaction.ts:354`, `opencode#68157`).
fn group(item: &Item) -> u8 {
    match item.kind {
        Kind::Attachment => 0,
        Kind::Skill => 1,
        Kind::Agent => 2,
        Kind::Session => 3,
        Kind::Reference => 4,
        Kind::File if item.recent => 6,
        Kind::File => 7,
    }
}

/// Loaded root sessions and `extra` server matches, newest metadata winning, newest first.
pub fn merged_roots<'a>(sessions: &'a [SessionInfo], extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
    let mut by_id: HashMap<&str, &SessionInfo> = HashMap::new();
    for s in sessions.iter().filter(|s| s.parent.is_none()).chain(extra) {
        if by_id.get(s.id.as_str()).is_none_or(|old| s.updated >= old.updated) {
            by_id.insert(&s.id, s);
        }
    }
    let mut all: Vec<&SessionInfo> = by_id.into_values().collect();
    // `compareSessionTime` (`shell/layout/helpers.ts`): newest `updated ?? created` first,
    // then by id, a code unit at a time.
    all.sort_unstable_by(|a, b| b.active_ms().cmp(&a.active_ms()).then_with(|| a.id.encode_utf16().cmp(b.id.encode_utf16())));
    all
}

/// Sessions a mention can name: loaded roots and what the server found, newest first by
/// clamped recency (`MentionsHost::session_active_ms`), not the open one.
pub fn mention_sessions(host: &dyn MentionsHost) -> Vec<&SessionInfo> {
    let current = host.active_session_id();
    let server = host.server_key();
    let found = host.mentions().found_sessions_matching(&server, |a, b| host.same_peer_key(a, b));
    let mut all: Vec<&SessionInfo> = merged_roots(host.sessions(), found)
        .into_iter()
        .filter(|s| Some(s.id.as_str()) != current && session_id_ok(&s.id))
        .collect();
    all.sort_unstable_by(|a, b| {
        host.session_active_ms(b)
            .cmp(&host.session_active_ms(a))
            .then_with(|| a.id.encode_utf16().cmp(b.id.encode_utf16()))
    });
    all
}

/// Extracts open file paths from side-region tab keys, deduplicated in strip order with the
/// active file first (`plugins.files.opened()`, `host-apis.tsx:928-932, 1228-1231`).
pub fn recent_files_from_tabs(strip: &[String], active: Option<&str>) -> Vec<String> {
    let file = |key: &str| key.strip_prefix("file:").and_then(file_tab_path);
    let mut all: Vec<String> = Vec::new();
    for path in strip.iter().filter_map(|key| file(key)) {
        if !all.contains(&path) {
            all.push(path);
        }
    }
    match active.and_then(file) {
        Some(active) => std::iter::once(active.clone()).chain(all.into_iter().filter(|p| *p != active)).collect(),
        None => all,
    }
}

fn sessions_key_matches(
    key: &SessionsKey,
    route: Option<&str>,
    directory: &str,
    counts: (usize, usize, usize),
    stamp: ((u64, u64), (u64, u64), u64),
) -> bool {
    key.route.as_deref() == route
        && key.directory == directory
        && key.counts == counts
        && key.stamp == stamp
}

fn sessions_key_eq(a: &SessionsKey, b: &SessionsKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
    same_peer(&a.server, &b.server) && sessions_key_matches(a, b.route.as_deref(), &b.directory, b.counts, b.stamp)
}

fn items_key_eq(a: &ItemsKey, b: &ItemsKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
    a.query == b.query
        && sessions_key_eq(&a.sessions, &b.sessions, same_peer)
        && a.files == b.files
        && a.catalog == b.catalog
        && a.context_stamp == b.context_stamp
        && a.recent == b.recent
        && a.attachments == b.attachments
}

fn search_matches_scope(host: &dyn MentionsHost, server: &ServerKey, directory: &str) -> bool {
    let m = host.mentions();
    m.search_server.as_ref().is_some_and(|s| host.same_peer_key(s, server))
        && m.search_directory.as_deref() == Some(directory)
}

fn catalog_for<'a>(
    host: &'a dyn MentionsHost,
    server: &ServerKey,
    directory: &str,
) -> (&'a [Reference], &'a [crate::Skill], &'a [(String, String)]) {
    let m = host.mentions();
    if host.is_live() {
        let same = |a: &ServerKey, b: &ServerKey| host.same_peer_key(a, b);
        (
            m.references_for_matching(server, directory, same),
            m.skills_for_matching(server, directory, same),
            m.agents_for_matching(server, directory, same),
        )
    } else {
        (m.fixture_references(server), m.fixture_skills(server), m.fixture_agents(server))
    }
}

fn build_sessions(host: &dyn MentionsHost, key: SessionsKey) -> Sessions {
    let project = host.project_id_at(&key.directory);
    let mut labels = HashMap::new();
    let rows = mention_sessions(host)
        .into_iter()
        .map(|s| Session {
            id: s.id.to_string(),
            description: labels.entry((s.project.as_str(), s.directory.as_str())).or_insert_with(|| rune::text::collapse_whitespace_owned(host.project_label(s))).clone(),
            local: project.as_ref().is_none_or(|id| *id == s.project) || s.directory == key.directory,
            open: host.is_session_tab_open(&s.id),
            updated: host.session_active_ms(s),
            title: title_of(s),
        })
        .collect();
    Sessions { key, rows }
}

/// `plugins.files.opened()` with the selected one first: the files the routed session's side
/// tabs show, in strip order (`host-apis.tsx:928-932, 1228-1231`).
fn recent_files(host: &dyn MentionsHost) -> Vec<String> {
    let Some((strip, active)) = host.side_tab_keys() else { return Vec::new() };
    recent_files_from_tabs(&strip, active.as_deref())
}

/// The server's latest file search, which stays listed until the next answers; in the fixture,
/// its files as a search would find them (fuzzysort standing in for the server's), and none
/// for a query the live search skips (`search::next_files`).
fn searched_files(host: &dyn MentionsHost, server: &ServerKey, directory: &str, query: &str) -> Vec<String> {
    if host.is_live() {
        if !search_matches_scope(host, server, directory) {
            return Vec::new();
        }
        let search = &host.mentions().search;
        if !matches!(search.files_root(), Some(search::FileRoot::Workspace)) {
            return Vec::new();
        }
        return search.files().iter().map(|p| shown_path(p)).collect();
    }
    if query.trim().is_empty() || query.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    host.mentions().local_paths(query, FILE_LIMIT)
}

fn reference_files(host: &dyn MentionsHost, server: &ServerKey, directory: &str, reference: &Reference, query: &str) -> Vec<Item> {
    if !host.is_live() || !search_matches_scope(host, server, directory) {
        return Vec::new();
    }
    let search = &host.mentions().search;
    if search.files_query() != query
        || !search.files_root().is_some_and(|root| root.matches_reference(&reference.name, &reference.path))
    {
        return Vec::new();
    }
    search
        .files()
        .iter()
        .filter_map(|p| {
            let (absolute, label) = crate::resolve_reference_path(reference, p)?;
            Some(Item {
                key: ["file:", absolute.as_str()].concat(),
                kind: Kind::File,
                content: ["@", label.as_str()].concat(),
                label,
                description: String::new(),
                recent: false,
            })
        })
        .collect()
}

/// A row of the list as it last showed for the active server and directory: a pick lands after the
/// list has closed.
pub fn shown_mention(host: &dyn MentionsHost, key: &str) -> Option<Item> {
    let server = host.server_key();
    let directory = host.active_directory();
    let cache = host.mentions().cache.borrow();
    let (items_key, items) = cache.items.as_ref()?;
    if !host.same_peer_key(&items_key.sessions.server, &server) || items_key.sessions.directory != directory {
        return None;
    }
    items.iter().find(|i| i.key == key).cloned()
}

/// The popover's rows (`contextList`) shared via `Rc<[Item]>`, short-circuiting before
/// `side_tab_keys()` or `mention_attachments()` whenever `context_stamp()` and upstream keys match.
pub fn mention_items_shared(host: &dyn MentionsHost) -> Rc<[Item]> {
    let Some(query) = host.mention_query() else { return Rc::<[Item]>::from([]) };
    let m = host.mentions();
    let stamp = host.sessions_stamp();
    let server = host.server_key();
    let route = host.active_session_id();
    let directory = host.active_directory();
    let same = |a: &ServerKey, b: &ServerKey| host.same_peer_key(a, b);
    let counts = (host.sessions().len(), m.found_sessions_matching(&server, same).len(), stamp.tabs_len);
    let sessions_stamp = (stamp.sessions, stamp.projects, stamp.tabs_version);
    let (live_files, fixture_files) = if host.is_live() {
        if search_matches_scope(host, &server, &directory) {
            (Some((m.search.files_query(), m.search.files_root(), m.search.files().len())), None)
        } else {
            (Some(("", None, 0)), None)
        }
    } else {
        (None, Some((m.paths_version(), m.file_index.len())))
    };
    let (refs, skills, agents) = catalog_for(host, &server, &directory);
    let catalog = (refs.len(), skills.len(), agents.len());
    let context_stamp = host.context_stamp();
    let stamped = context_stamp != (0, 0, 0);

    let (reused_recent, reused_attachments) = {
        let cache = m.cache.borrow();
        let files_match = |files: &FilesKey| {
            if let Some((fq, root, len)) = live_files {
                files.matches_live(fq, root, len)
            } else if let Some((ver, len)) = fixture_files {
                files.matches_fixture(ver, len)
            } else {
                false
            }
        };
        if stamped
            && let Some((k, items)) = &cache.items
            && k.query == query
            && k.context_stamp == context_stamp
            && k.catalog == catalog
            && files_match(&k.files)
            && same(&k.sessions.server, &server)
            && sessions_key_matches(&k.sessions, route, &directory, counts, sessions_stamp)
        {
            return Rc::clone(items);
        }
        let reused_recent = if stamped
            && let Some((k, _)) = &cache.items
            && k.context_stamp.0 == context_stamp.0
            && same(&k.sessions.server, &server)
            && k.sessions.route.as_deref() == route
        {
            Some(k.recent.clone())
        } else {
            None
        };
        let reused_attachments = if stamped
            && let Some((k, _)) = &cache.items
            && k.context_stamp.1 == context_stamp.1
            && same(&k.sessions.server, &server)
            && (k.attachments.is_empty() || k.context_stamp.2 == context_stamp.2)
        {
            Some(k.attachments.clone())
        } else {
            None
        };
        (reused_recent, reused_attachments)
    };

    let recent = reused_recent.unwrap_or_else(|| recent_files(host));
    let attachments = reused_attachments.unwrap_or_else(|| attached_entries(host));
    let sessions_key = SessionsKey {
        server,
        route: route.map(str::to_owned),
        directory,
        counts,
        stamp: sessions_stamp,
    };
    let files = if let Some((fq, root, len)) = live_files {
        FilesKey::Live { query: fq.to_owned(), root: root.cloned(), len }
    } else {
        let (version, len) = fixture_files.unwrap_or((0, 0));
        FilesKey::Fixture { version, len }
    };
    let key = ItemsKey {
        query: query.to_owned(),
        sessions: sessions_key.clone(),
        files,
        catalog,
        context_stamp,
        recent,
        attachments,
    };
    let mut cache_ref = m.cache.borrow_mut();
    let cache = &mut *cache_ref;
    if cache.sessions.as_ref().is_none_or(|s| !sessions_key_eq(&s.key, &sessions_key, same)) {
        cache.sessions = Some(build_sessions(host, sessions_key));
        cache.items = None;
    }
    if let Some((k, items)) = &cache.items
        && items_key_eq(k, &key, same)
    {
        let extra = host.plugin_mention_items(&key.query);
        if extra.is_empty() {
            return Rc::clone(items);
        }
        let mut combined = Vec::with_capacity(items.len() + extra.len());
        combined.extend(items.iter().cloned());
        combined.extend(extra);
        return Rc::from(combined);
    }
    let rows = cache.sessions.as_ref().map_or(&[][..], |s| &s.rows[..]);
    let sessions = search_sessions(rows, &key.query);
    // Only session titles and attachment filenames hold spaces; fuzzy matches elsewhere would keep
    // the popover over prose (`interaction.ts:319-324`, `opencode#68157`).
    let items = if key.query.chars().any(char::is_whitespace) {
        let mut space_attachments: Vec<Item> = key
            .attachments
            .iter()
            .filter(|(_, label, _)| label.contains(' '))
            .map(|(id, label, detail)| attachment_item(id, label, detail))
            .collect();
        if !space_attachments.is_empty() {
            let needle = key.query.to_lowercase();
            let targets: Vec<[Target; 1]> = space_attachments.iter().map(|i| [Target::new(&i.label)]).collect();
            let objects: Vec<&[Target]> = targets.iter().map(|t| &t[..]).collect();
            let found = fuzzysort::go(&needle, &objects);
            let mut slots: Vec<Option<Item>> = space_attachments.into_iter().map(Some).collect();
            space_attachments = found.into_iter().filter_map(|i| slots[i].take()).collect();
        }
        space_attachments.extend(sessions);
        space_attachments
    } else {
        context_items(host, &key, sessions)
    };
    let builtin: Rc<[Item]> = Rc::from(items);
    cache.items = Some((key.clone(), Rc::clone(&builtin)));
    let extra = host.plugin_mention_items(&key.query);
    if extra.is_empty() {
        return builtin;
    }
    let mut combined = Vec::with_capacity(builtin.len() + extra.len());
    combined.extend(builtin.iter().cloned());
    combined.extend(extra);
    Rc::from(combined)
}

/// The popover's rows (`contextList`).
pub fn mention_items(host: &dyn MentionsHost) -> Vec<Item> {
    mention_items_shared(host).to_vec()
}

/// Everything but the sessions, filtered and grouped (`useFilteredList`'s `filterItems`).
fn context_items(host: &dyn MentionsHost, key: &ItemsKey, sessions: Vec<Item>) -> Vec<Item> {
    let server = &key.sessions.server;
    let directory = &key.sessions.directory;
    let (refs, skills_list, agents_list) = catalog_for(host, server, directory);
    if let Some((reference, _)) = crate::nested_reference(&key.query, refs) {
        return reference_files(host, server, directory, reference, &key.query);
    }
    let references = refs.iter().map(|r| Item {
        key: format!("reference:{}", r.path),
        kind: Kind::Reference,
        label: format!("@{}", r.name),
        description: collapse_whitespace(&r.description),
        content: format!("@{}", r.name),
        recent: false,
    });
    let skills = skills_list.iter().map(|s| Item {
        key: format!("skill:{}", s.id),
        kind: Kind::Skill,
        label: format!("@{}", s.id),
        description: collapse_whitespace(&s.description),
        content: format!("@{}", s.id),
        recent: false,
    });
    let agents = agents_list.iter().map(|(name, _)| Item {
        key: format!("agent:{name}"),
        kind: Kind::Agent,
        label: format!("@{name}"),
        description: String::new(),
        content: format!("@{name}"),
        recent: false,
    });
    let file = |path: &str, recent: bool| Item {
        key: ["file:", path].concat(),
        kind: Kind::File,
        label: path.to_owned(),
        description: String::new(),
        content: ["@", path].concat(),
        recent,
    };
    let recent = key.recent.iter().map(|p| file(p, true));
    let attached = key.attachments.iter().map(|(id, label, detail)| attachment_item(id, label, detail));
    let searched: Vec<Item> = searched_files(host, server, directory, &key.query).into_iter().filter(|p| !key.recent.contains(p)).map(|p| file(&p, false)).collect();
    let all: Vec<Item> = attached.chain(references).chain(skills).chain(agents).chain(sessions).chain(recent).chain(searched).collect();
    let needle = key.query.to_lowercase();
    let mut items = if needle.is_empty() {
        all
    } else {
        let skip = |i: &Item| i.kind == Kind::Session || (i.kind == Kind::File && !i.recent);
        let (skipped, filterable): (Vec<Item>, Vec<Item>) = all.into_iter().partition(skip);
        let targets: Vec<[Target; 1]> = filterable.iter().map(|i| [Target::new(&i.label)]).collect();
        let objects: Vec<&[Target]> = targets.iter().map(|t| &t[..]).collect();
        let found = fuzzysort::go(&needle, &objects);
        let mut filterable: Vec<Option<Item>> = filterable.into_iter().map(Some).collect();
        found.into_iter().filter_map(|i| filterable[i].take()).chain(skipped).collect()
    };
    // `groupItems` keeps each group's order; the groups sort stably by kind.
    items.sort_by_key(group);
    items
}

fn top_k_unstable_by<T>(items: &mut Vec<T>, keep: usize, mut cmp: impl FnMut(&T, &T) -> Ordering) {
    if keep == 0 {
        items.clear();
        return;
    }
    if items.len() > keep {
        items.select_nth_unstable_by(keep - 1, &mut cmp);
        items.truncate(keep);
    }
    items.sort_unstable_by(cmp);
}

/// `searchSessions`: not the open session; a bare `@` offers this project's, a query any whose
/// title words it starts (or whose id matches an exact session-ID query); this project's first,
/// then the closer match, those in a tab, the newest; at most 5.
fn search_sessions(rows: &[Session], query: &str) -> Vec<Item> {
    let exact_id = crate::parse_session_id_word(query);
    let mut found: Vec<(&Session, u8)> = rows
        .iter()
        .filter(|s| !query.is_empty() || s.local)
        .filter_map(|s| {
            let rank = if query.is_empty() || exact_id == Some(s.id.as_str()) {
                0
            } else {
                rank_session_title(&s.title, query)?
            };
            Some((s, rank))
        })
        .collect();
    top_k_unstable_by(&mut found, SESSIONS, |(a, x), (b, y)| {
        b.local
            .cmp(&a.local)
            .then(x.cmp(y))
            .then(b.open.cmp(&a.open))
            .then(b.updated.cmp(&a.updated))
            .then_with(|| a.id.encode_utf16().cmp(b.id.encode_utf16()))
    });
    found
        .into_iter()
        .map(|(s, _)| Item {
            key: ["session:", s.id.as_str()].concat(),
            kind: Kind::Session,
            content: ["@", s.title.as_str()].concat(),
            label: s.title.clone(),
            description: s.description.clone(),
            recent: false,
        })
        .collect()
}

fn attached_entries(host: &dyn MentionsHost) -> Vec<(String, String, String)> {
    let raw = host.mention_attachments();
    if raw.is_empty() {
        return Vec::new();
    }
    let pairs: Vec<(String, String)> = raw.iter().map(|a| (a.id.clone(), a.filename.clone())).collect();
    let labels = crate::attachment_mention_labels(&pairs, host.composer());
    raw.into_iter()
        .map(|a| {
            let label = labels.get(&a.id).cloned().unwrap_or(a.filename);
            let detail = if !a.detail.is_empty() && a.detail != label { a.detail } else { String::new() };
            (a.id, label, detail)
        })
        .collect()
}

fn collapse_whitespace(s: &str) -> String {
    rune::text::collapse_whitespace(s).into_owned()
}

fn attachment_item(id: &str, label: &str, detail: &str) -> Item {
    Item {
        key: ["attachment:", id].concat(),
        kind: Kind::Attachment,
        label: label.to_owned(),
        description: collapse_whitespace(detail),
        content: ["@", label].concat(),
        recent: false,
    }
}

impl Cache {
    pub(crate) fn has_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.sessions.as_ref().is_some_and(|s| same_peer(&s.key.server, server))
            || self.items.as_ref().is_some_and(|(k, _)| same_peer(&k.sessions.server, server))
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = 0usize;
        if let Some(s) = &self.sessions {
            total = total
                .saturating_add(sessions_key_bytes(&s.key, seen_bytes))
                .saturating_add(s.rows.capacity().saturating_mul(size_of::<Session>()));
            for row in &s.rows {
                total = total
                    .saturating_add(row.id.capacity())
                    .saturating_add(row.title.capacity())
                    .saturating_add(row.description.capacity());
            }
        }
        if let Some((key, items)) = &self.items {
            total = total
                .saturating_add(key.query.capacity())
                .saturating_add(sessions_key_bytes(&key.sessions, seen_bytes))
                .saturating_add(key.files.estimated_bytes())
                .saturating_add(key.recent.capacity().saturating_mul(size_of::<String>()))
                .saturating_add(
                    key.attachments
                        .capacity()
                        .saturating_mul(size_of::<(String, String, String)>()),
                )
                .saturating_add(items.len().saturating_mul(size_of::<Item>()));
            for r in &key.recent {
                total = total.saturating_add(r.capacity());
            }
            for (a, b, c) in &key.attachments {
                total = total
                    .saturating_add(a.capacity())
                    .saturating_add(b.capacity())
                    .saturating_add(c.capacity());
            }
            for item in items.iter() {
                total = total
                    .saturating_add(item.key.capacity())
                    .saturating_add(item.label.capacity())
                    .saturating_add(item.description.capacity())
                    .saturating_add(item.content.capacity());
            }
        }
        total
    }
}

fn sessions_key_bytes(key: &SessionsKey, seen_bytes: &mut HashSet<usize>) -> usize {
    crate::bytes::server_key_bytes(&key.server, seen_bytes)
        .saturating_add(key.route.as_ref().map_or(0, String::capacity))
        .saturating_add(key.directory.capacity())
}
