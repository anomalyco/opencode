//! The `@` path search of the comment field: the fixture's files at once, or the server's search.
//! The host-independent helpers live in [`opencode_ui::compact_comment`].

pub use opencode_ui::compact_comment::{
    PathSearch, dispatch_path_search, insert_mention, request_path_search,
};

use super::super::QuoteHost;

/// Prepares a comment field's search for paths to mention (Desktop's `searchPaths`): the
/// fixture's files at once, or the server's search for files and folders.
pub fn prepare_path_search(host: &dyn QuoteHost, query: &str) -> PathSearch {
    match host.live_server() {
        Some(server) => PathSearch::Live {
            server,
            directory: host.active_directory(),
        },
        None => PathSearch::Immediate(host.search_local_paths(query, 50)),
    }
}
