//! Ranking of what storage found: its rows as the surfaces' [`Row`]s, one line of context each.

use opencode_kit::model::{SessionInfo, SharedStr, intern_directory};
use opencode_search::fulltext::{self, Kind};

use super::plain::plain;
use super::{FulltextHost, ROWS, Row, Surface};

/// Characters of context a snippet shows around its first match.
const SNIPPET: usize = 90;

/// A row as storage keeps it.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) struct Stored {
    pub(super) server: String,
    pub(super) session: String,
    pub(super) entity: String,
    pub(super) kind: String,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) updated_ms: i64,
}

fn kind(stored: &str) -> Kind {
    match stored {
        "draft" => Kind::Draft,
        // A queued prompt is the user's words.
        "outbox" | "user" => Kind::UserPrompt,
        _ => Kind::AssistantReply,
    }
}

/// Ranks what storage found for `query`: the rows of root sessions the surface lists, with a
/// session's title as the list has it now, each with its line of context.
pub(super) fn fulltext_rank(host: &dyn FulltextHost, which: Surface, query: &str, stored: Vec<Stored>) -> Vec<Row> {
    let server = host.active_server_key();
    let archived = which == Surface::Palette && host.palette_archived();
    let home_project = (which == Surface::Home).then(|| host.home_selected_id()).flatten();
    let here = host
        .active_session_id()
        .and_then(|id| host.session(id))
        .and_then(|s| host.project_for_session(s))
        .map(|p| p.id.clone());
    let mut hits: Vec<fulltext::Hit> = Vec::new();
    // Each hit's row in what storage returned.
    let mut kept: Vec<(usize, Option<SessionInfo>)> = Vec::new();
    for (i, h) in stored.iter().enumerate() {
        if h.server != server {
            continue;
        }
        // A session the list doesn't have is shown as its tab saved it, or with storage's title.
        let listed = host.search_session(host.root_of(&h.session));
        let fallback = listed.is_none().then(|| fulltext_fallback(host, h)).flatten();
        let Some(info) = listed.or(fallback.as_ref()) else { continue };
        let project = host.project_for_session(info).map(|p| p.id.as_str());
        if info.is_archived() != archived || home_project.as_deref().is_some_and(|p| Some(p) != project) {
            continue;
        }
        let title = if h.title.is_empty() { info.title.to_string() } else { h.title.clone() };
        hits.push(fulltext::Hit {
            session: info.id.to_string(),
            entity: Some(h.entity.clone()),
            kind: kind(&h.kind),
            title,
            body: plain(&h.body),
            updated_ms: h.updated_ms,
            active_project: project.is_some() && project == home_project.as_deref().or(here.as_deref()),
        });
        kept.push((i, fallback));
    }
    fulltext::rank(&hits, query, host.now_ms(), 1)
        .into_iter()
        .filter_map(|r| {
            let hit = &hits[r.hit];
            let snippet = fulltext::snippet(&hit.body, query, SNIPPET)?;
            let (at, fallback) = &kept[r.hit];
            let message = hit.entity.clone().filter(|_| matches!(stored[*at].kind.as_str(), "user" | "assistant"));
            Some(Row { session: hit.session.clone(), kind: hit.kind, message, snippet, more: r.more, fallback: fallback.clone() })
        })
        .take(ROWS)
        .collect()
}

/// Stored row `h`'s session when the list doesn't have it: as a tab saved it (its title and
/// folder), else with storage's title. None with neither.
fn fulltext_fallback(host: &dyn FulltextHost, h: &Stored) -> Option<SessionInfo> {
    let tab = host.tab_title_and_dir(&h.session).filter(|(title, _)| !title.is_empty());
    let (title, directory) = match tab {
        Some((t, d)) => (t.to_owned(), d.to_owned()),
        None if !h.title.is_empty() => (h.title.clone(), String::new()),
        None => return None,
    };
    Some(SessionInfo { id: SharedStr::from(h.session.as_str()), title: title.into_boxed_str(), directory: intern_directory(&directory), updated: h.updated_ms, ..SessionInfo::default() })
}
