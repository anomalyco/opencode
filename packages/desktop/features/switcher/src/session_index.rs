use std::collections::HashSet;

use opencode_kit::model::SessionInfo;
use opencode_search::SearchArena;
use opencode_search::case_fold::LowerQuery;
use rustc_hash::FxHashMap;

use crate::entries::{Action, Entry, Listed, MATCHES, project_label, recent_limit};
use crate::search_index::{self, Scope};
use crate::{SwitcherHost, SwitcherMode, is_automation, title_of};

/// Parses a direct session ID query (raw `ses_...` or `@session:ses_...`) for command-palette
/// and session-search lookup inputs (`packages/util/src/session-mention.ts::parseSessionID`,
/// `opencode#67779`).
pub fn parse_session_id(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("@session:") {
        if let Some(suffix) = rest.strip_prefix("ses_")
            && suffix.len() == 26
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Some(rest);
        }
        return None;
    }
    // Deliberate safety guard beyond official `parseSessionID`: also reject URI path/query/fragment delimiters.
    if trimmed.len() > 20
        && trimmed.starts_with("ses_")
        && !trimmed.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
    {
        return Some(trimmed);
    }
    None
}

/// Per-id entries from `Switcher::loaded` keeping only the strictly increasing `updated`
/// prefix-maxima in original slice order. Any later duplicate with `updated <= prev.updated`
/// can never win `sw.loaded.iter().find(|x| x.id == s.id && x.updated >= s.updated)`, so
/// `partition_point` reproduces that scan exactly without allocating in the unique-id case.
enum LoadedSlot<'a> {
    One(&'a SessionInfo),
    Many(Vec<&'a SessionInfo>),
}

impl<'a> LoadedSlot<'a> {
    fn push(&mut self, s: &'a SessionInfo) {
        match self {
            Self::One(first) if s.updated > first.updated => {
                let prev = *first;
                *self = Self::Many(vec![prev, s]);
            }
            Self::Many(list) if list.last().is_none_or(|last| s.updated > last.updated) => list.push(s),
            Self::One(_) | Self::Many(_) => {}
        }
    }

    fn first_at_least(&self, updated: i64) -> Option<&'a SessionInfo> {
        match self {
            Self::One(first) => (first.updated >= updated).then_some(*first),
            Self::Many(list) => list.get(list.partition_point(|x| x.updated < updated)).copied(),
        }
    }
}

