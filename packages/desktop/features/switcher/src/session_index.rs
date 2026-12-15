use opencode_kit::model::SessionInfo;
use opencode_search::SearchArena;

use crate::entries::{Action, Entry, Listed, MATCHES, RECENT, RECENT_SESSIONS, contains_fold, project_label};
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

/// The palette's sessions for `q`: the loaded roots from the shared index
/// (`search_index`), and the sessions the server found that aren't loaded, in one
/// order (score, then newest); a session in both shows its newer copy. `listed`: which of them,
/// archived or not.
pub(crate) fn session_matches(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed) -> Vec<Entry> {
    let sw = host.switcher();
    let filter = sw.filter.as_deref();
    if filter.is_some_and(|f| f.server != host.active_server()) { return Vec::new(); }
    let within = |s: &SessionInfo| filter.is_none_or(|f| host.project_for_session(s).is_some_and(|p| p.id == f.id));
    let entry = |s: &SessionInfo| Entry {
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
    };
    if sw.mode == SwitcherMode::Sessions && q.is_empty() && host.project_filter_enabled() {
        return crate::merged_roots_for(host, &sw.loaded).into_iter()
            .filter(|s| s.parent.is_none() && !s.is_archived() && !is_automation(&s.title) && within(s))
            .map(entry)
            .collect();
    }
    let limit = if q.is_empty() { RECENT_SESSIONS.max(RECENT) } else { MATCHES };
    let fulltext = crate::fulltext_rows_cached(host, q);
    let mut hits: Vec<(i32, i64, &SessionInfo)> = Vec::new();
    let titles = sw.mode == SwitcherMode::All;
    let scope = match (listed, filter) {
        (_, Some(f)) => Scope::Project(f.id.clone()),
        _ if titles => Scope::CommandTitles,
        (Listed::Active, _) => Scope::Palette { archived: false },
        (Listed::Archived, _) => Scope::Palette { archived: true },
        (Listed::Both, _) => Scope::Sessions,
    };
    for (score, updated, id) in search_index::find_sessions(host, scope, q, limit) {
        let Some(s) = search_index::search_session(host, &id) else { continue };
        let s = sw.loaded.iter().find(|x| x.id == s.id && x.updated >= s.updated).unwrap_or(s);
        // The newer copy may be listed otherwise now (unarchived from its row, or archived).
        if !within(s) || (!titles && !listed.has(s.is_archived())) {
            continue;
        }
        hits.push((score, updated, s));
    }
    let needle = q.trim().to_lowercase();
    let exact_id = crate::parse_session_id(q);
    // Match loaded and host-known sessions by session ID (including exact archived or subagent IDs,
    // `shell/commands/palette.ts:345,412-416`, `opencode#67779`).
    if !needle.is_empty() {
        for s in sw.loaded.iter().chain(host.sessions().iter()) {
            let exact = exact_id == Some(s.id.as_str());
            if !(exact || (s.parent.is_none() && listed.has(s.is_archived()) && contains_fold(&s.id, &needle))) {
                continue;
            }
            if within(s) && !hits.iter().any(|(_, _, h)| h.id == s.id) {
                let score = if exact { i32::MAX } else { 0 };
                hits.push((score, host.session_active_ms(s), s));
            }
        }
    }
    // The server's finds are few: ranked here, against the same scores.
    let found: Vec<&SessionInfo> = sw
        .loaded
        .iter()
        .filter(|s| listed.has(s.is_archived()) && within(s) && search_index::search_session(host, &s.id).is_none() && !hits.iter().any(|(_, _, h)| h.id == s.id))
        .collect();
    if !found.is_empty() {
        if needle.is_empty() {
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
    }
    // Then the sessions only their messages match (full text), in its order; each row shows
    // its line of context.
    for r in fulltext.iter() {
        if !hits.iter().any(|(_, _, s)| s.id == r.session)
            && let Some(s) = search_index::search_session(host, &r.session).or(r.fallback.as_ref())
            && within(s)
        {
            hits.push((0, host.session_active_ms(s), s));
        }
    }
    hits.into_iter().map(|(_, _, s)| entry(s)).collect()
}
