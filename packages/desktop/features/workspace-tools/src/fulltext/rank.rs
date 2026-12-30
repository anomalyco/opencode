//! Ranking of what storage found: its rows as the surfaces' [`Row`]s, one line of context each.

use opencode_kit::model::{OptTimestamp, SessionInfo, SharedStr, intern_directory};
use opencode_search::fulltext::{self, Kind};

use super::{FulltextHost, QueryScope, ROWS, Row};

/// Characters of context a snippet shows around its first match.
const SNIPPET: usize = 90;

/// A row from storage with `body` already stripped to plain text off the UI thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) struct Stored {
    pub(super) server: String,
    pub(super) session: String,
    pub(super) entity: String,
    pub(super) kind: String,
    pub(super) project_dir: String,
    pub(super) parent_id: Option<String>,
    pub(super) archived: bool,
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

fn matches_project(want_id: &str, want_dir: Option<&str>, got_id: &str, got_dir: &str) -> bool {
    got_id == want_id && want_dir.is_none_or(|dir| dir == got_dir)
}

/// Ranks what storage found for `(query, scope)`: the rows of root sessions the surface lists,
/// with a session's title as the list has it now, each with its line of context.
pub(super) fn fulltext_rank(
    host: &mut dyn FulltextHost,
    scope: &QueryScope,
    query: &str,
    mut stored: Vec<Stored>,
) -> Vec<Row> {
    if stored.is_empty() {
        return Vec::new();
    }
    let mut ranked = None;
    if host.with_server_scope(&scope.server, &mut |scoped_host: &dyn FulltextHost| {
        ranked = Some(rank_with_host(scoped_host, true, scope, query, std::mem::take(&mut stored)));
    }) {
        return ranked.unwrap_or_default();
    }
    rank_with_host(host, false, scope, query, stored)
}

fn rank_with_host(
    host: &dyn FulltextHost,
    has_server_meta: bool,
    scope: &QueryScope,
    query: &str,
    stored: Vec<Stored>,
) -> Vec<Row> {
    let server = scope.server.as_str();
    let home_project = scope.project.as_deref();
    let home_project_dir = scope.project_dir.as_deref();
    let here = has_server_meta
        .then(|| {
            host.active_session_id_for(server)
                .and_then(|id| host.session(id))
                .and_then(|s| host.project_for_session(s))
                .map(|p| {
                    let dir = host.project_dir_key(&p.directory);
                    (p.id.clone(), (!dir.is_empty()).then(|| dir.into_owned()))
                })
        })
        .flatten();
    let mut hits: Vec<fulltext::Hit> = Vec::new();
    // Whether each kept hit is a user/assistant message, plus its optional fallback session info.
    let mut kept: Vec<(bool, Option<SessionInfo>)> = Vec::new();
    for h in stored {
        if h.server != server {
            continue;
        }
        // A session the list doesn't have is shown as its tab saved it, or with storage's title.
        let listed = has_server_meta
            .then(|| {
                host.search_session(host.root_of(&h.session))
                    .or_else(|| h.parent_id.as_deref().and_then(|p| host.search_session(host.root_of(p))))
            })
            .flatten();
        let fallback = listed.is_none().then(|| fulltext_fallback(host, has_server_meta, server, &h)).flatten();
        let Some(info) = listed.or(fallback.as_ref()) else { continue };
        let project = has_server_meta
            .then(|| host.project_for_session(info))
            .flatten()
            .map(|p| (p.id.as_str(), host.project_dir_key(&p.directory)));
        let project_ok = home_project.is_none_or(|want_id| {
            project.as_ref().is_some_and(|(id, dir)| matches_project(want_id, home_project_dir, id, dir))
        });
        if !scope.archived.matches(info.is_archived()) || !project_ok {
            continue;
        }
        let active_project = home_project.is_some()
            || here.as_ref().is_some_and(|(want_id, want_dir)| {
                project.as_ref().is_some_and(|(id, dir)| matches_project(want_id, want_dir.as_deref(), id, dir))
            });
        let title = if info.title.is_empty() { h.title } else { info.title.to_string() };
        let is_message = matches!(h.kind.as_str(), "user" | "assistant");
        hits.push(fulltext::Hit {
            session: info.id.to_string(),
            entity: Some(h.entity),
            kind: kind(&h.kind),
            title,
            body: h.body,
            updated_ms: h.updated_ms,
            active_project,
        });
        kept.push((is_message, fallback));
    }
    fulltext::rank(&hits, query, host.now_ms(), 1)
        .into_iter()
        .filter_map(|r| {
            let hit = &mut hits[r.hit];
            let snippet = fulltext::snippet(&hit.body, query, SNIPPET)
                .or_else(|| leading_snippet(&hit.body, SNIPPET))?;
            let (is_message, fallback) = &mut kept[r.hit];
            let message = if *is_message { hit.entity.take() } else { None };
            Some(Row {
                session: std::mem::take(&mut hit.session),
                kind: hit.kind,
                message,
                snippet,
                more: r.more,
                fallback: fallback.take(),
            })
        })
        .take(ROWS)
        .collect()
}

/// Fallback preview when FTS5 matched outside the available plain-text snippet (for example past
/// the query hydration budget, inside stripped Markdown, or across tokenizer splits).
fn leading_snippet(body: &str, width: usize) -> Option<fulltext::Snippet> {
    if body.is_empty() {
        return None;
    }
    let end = body.char_indices().nth(width).map_or(body.len(), |(i, _)| i);
    Some(fulltext::Snippet {
        text: body[..end].to_owned(),
        marks: Vec::new(),
        cut_before: false,
        cut_after: end < body.len(),
    })
}

/// Stored row `h`'s session when the list doesn't have it: a loaded archived root, an open tab's
/// saved title and folder, or storage's cached root metadata when allowed by the host.
fn fulltext_fallback(
    host: &dyn FulltextHost,
    has_server_meta: bool,
    server: &str,
    h: &Stored,
) -> Option<SessionInfo> {
    if h.parent_id.is_some() {
        return None;
    }
    if has_server_meta && let Some(info) = host.archived_session(&h.session) {
        return Some(info.clone());
    }
    let tab = host.tab_title_and_dir_for(server, &h.session).filter(|(title, _)| !title.is_empty());
    let (title, directory) = match tab {
        Some((t, d)) => (t.to_owned(), d.to_owned()),
        None if !h.title.is_empty() && host.allow_fallback_session(server, &h.session, h.archived) => {
            (h.title.clone(), h.project_dir.clone())
        }
        None => return None,
    };
    let mut info = SessionInfo {
        id: SharedStr::from(h.session.as_str()),
        title: title.into_boxed_str(),
        directory: intern_directory(&directory),
        updated: h.updated_ms,
        ..SessionInfo::default()
    };
    if h.archived {
        info.set_archived(OptTimestamp::some(h.updated_ms.max(1)));
    }
    Some(info)
}
