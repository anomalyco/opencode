//! Where Ctrl+N and New session open a draft (Settings › New sessions start in): the project on
//! screen in its default worktree, a new worktree or wherever its last session started, or the
//! folder the server was started in. A server's folder is its default location
//! (`GET /api/location` with no directory, `packages/server/src/location.ts`), read when its
//! stream opens and again after it comes back.

use opencode_kit::client::Request;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::settings::{StartIn, Worktree};
use crate::{App, Route, Source};

/// The sidebar starts in the focused project even when the general New Session
/// command is configured to use the server's default directory.
pub(crate) fn sidebar_session(s: &mut App, tx: &mut rune::Tx) {
    let directory = match &*s.route {
        Route::Session { id, .. } => s.session(id).filter(|info| !info.is_projectless()).map(|info| {
            s.project_for_session(info).map_or(info.directory.as_str(), |p| p.directory.as_str())
        }),
        Route::Draft(_) => {
            let dir = s.draft_dir();
            Some(s.project_at(dir).map_or(dir, |p| p.directory.as_str()))
        }
        Route::Home | Route::Automations => None,
    };
    let target = directory.filter(|dir| !dir.is_empty() && !opencode_kit::path::is_scratch(dir))
        .or_else(|| s.last_used_project().map(|p| p.directory.as_str()));
    match target.map(str::to_owned) {
        Some(dir) => s.new_session_in(&dir, tx),
        None => s.new_session(tx),
    }
}

/// Each server's default directory, once it has said, plus which servers have already triggered
/// the one-shot empty-model catalog refresh on initial `DefaultDirectory`. Keyed by the app's own
/// [`ServerKey`]s (trusted internal keys), so both use `Fx` hashing.
#[derive(Default)]
pub struct ServerDirectories {
    dirs: FxHashMap<ServerKey, String>,
    refreshed_empty: FxHashSet<ServerKey>,
}

impl ServerDirectories {
    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        let same = crate::servers::runtime::same_peer_key;
        self.dirs.keys().any(|k| same(k, server))
            || self.refreshed_empty.iter().any(|k| same(k, server))
    }

    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        let same = crate::servers::runtime::same_peer_key;
        self.dirs.retain(|k, _| !same(k, server));
        self.refreshed_empty.retain(|k| !same(k, server));
        if self.dirs.is_empty() && self.dirs.capacity() > 0 {
            self.dirs.shrink_to_fit();
        }
        if self.refreshed_empty.is_empty() && self.refreshed_empty.capacity() > 0 {
            self.refreshed_empty.shrink_to_fit();
        }
    }
}

pub(crate) static SERVER_DIRECTORIES: opencode_kernel::Slot<ServerDirectories> = opencode_kernel::Slot::new();

/// Drops the cached default directory and one-shot empty-catalog refresh flag for `server`.
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    if app.kernel.slots.try_untracked(&SERVER_DIRECTORIES).is_some_and(|d| d.has_server(server)) {
        app.kernel.slots.get_mut(&SERVER_DIRECTORIES).forget_server(server);
    }
}

/// Asks the server the turn works against for its default directory.
pub(crate) fn ask(s: &App) {
    if let Source::Live { requests: Some(r), .. } = &*s.source {
        r.send(Request::DefaultDirectory).ok();
    }
}

pub(crate) fn answered(s: &mut App, directory: String) {
    if directory.is_empty() {
        return;
    }
    let server = crate::servers::runtime::current();
    let unchanged = s.kernel.slots.untracked(&SERVER_DIRECTORIES).dirs.get(&server) == Some(&directory);
    let is_first = !unchanged
        && s.kernel.slots.get_mut(&SERVER_DIRECTORIES).dirs.insert(server.clone(), directory.clone()).is_none();
    // Web has no local home. Its first draft can open without a directory before the
    // server replies, even when that server already lists projects.
    if is_first && crate::arg("--directory").is_none() {
        let home = (*s.home).clone();
        let fallback = s.projects.is_empty();
        let pending = |dir: &str| dir.is_empty() || (fallback && dir == home);
        if pending(&s.default_dir) && !s.tabs.iter().any(|t| t.server != server) {
            (*s.default_dir).clone_from(&directory);
        }
        let mut updated = false;
        for tab in s.tabs.iter_mut() {
            if tab.server == server && tab.is_draft() && pending(&tab.directory) {
                tab.directory.clone_from(&directory);
                updated = true;
            }
        }
        if updated {
            s.save_tabs();
        }
    }
    // Retry empty model catalogs at most once per server on initial `DefaultDirectory` so a server
    // with zero configured models does not fire four catalog GETs on every reconnect.
    if s.composer_ext.pickers.catalog.models.is_empty()
        && !s.kernel.slots.untracked(&SERVER_DIRECTORIES).refreshed_empty.contains(&server)
    {
        s.kernel.slots.get_mut(&SERVER_DIRECTORIES).refreshed_empty.insert(server);
        crate::connect::picker_reads::refresh(s);
    }
}

