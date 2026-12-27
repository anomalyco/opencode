//! Whether the video and audio files a reply names in inline code are there (`opencode#68464`).
//! Official reads each file and shows the ones it could read, so a path that names nothing
//! changes nothing (`packages/session-ui/src/components/markdown-image.ts`
//! `createMarkdownImages`). Here a clip's bytes stay unread until its Play is clicked, so its
//! tile waits on a check that moves no content instead: the folder's listing through the server,
//! or for a local file the walk a reply's links are checked with, which follows no symlink and
//! refuses a network path before touching it (the click's own check follows local symlinks, so a
//! clip behind one gets no tile). An agent that only announces where a file will go gets no tile.

use opencode_kit::client::Server;

use super::ReplyMatch;
use super::replies::Resolver;
use super::resolve::{MissingParents, ResolveOutcome, check_code_file_status};
use crate::FilesHost;
use crate::data::FsFetch;
use crate::links::link_directory;

/// How one candidate path is checked: as its load would read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaProbe {
    /// A remote session's workspace file or a machine's file, listed through the server in
    /// `directory`.
    Listed { directory: String, path: String },
    /// A local workspace file: `path` inside `root`, the session's folder as its Play control
    /// has it: the pinned physical root, or the folder as written while nothing has pinned it.
    Within { root: String, path: String },
    /// A local file outside the workspace, on a local fixed drive or mount
    /// (`browser_policy::verify_local_path`).
    Outside { path: String },
}

impl MediaProbe {
    pub(super) async fn resolve(
        &self,
        server: Option<&Server>,
        session_dir: &str,
        missing: &mut MissingParents,
    ) -> ResolveOutcome {
        let found = || ResolveOutcome::Found(ReplyMatch::Exact { outside: false });
        match self {
            Self::Listed { directory, path } => match server {
                Some(srv) => {
                    let same_loc = !session_dir.is_empty()
                        && opencode_kit::path::contains(session_dir, directory)
                        && opencode_kit::path::contains(directory, session_dir);
                    let res = if same_loc {
                        check_code_file_status(srv, directory, path, missing).await
                    } else {
                        check_code_file_status(srv, directory, path, &mut MissingParents::default()).await
                    };
                    match res {
                        FsFetch::Ok(true) => found(),
                        FsFetch::Ok(false) | FsFetch::MissingPath => ResolveOutcome::Missing,
                        FsFetch::MissingLocation if same_loc => ResolveOutcome::MissingLocation,
                        FsFetch::MissingLocation => ResolveOutcome::Missing,
                        FsFetch::Failed => ResolveOutcome::Failed,
                    }
                }
                None => ResolveOutcome::Missing,
            },
            Self::Within { root, path } => {
                let within = |root: &str| {
                    browser_policy::verify_within_root(&opencode_kit::path::absolute(root, path), root, true).is_some()
                };
                // A root nothing has pinned yet may be an alias (a workspace under macOS's `/tmp`):
                // the file is then looked for in the folder the alias names.
                let ok = within(root) || browser_policy::resolve_local_root(root).is_ok_and(|phys| phys.path != *root && within(&phys.path));
                if ok { found() } else { ResolveOutcome::Missing }
            }
            Self::Outside { path } => {
                if browser_policy::verify_local_path(&unaliased(path)).is_ok_and(|v| v.is_file) {
                    found()
                } else {
                    ResolveOutcome::Missing
                }
            }
        }
    }
}

/// `path` with macOS's `/tmp`, `/var` and `/etc` named as the `/private` folders they link to
/// (as `reply::target` does for a `file:` link), since the check follows no symlink and agents
/// write clips to `/tmp`.
fn unaliased(path: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(target_os = "macos")
        && ["/tmp", "/var", "/etc"].iter().any(|alias| path.strip_prefix(alias).is_some_and(|rest| rest.starts_with('/')))
    {
        return format!("/private{path}").into();
    }
    path.into()
}

/// The candidates of `probes` (each with its path as the key) known to have a file. Asking
/// starts the checks of the others on a worker; `FilesPane::reply_media_version` moves when an
/// answer changes, sharing [`super::replies::Replies`]'s TTLs and negative-cache invalidation.
pub fn reply_media_found(host: &dyn FilesHost, session: &str, probes: Vec<(String, MediaProbe)>) -> Vec<String> {
    let Some(sid) = (!session.is_empty()).then_some(session).or_else(|| host.active_session_id()) else {
        return Vec::new();
    };
    if probes.is_empty() {
        return Vec::new();
    }
    let server = host.live_server();
    let base = server.map_or("", |srv| srv.base.as_str());
    let keys = probes.iter().map(|(key, _)| key.clone()).collect();
    let home = host.home_directory();
    let waker = host.waker();
    let found = host.files_untracked().media.read(sid, keys, base, || link_directory(host, sid), &home, waker.as_ref(), |dir| {
        Resolver::Media { server: server.cloned(), dir: dir.to_owned(), probes }
    });
    found.map_or_else(Vec::new, |hits| hits.into_iter().map(|(key, _)| key).collect())
}
