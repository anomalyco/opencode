//! Where Ctrl+N and New session open a draft (Settings › New sessions start in): the project on
//! screen in its default worktree, a new worktree or wherever its last session started, or the
//! folder the server was started in. A server's folder is its default location
//! (`GET /api/location` with no directory, `packages/server/src/location.ts`), read when its
//! stream opens and again after it comes back.

use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::client::Request;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::settings::{StartIn, Worktree};
use crate::{App, Source};

static NEXT_DEFAULT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
enum NewSessionRetry {
    #[default]
    Idle,
    AwaitingDirectory {
        server: ServerKey,
        seq: u64,
    },
}

enum RetryEvent<'a> {
    Begin { server: ServerKey, seq: u64 },
    Answered { server: &'a ServerKey, seq: u64, dir: &'a str },
    Cancel { server: &'a ServerKey },
    CancelAll,
    Poll { server: &'a ServerKey, still_valid: bool, has_directory: bool },
}

enum RetryEffect {
    None,
    OpenNewSession,
}

fn retry_touches(state: &NewSessionRetry, event: &RetryEvent<'_>) -> bool {
    match (state, event) {
        (_, RetryEvent::Begin { .. }) | (NewSessionRetry::AwaitingDirectory { .. }, RetryEvent::CancelAll) => true,
        (NewSessionRetry::Idle, _) => false,
        (NewSessionRetry::AwaitingDirectory { server, .. }, RetryEvent::Cancel { server: target }) => {
            server == *target
        }
        (
            NewSessionRetry::AwaitingDirectory { server, seq },
            RetryEvent::Answered { server: reply_server, seq: reply_seq, dir },
        ) => server == *reply_server && *seq <= *reply_seq && dir.is_empty(),
        (
            NewSessionRetry::AwaitingDirectory { server, .. },
            RetryEvent::Poll { server: current, still_valid, has_directory },
        ) => !*still_valid || server != *current || *has_directory,
    }
}

fn step(state: &mut NewSessionRetry, event: RetryEvent<'_>) -> RetryEffect {
    match (std::mem::take(state), event) {
        (_, RetryEvent::Begin { server, seq }) => {
            *state = NewSessionRetry::AwaitingDirectory { server, seq };
            RetryEffect::None
        }
        (_, RetryEvent::CancelAll) | (NewSessionRetry::Idle, _) => RetryEffect::None,
        (NewSessionRetry::AwaitingDirectory { server, seq }, RetryEvent::Cancel { server: target }) => {
            if server != *target {
                *state = NewSessionRetry::AwaitingDirectory { server, seq };
            }
            RetryEffect::None
        }
        (
            NewSessionRetry::AwaitingDirectory { server, seq },
            RetryEvent::Answered { server: reply_server, seq: reply_seq, dir },
        ) => {
            // Only a matching or newer empty reply cancels the retry (stale replies are already
            // filtered in `answered`); a non-empty reply keeps it armed for the next poll.
            if server != *reply_server || reply_seq < seq || !dir.is_empty() {
                *state = NewSessionRetry::AwaitingDirectory { server, seq };
            }
            RetryEffect::None
        }
        (
            NewSessionRetry::AwaitingDirectory { server, seq },
            RetryEvent::Poll { server: current, still_valid, has_directory },
        ) => {
            if !still_valid || server != *current {
                RetryEffect::None
            } else if has_directory {
                RetryEffect::OpenNewSession
            } else {
                *state = NewSessionRetry::AwaitingDirectory { server, seq };
                RetryEffect::None
            }
        }
    }
}

fn step_retry(s: &mut App, event: RetryEvent<'_>) -> RetryEffect {
    let Some(d) = s.kernel.slots.try_untracked(&SERVER_DIRECTORIES) else {
        return RetryEffect::None;
    };
    if !retry_touches(&d.new_session_retry, &event) {
        return RetryEffect::None;
    }
    step(&mut s.kernel.slots.get_mut(&SERVER_DIRECTORIES).new_session_retry, event)
}

/// Each server's default directory, once it has said, plus which servers have already triggered
/// the one-shot empty-model catalog refresh on initial `DefaultDirectory`, the latest in-flight
/// `DefaultDirectory` sequence number per server, and any deferred Home/Settings "New session"
/// retry waiting on `DefaultDirectory`. Keyed by the app's own [`ServerKey`]s (trusted internal
/// keys), so all maps use `Fx` hashing.
#[derive(Default)]
pub struct ServerDirectories {
    dirs: FxHashMap<ServerKey, String>,
    refreshed_empty: FxHashSet<ServerKey>,
    latest_seq: FxHashMap<ServerKey, u64>,
    new_session_retry: NewSessionRetry,
}

impl ServerDirectories {
    fn clear_latest_seq(&mut self, server: &ServerKey) {
        self.latest_seq.remove(server);
        if self.latest_seq.is_empty() && self.latest_seq.capacity() > 0 {
            self.latest_seq.shrink_to_fit();
        }
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        let same = crate::servers::runtime::same_peer_key;
        self.dirs.keys().any(|k| same(k, server))
            || self.refreshed_empty.iter().any(|k| same(k, server))
            || self.latest_seq.keys().any(|k| same(k, server))
            || matches!(&self.new_session_retry, NewSessionRetry::AwaitingDirectory { server: pending, .. } if same(pending, server))
    }

    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        let same = crate::servers::runtime::same_peer_key;
        self.dirs.retain(|k, _| !same(k, server));
        self.refreshed_empty.retain(|k| !same(k, server));
        self.latest_seq.retain(|k, _| !same(k, server));
        if matches!(&self.new_session_retry, NewSessionRetry::AwaitingDirectory { server: pending, .. } if same(pending, server)) {
            step(&mut self.new_session_retry, RetryEvent::CancelAll);
        }
        if self.dirs.is_empty() && self.dirs.capacity() > 0 {
            self.dirs.shrink_to_fit();
        }
        if self.refreshed_empty.is_empty() && self.refreshed_empty.capacity() > 0 {
            self.refreshed_empty.shrink_to_fit();
        }
        if self.latest_seq.is_empty() && self.latest_seq.capacity() > 0 {
            self.latest_seq.shrink_to_fit();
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

/// Whether connecting or resyncing a stream should request `GET /api/location` for the server's
/// default directory. Skips while explicitly resting on Home with no open tabs (restored
/// `tabs: []` or closed/deleted to empty, with no explicit launch target or pending deep link)
/// so the managed sidecar's home folder is not resolved and unarchived in the sidebar.
pub(crate) fn should_ask_on_connect(s: &App) -> bool {
    if *s.route != crate::Route::Home
        || s.window.is_settings()
        || s.settings_open()
        || s.opening.is_some()
        || crate::arg("--directory").is_some()
        || crate::arg("--session").is_some()
        || crate::storage::seed_deferred()
        || crate::deep_links::has_pending(s)
        || (crate::launch::onboarding::eligible_for_onboarding(s) && crate::launch::onboarding::is_pending())
        || s.tabs.iter().any(|t| !crate::tabs::strip_motion::closing(s, t))
        || s.kernel.slots.try_untracked(&crate::restore::RESTORE).is_some_and(|r| !r.unread_tabs.is_empty())
    {
        return true;
    }
    !*s.gestures.home_open
}

/// Drops any queued `new_session` retry for the current server, then asks the server the turn
/// works against for its default directory when [`should_ask_on_connect`] holds.
pub(crate) fn ask_on_connect(s: &mut App) {
    cancel_pending_new_session_for_current(s);
    if should_ask_on_connect(s) {
        let _seq = try_ask(s);
    }
}

fn try_ask(s: &mut App) -> Option<u64> {
    let Source::Live { requests: Some(r), .. } = &*s.source else {
        return None;
    };
    let seq = NEXT_DEFAULT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let sent = r.send(Request::DefaultDirectory(seq)).is_ok();
    let server = crate::servers::runtime::current();
    if sent {
        if let Some(d) = s.kernel.slots.try_get_mut(&SERVER_DIRECTORIES) {
            d.latest_seq.insert(server, seq);
        }
        Some(seq)
    } else {
        cancel_for_server(s, &server);
        None
    }
}

/// Drops any queued `new_session` retry for the current server and asks the server the turn
/// works against for its default directory.
pub(crate) fn ask(s: &mut App) {
    cancel_pending_new_session_for_current(s);
    let _seq = try_ask(s);
}

/// Drops any queued Home/Settings "New session" retry waiting on `DefaultDirectory`.
pub(crate) fn cancel_pending_new_session(s: &mut App) {
    step_retry(s, RetryEvent::CancelAll);
}

fn cancel_for_server(s: &mut App, server: &ServerKey) {
    if s.kernel.slots.try_get(&SERVER_DIRECTORIES).is_some_and(|d| d.latest_seq.contains_key(server)) {
        s.kernel.slots.get_mut(&SERVER_DIRECTORIES).clear_latest_seq(server);
    }
    step_retry(s, RetryEvent::Cancel { server });
}

fn take_matching_seq(s: &mut App, server: &ServerKey, seq: u64) -> bool {
    if s.kernel
        .slots
        .try_get(&SERVER_DIRECTORIES)
        .is_none_or(|d| d.latest_seq.get(server) != Some(&seq))
    {
        return false;
    }
    s.kernel.slots.get_mut(&SERVER_DIRECTORIES).clear_latest_seq(server);
    true
}

/// Drops any queued Home/Settings "New session" retry targeting the current server and
/// invalidates any in-flight `DefaultDirectory` request for it.
pub(crate) fn cancel_pending_new_session_for_current(s: &mut App) {
    let server = crate::servers::runtime::current();
    cancel_for_server(s, &server);
}

/// True while a pending new-session request is waiting on a server directory.
#[inline]
pub(crate) fn has_pending_new_session(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SERVER_DIRECTORIES).is_some_and(|d| {
        matches!(d.new_session_retry, NewSessionRetry::AwaitingDirectory { .. })
    })
}

/// Completes a queued `App::new_session` once a `DefaultDirectory` reply arrives, or clears it if
/// the window left Home/Settings, switched servers, or lost its request channel. Runs on the
/// active window checkout from `App::resolve_landing` so parked `.per_server` replies never open a
/// draft.
pub(crate) fn poll_pending_new_session(s: &mut App, tx: &mut rune::Tx) -> bool {
    let Some(d) = s.kernel.slots.try_untracked(&SERVER_DIRECTORIES) else {
        return false;
    };
    let NewSessionRetry::AwaitingDirectory { server, .. } = &d.new_session_retry else {
        return false;
    };
    let has_directory = d.dirs.get(server).is_some_and(|dir| !dir.is_empty());
    let current = crate::servers::runtime::current();
    let still_valid = !s.window.is_settings()
        && (s.settings_open() || (*s.route == crate::Route::Home && crate::projects::home::server(s) == current))
        && *s.checkout.active_untracked() == current
        && s.opening.is_none()
        && !crate::projects::home::is_verifying(s)
        && matches!(&*s.source, Source::Live { requests: Some(_), .. });
    let RetryEffect::OpenNewSession = step_retry(
        s,
        RetryEvent::Poll { server: &current, still_valid, has_directory },
    ) else {
        return false;
    };
    s.new_session(tx);
    if *s.route != crate::Route::Home && *s.gestures.home_open {
        *s.gestures.home_open = false;
    }
    true
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn seed_for_story(s: &mut App, directory: String) {
    let server = crate::servers::runtime::current();
    let seq = NEXT_DEFAULT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    s.kernel.slots.get_mut(&SERVER_DIRECTORIES).latest_seq.insert(server, seq);
    answered(s, seq, directory);
}

pub(crate) fn answered(s: &mut App, seq: u64, directory: String) {
    let server = crate::servers::runtime::current();
    if !take_matching_seq(s, &server, seq) {
        return;
    }
    if directory.is_empty() {
        let has_directory = s
            .kernel
            .slots
            .untracked(&SERVER_DIRECTORIES)
            .dirs
            .get(&server)
            .is_some_and(|dir| !dir.is_empty());
        if !has_directory {
            step_retry(s, RetryEvent::Answered { server: &server, seq, dir: "" });
        }
        return;
    }
    let unchanged = s.kernel.slots.untracked(&SERVER_DIRECTORIES).dirs.get(&server) == Some(&directory);
    let is_first = !unchanged
        && s.kernel.slots.get_mut(&SERVER_DIRECTORIES).dirs.insert(server.clone(), directory.clone()).is_none();
    step_retry(s, RetryEvent::Answered { server: &server, seq, dir: directory.as_str() });
    crate::connect::picker_reads::set_server_directory(s, &directory);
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
    // with zero configured models does not fire four catalog GETs on every reconnect, while
    // skipping when `Models` is already in flight (such as deferred Tier-1 boot reads).
    if s.composer_ext.pickers.catalog.models.is_empty()
        && !s.kernel.slots.untracked(&SERVER_DIRECTORIES).refreshed_empty.contains(&server)
    {
        s.kernel.slots.get_mut(&SERVER_DIRECTORIES).refreshed_empty.insert(server);
        crate::connect::picker_reads::refresh_if_models_idle(s);
    }
}

fn is_home_dir(home: &str, dir: &str) -> bool {
    !home.is_empty() && !dir.is_empty() && opencode_kit::path::same_directory(home, dir)
}

/// Resolves the initial draft directory for `App::resolve_landing` when `default_dir` is empty
/// or still the implicit home fallback (with no `--directory`), delegating to [`resolve`] so
/// `StartIn` and `Worktree` match `App::new_session`.
pub(crate) fn resolve_landing(s: &mut App) -> Option<String> {
    if crate::arg("--directory").is_some() || !s.live() {
        return None;
    }
    if !s.default_dir.is_empty() && !is_home_dir(&s.home, &s.default_dir) {
        return None;
    }
    let here = crate::projects::home::selected_directory(s)
        .filter(|d| !d.is_empty())
        .map(Here::Selected)
        .or_else(|| {
            s.home_selected()
                .or_else(|| s.last_used_project())
                .map(|p| p.directory.as_str())
                .filter(|d| !d.is_empty())
                .map(|d| Here::Page(d.to_owned()))
        });
    resolve(s, here).filter(|d| !d.is_empty())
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
pub(crate) fn resolve(s: &mut App, here: Option<Here>) -> Option<String> {
    resolve_inner(s, here).0
}

/// Like [`resolve`], also recording a single pending `App::new_session` retry when a live
/// Home/Settings request (`defer_on_wait`) had to ask the server for `DefaultDirectory`.
pub(crate) fn resolve_for_new_session(s: &mut App, here: Option<Here>, defer_on_wait: bool) -> Option<String> {
    let (dir, asked_seq) = resolve_inner(s, here);
    let Some(seq) = asked_seq.filter(|_| dir.is_none() && defer_on_wait && !s.window.is_settings()) else {
        cancel_pending_new_session(s);
        return dir;
    };
    step_retry(s, RetryEvent::Begin { server: crate::servers::runtime::current(), seq });
    None
}

fn resolve_inner(s: &mut App, here: Option<Here>) -> (Option<String>, Option<u64>) {
    match s.settings.start_in {
        StartIn::Directory => match server_directory(s).map(str::to_owned) {
            Some(dir) => (Some(dir), None),
            None => {
                let seq = try_ask(s);
                (here.map(Here::into_string), seq)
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
            match picked {
                Some(dir) => (Some(dir), None),
                None => match server_directory(s).map(str::to_owned) {
                    Some(dir) => (Some(dir), None),
                    None => (None, try_ask(s)),
                },
            }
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
        cancel_pending_new_session(self);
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