/// The default directory of the server the turn works against.
pub(crate) fn server_directory(s: &App) -> Option<&str> {
    s.kernel.slots.get(&SERVER_DIRECTORIES).dirs.get(&crate::servers::runtime::current()).map(String::as_str)
}

/// Input folder for [`resolve`]: an explicit checkout selected on Home stays intact under
/// [`Worktree::Default`], whereas the current session or draft directory collapses to its
/// project's main checkout.
pub(crate) enum Here {
    Page(String),
    Selected(String),
}

impl Here {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Page(dir) | Self::Selected(dir) => dir,
        }
    }

    fn into_string(self) -> String {
        match self {
            Self::Page(dir) | Self::Selected(dir) => dir,
        }
    }
}

/// The folder a new draft opens in, given the one the page is on (`here`): the server's default
/// directory, or the page's project in its main checkout unless the draft goes to a new or last
/// used worktree (`App::apply_default_destination`) or `here` is an explicitly selected checkout.
/// Before the server has said where it started, Default directory falls back to `here` and asks.
pub(crate) fn resolve(s: &App, here: Option<Here>) -> Option<String> {
    match s.settings.start_in {
        StartIn::Directory => match server_directory(s) {
            Some(dir) => Some(dir.to_owned()),
            None => {
                ask(s);
                here.map(Here::into_string)
            }
        },
        StartIn::Project => {
            let picked = match s.settings.worktree {
                Worktree::Default => here.map(|h| match h {
                    Here::Selected(dir) => dir,
                    Here::Page(dir) => s.project_at(&dir).map_or(dir, |p| p.directory.clone()),
                }),
                Worktree::New | Worktree::LastUsed => here.map(Here::into_string),
            };
            picked.or_else(|| match server_directory(s) {
                Some(dir) => Some(dir.to_owned()),
                None => {
                    ask(s);
                    None
                }
            })
        }
    }
}

pub(crate) fn no_project(s: &App) -> bool {
    crate::session::meta::flags::server_flag_state(s, crate::servers::runtime::active(s), "no_project") == Some(true)
}

/// Only substitute scratch for a missing current project. An explicit default directory wins.
pub(crate) fn scratch_default(s: &App) -> bool {
    s.settings.start_in == StartIn::Project && no_project(s)
}

#[derive(Clone, Copy)]
pub(crate) enum Scratch {
    New,
    Pick,
}

impl App {
    /// A remote server owns its folders. Keep the original draft and its contents until
    /// that server replies, ignoring the reply if the user left or dismissed the picker.
    pub(crate) fn start_scratch(&mut self, action: Scratch, tx: &mut rune::Tx) {
        if matches!(action, Scratch::Pick) && opencode_kit::path::is_scratch(self.draft_dir()) {
            self.close_project_switcher(true);
            return;
        }
        let route = rune::Tracked::version(&self.route);
        let server = crate::servers::runtime::active(self).clone();
        let apply = move |s: &mut App, dir: String, tx: &mut rune::Tx| {
            tx.instant();
            match action {
                Scratch::New => s.new_session_in(&dir, tx),
                Scratch::Pick => {
                    s.close_project_switcher(true);
                    s.set_draft_dir(dir);
                }
            }
        };
        if !self.live() {
            if let Some(dir) = self.fixture_run.fixture["scratch"].as_str().map(str::to_owned) {
                apply(self, dir, tx);
            }
            return;
        }
        self.job_async(move |srv| async move {
            let result = srv.scratch().await;
            Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                if route != rune::Tracked::version(&s.route) || crate::servers::runtime::active(s) != &server {
                    return;
                }
                if matches!(action, Scratch::Pick) && !s.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open() {
                    return;
                }
                match result {
                    Ok(dir) => apply(s, dir, tx),
                    Err(error) => crate::status_toast::failed_wire(s, opencode_i18n::t!("common.requestFailed"), &error),
                }
            }) as crate::jobs::Apply
        });
    }
}
