//! Hydration of a changed file's full text through the review path boundary.

use opencode_code_view::data::review::fetch_live_file_text;
use opencode_kit::client::Server;

use crate::{FetchedFileText, ReviewHost};

pub(super) fn spawn_file_text_fetch(
    host: &mut dyn ReviewHost,
    srv: Server,
    sid: String,
    directory: String,
    path: String,
) {
    // Asa 3г: the internal path is `@root/rel` (bare in Turn mode); the server read resolves the
    // real location directory and relative path through the one boundary resolver.
    let target = crate::review_read_target(&host.review().refs, &directory, &path);
    let server_base = srv.base.clone();
    let dir_key = crate::dir_key(&directory);
    let review = host.review_mut();
    review.file_fetch_session = Some(sid.clone());
    review.file_fetch.request(
        (sid, server_base, dir_key, path, target),
        move |(session_id, server_base, dir_key, path, target)| async move {
            let content = match target {
                Some((dir, rel)) => fetch_live_file_text(&srv, &dir, &rel).await,
                None => None,
            };
            FetchedFileText { session_id, server_base, dir_key, path, content }
        },
    );
}
