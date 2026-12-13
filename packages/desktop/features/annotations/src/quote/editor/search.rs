//! The `@` path search of the comment field: the fixture's files at once, or the server's search.

use opencode_kit::client::Server;
use rune::{TextEdit, Tx};
use serde_json::Value;

use super::super::QuoteHost;
use super::super::comment;

/// Replaces a mention `token` in `draft` with `@path `.
pub fn insert_mention(draft: &mut TextEdit, path: &str, token: &comment::Token) {
    let text = format!("@{path} ");
    draft.set_selection(token.start, token.end);
    draft.insert(&text);
}

/// Dispatches a prepared `@` path search, returning immediate items or spawning an async fetch.
pub fn dispatch_path_search(
    search: PathSearch, latest: &mut rune::Latest<(rune::machine::Attempt, Option<Vec<String>>)>,
    attempt: rune::machine::Attempt, query: String, due: f64, tx: &mut Tx,
) -> Option<Vec<String>> {
    tx.wake_at(due);
    match search {
        PathSearch::Immediate(items) => Some(items),
        PathSearch::Live { server, directory } => { request_path_search(latest, server, directory, attempt, query); None }
    }
}

/// Resolved destination for a comment field's `@` path search.
pub enum PathSearch {
    Immediate(Vec<String>),
    Live { server: Server, directory: String },
}

/// Prepares a comment field's search for paths to mention (Desktop's `searchPaths`): the
/// fixture's files at once, or the server's search for files and folders.
pub fn prepare_path_search(host: &dyn QuoteHost, query: &str) -> PathSearch {
    match host.live_server() {
        Some(server) => PathSearch::Live { server, directory: host.active_directory() },
        None => PathSearch::Immediate(host.search_local_paths(query, 50)),
    }
}

/// Dispatches an async `/api/fs/find` search into `latest`.
pub fn request_path_search(
    latest: &mut rune::Latest<(rune::machine::Attempt, Option<Vec<String>>)>,
    server: Server, directory: String, attempt: rune::machine::Attempt, query: String,
) {
    latest.request(query, move |query| {
        let path = format!(
            "/api/fs/find?location%5Bdirectory%5D={}&query={}",
            opencode_search::query::percent_encode(&directory),
            opencode_search::query::percent_encode(&query),
        );
        (attempt, server.get(&path).ok().map(|v| found_paths(&v)))
    });
}

fn found_paths(v: &Value) -> Vec<String> {
    v.get("data")
        .unwrap_or(v)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().or(f.as_str()))
        .map(|p| p.strip_prefix("./").or_else(|| p.strip_prefix(".\\")).unwrap_or(p).to_owned())
        .collect()
}