/// The palette's sessions for `q`: the loaded roots from the shared index
/// (`search_index`), and the sessions the server found that aren't loaded, in one
/// order (score, then newest); a session in both shows its newer copy. `listed`: which of them,
/// archived or not. A session tab narrowed to a project (`scope.rs`) lists that project's alone.
pub(crate) fn session_matches(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed) -> Vec<Entry> {
    let trimmed = q.trim();
    let sw = host.switcher();
    let limit = if trimmed.is_empty() { recent_limit(host) } else { MATCHES };
    let filter = crate::scope::active(host);
    // Another server's project: its rows are that server's (`servers.rs`).
    if filter.is_some_and(|f| f.server != host.active_server()) {
        return Vec::new();
    }
    let within = |s: &SessionInfo| filter.is_none_or(|f| host.project_for_session(s).is_some_and(|p| p.id == f.id));
    // A project's newest: the ones loaded and the page its server sent, newest first.
    if trimmed.is_empty() && filter.is_some() {
        return crate::merged_roots_for(host, &sw.loaded)
            .into_iter()
            .filter(|s| s.parent.is_none() && listed.has(s.is_archived()) && !is_automation(&s.title) && within(s))
            .take(limit)
            .map(|s| entry(host, s, group))
            .collect();
    }
    let fulltext = crate::fulltext_rows_cached(host, q);
    // Unified `All` shares `Sessions`' fuzzy title matcher instead of strict substring-only
    // `CommandTitles`, so multi-word queries with gaps or punctuation still match titles.
    let titles = sw.mode == SwitcherMode::All && !host.unified_search();
    let scope = match (filter, listed) {
        (Some(f), _) => {
            let archived = match listed {
                Listed::Active => Some(false),
                Listed::Archived => Some(true),
                Listed::Both => None,
            };
            Scope::Project { project: f.id.clone(), archived }
        }
        (None, _) if titles => Scope::CommandTitles,
        (None, Listed::Active) => Scope::Palette { archived: false },
        (None, Listed::Archived) => Scope::Palette { archived: true },
        (None, Listed::Both) => Scope::Sessions,
    };
    let cached_hits = search_index::find_sessions_cached(host, scope, q, limit);
    let loaded_cap = if !cached_hits.is_empty() { sw.loaded.len() } else { 0 };
    let mut loaded_by_id: FxHashMap<&str, LoadedSlot<'_>> =
        FxHashMap::with_capacity_and_hasher(loaded_cap, Default::default());
    if loaded_cap > 0 {
        for s in &sw.loaded {
            loaded_by_id.entry(s.id.as_str()).and_modify(|slot| slot.push(s)).or_insert(LoadedSlot::One(s));
        }
    }
    let mut hits: Vec<(i32, i64, &SessionInfo)> = Vec::with_capacity(cached_hits.len());
    let mut hit_ids: HashSet<&str> = HashSet::with_capacity(cached_hits.len());
    for (score, updated, id) in cached_hits.iter() {
        let Some(s) = search_index::search_session(host, id) else { continue };
        let s = loaded_by_id.get(s.id.as_str()).and_then(|slot| slot.first_at_least(s.updated)).unwrap_or(s);
        // The newer copy may be listed otherwise now (unarchived from its row, or archived).
        if (!titles && !listed.has(s.is_archived())) || !within(s) {
            continue;
        }
        hit_ids.insert(s.id.as_str());
        hits.push((*score, *updated, s));
    }
    // Match loaded and host-known sessions by session ID (including exact archived or subagent IDs,
    // `shell/commands/palette.ts:345,412-416`, `opencode#67779`).
    if !trimmed.is_empty() {
        let query = LowerQuery::new(trimmed);
        let exact_id = crate::parse_session_id(q);
        for s in sw.loaded.iter().chain(host.sessions().iter()) {
            let exact = exact_id == Some(s.id.as_str()) && (sw.mode != SwitcherMode::Sessions || !host.unified_search() || listed.has(s.is_archived()));
            if !(exact || (s.parent.is_none() && listed.has(s.is_archived()) && query.matches(&s.id) && within(s))) {
                continue;
            }
            if hit_ids.insert(s.id.as_str()) {
                let score = if exact { i32::MAX } else { 0 };
                hits.push((score, host.session_active_ms(s), s));
            }
        }
    }
    // The server's finds are few: ranked here, against the same scores.
    let found: Vec<&SessionInfo> = sw
        .loaded
        .iter()
        .filter(|s| listed.has(s.is_archived()) && within(s) && search_index::search_session(host, &s.id).is_none() && !hit_ids.contains(s.id.as_str()))
        .collect();
    if !found.is_empty() {
        if trimmed.is_empty() {
            hits.extend(found.iter().filter(|s| !is_automation(&s.title)).map(|s| (0, host.session_active_ms(s), *s)));
        } else {
            let mut arena = SearchArena::default();
            for s in &found {
                arena.push(&title_of(s));
            }
            let context = |i: usize| Some((0, host.session_active_ms(found[i])));
            let ranked = if titles { arena.ranked_titles(q, MATCHES, context) } else { arena.ranked_scored(q, MATCHES, context) };
            hits.extend(ranked.into_iter().map(|(score, updated, i)| (score, updated, found[i])));
        }
        // Score, then newest; the unique session id breaks ties so the O(N) top-K cut is exact.
        fn cmp(a: &(i32, i64, &SessionInfo), b: &(i32, i64, &SessionInfo)) -> std::cmp::Ordering {
            b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| a.2.id.cmp(&b.2.id))
        }
        if limit > 0 && hits.len() > limit {
            hits.select_nth_unstable_by(limit - 1, cmp);
        }
        hits.truncate(limit);
        hits.sort_unstable_by(cmp);
        // Refresh `hit_ids` to include appended `found` rows and exclude any dropped by `truncate`.
        if !fulltext.is_empty() {
            hit_ids.clear();
            hit_ids.extend(hits.iter().map(|(_, _, s)| s.id.as_str()));
        }
    }
    // Then the sessions only their messages match (full text), in its order; each row shows
    // its line of context.
    for r in fulltext.iter() {
        if !hit_ids.contains(r.session.as_str())
            && let Some(s) = search_index::search_session(host, &r.session).or(r.fallback.as_ref())
            && within(s)
            && listed.has(s.is_archived())
        {
            hit_ids.insert(s.id.as_str());
            hits.push((0, host.session_active_ms(s), s));
        }
    }
    hits.into_iter().map(|(_, _, s)| entry(host, s, group)).collect()
}

/// Session `s`'s row on the window's own server.
fn entry(host: &dyn SwitcherHost, s: &SessionInfo, group: &'static str) -> Entry {
    Entry {
        key: format!("session:{}", s.id),
        action: Action::Session(s.id.to_string()),
        title: title_of(s),
        project: s.project.as_str().to_owned(),
        description: project_label(host, s),
        hint: None,
        chord: None,
        group,
        updated: Some(host.session_active_ms(s)),
        open: host.is_tab_open(None, &s.id),
        archived: s.is_archived(),
    }
}