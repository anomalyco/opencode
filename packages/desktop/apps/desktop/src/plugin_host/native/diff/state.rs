//! The session's review as the plugin host reads it: its source, status, files and the saved
//! change mode of the bundled Review.

use opencode_plugin_spec as spec;
use rune_kit::diff::FileStatus;

use crate::App;
use crate::review::{ChangeMode, SessionReview};

fn bundled_review_running(app: &App) -> bool {
    app.plugins
        .running()
        .any(|(_, p)| p.half.is_builtin_or_override("review"))
}

/// Whether the bundled `review` plugin (or its explicit override) is active (running or dormant,
/// not disabled or shadowed by a third-party plugin), so cold sessions read its saved change mode.
fn bundled_review_listed(app: &App) -> bool {
    app.plugins
        .listed()
        .any(|(_, p)| p.half.is_builtin_or_override("review"))
}

pub(super) fn live_review_base_of(source: &crate::Source) -> Option<&str> {
    match source {
        crate::Source::Live { server, .. } => Some(server.base.as_str()),
        crate::Source::Fixture => None,
    }
}

pub(super) struct ServerOrigin {
    key: Option<opencode_kit::servers::ServerKey>,
    base: Option<String>,
    token: std::sync::Weak<()>,
}

impl ServerOrigin {
    pub(super) fn capture(app: &App) -> Self {
        let base = app.live_server_ref().map(|s| s.base.clone());
        let key = base.is_some().then(|| app.checkout.active_untracked().clone());
        Self { key, base, token: app.server_jobs_token() }
    }

    pub(super) fn matches(&self, app: &App) -> bool {
        let cur_base = live_review_base_of(rune::Tracked::untracked(&app.source));
        if cur_base.map(|s| s.trim_end_matches('/')) != self.base.as_deref().map(|s| s.trim_end_matches('/')) {
            return false;
        }
        match &self.key {
            Some(key) => {
                crate::servers::runtime::same_peer_key(key, app.checkout.active_untracked())
                    && !matches!(
                        rune::Tracked::untracked(&app.route),
                        crate::Route::Session { server, .. } if !crate::servers::runtime::same_peer_key(server, key)
                    )
            }
            None => true,
        }
    }

    /// Runs `f` on the originating server (temporarily checking it out if parked) while its
    /// connection generation and base URL still match.
    pub(super) fn run_on_server(self, app: &mut App, tx: &mut rune::Tx, f: impl FnOnce(&mut App, &mut rune::Tx)) {
        if self.token.upgrade().is_none() {
            return;
        }
        let matches_base = |s: &App| {
            live_review_base_of(rune::Tracked::untracked(&s.source)).map(|b| b.trim_end_matches('/'))
                == self.base.as_deref().map(|b| b.trim_end_matches('/'))
        };
        match &self.key {
            Some(key) => {
                let _ = crate::servers::runtime::with_resolved_server_no_snap(app, key, |s| {
                    if std::sync::Weak::ptr_eq(&self.token, &s.server_jobs_token()) && matches_base(s) {
                        f(s, tx);
                    }
                });
            }
            None => {
                if std::sync::Weak::ptr_eq(&self.token, &app.server_jobs_token()) && matches_base(app) {
                    f(app, tx);
                }
            }
        }
    }
}

pub(crate) fn session_review<'a>(app: &'a App, sid: &str) -> Option<&'a SessionReview> {
    app.kernel.slots.get(&crate::review::REVIEW).session_for(sid, live_review_base_of(&app.source))
}

pub(crate) fn with_review_mut(app: &mut App, sid: &str, f: impl FnOnce(&mut SessionReview)) {
    let live_base = live_review_base_of(&app.source);
    if let Some(sr) = app.kernel.slots.get_mut(&crate::review::REVIEW).session_for_mut(sid, live_base) {
        f(sr);
    }
}

pub(super) fn review_totals(sr: Option<&SessionReview>) -> (usize, u32, u32) {
    sr.map_or((0, 0, 0), |r| {
        let (a, d) = r.totals();
        (r.root_count, a, d)
    })
}

fn saved_review_mode(app: &App, sid: &str) -> ChangeMode {
    if let Some(sr) = session_review(app, sid) {
        return sr.mode;
    }
    stored_mode(app, sid).unwrap_or_default()
}

/// The source the bundled Review keeps for session `sid` in its store, when it kept one.
fn stored_mode(app: &App, sid: &str) -> Option<ChangeMode> {
    use std::borrow::Cow;

    use crate::plugin_host::{services::store, stores};

    // Matches `opencode_storage::plugin_namespace("review")` without allocating.
    const REVIEW_NS: &str = "plugin.review";

    // Wrap `Cow<'a, str>` in a newtype so `serde_derive`'s `#[serde(borrow)]` routes through
    // `borrow_cow_str` (it only special-cases direct `Cow` fields, not `Option<Cow<...>>`).
    #[derive(serde::Deserialize)]
    struct BorrowedMode<'a>(#[serde(borrow)] Cow<'a, str>);

    #[derive(serde::Deserialize)]
    struct StoredReviewMode<'a> {
        #[serde(borrow, default)]
        mode: Option<BorrowedMode<'a>>,
    }

    let key = stores::key("session", &store::scope_session(app, sid));
    let text = store::session_text("review", REVIEW_NS, "session", sid, &key)?;
    if !text.trim_ascii_start().starts_with('{') {
        return None;
    }
    let stored: StoredReviewMode<'_> = serde_json::from_str(&text).ok()?;
    let mode = stored.mode?;
    ChangeMode::parse(&mode.0)
}

/// [`stored_mode`] for the review engine (`ReviewHost::saved_mode`): reads the bundled Review's
/// saved change mode even while `review` is dormant (never for disabled or third-party panels).
pub(crate) fn stored_review_mode(app: &App, sid: &str) -> Option<ChangeMode> {
    bundled_review_listed(app).then(|| stored_mode(app, sid)).flatten()
}

/// A routed session with the built-in Review already on screen needs its saved source in
/// the navigation update, before its label asks for the count. Don't start an inactive VM
/// or apply the bundled plugin's store schema to a third-party panel.
pub(crate) fn prepare_route(app: &mut App, sid: &str) {
    if !app.review_shown() { return; }
    crate::files::split::prepare_route(app, sid);
}

pub(crate) fn prepare_route_impl(app: &mut App, sid: &str) {
    if !app.review_shown() { return; }
    if !bundled_review_running(app) {
        if app.side_open() {
            app.kernel.slots.get_mut(&crate::review::REVIEW).refresh.step(crate::review::RefreshEvent::Immediate);
        }
        return;
    }
    let mode = saved_review_mode(app, sid);
    app.set_session_change_mode(sid, mode);
}

pub(crate) fn open_review(app: &mut App, sid: &str) {
    crate::files::split::open_review(app, sid);
}

pub(crate) fn open_review_impl(app: &mut App, sid: &str) {
    if !bundled_review_running(app) {
        app.refresh_review_on_open(sid);
        return;
    }
    let mode = saved_review_mode(app, sid);
    if session_review(app, sid).is_some_and(|sr| sr.mode == mode) {
        app.refresh_review_on_open(sid);
    } else {
        app.set_session_change_mode(sid, mode);
    }
}

/// The sources session `id` offers (`DiffDocument:Sources`). None while the engine waits for the
/// server to list the session: its saved source can't be read yet, and naming the default would
/// name a source it may not be in (Desktop's `canReview`: "the mode picker waits for the stored
/// mode", `packages/gui-plugins/src/review/model.ts`).
pub(super) fn sources(app: &App, id: &str) -> &'static [ChangeMode] {
    const GIT_TURN: &[ChangeMode] = &[ChangeMode::Git, ChangeMode::Turn];
    const GIT_BRANCH_TURN: &[ChangeMode] = &[ChangeMode::Git, ChangeMode::Branch, ChangeMode::Turn];
    let review = app.kernel.slots.get(&crate::review::REVIEW);
    // Not listed yet: also before the engine was first asked about it (the frame the panel opens in).
    if review.waits(id) || (app.live() && app.session_untracked(id).is_none_or(|s| s.directory.is_empty())) {
        return &[];
    }
    let has_branch = review.session_for(id, live_review_base_of(&app.source)).is_some_and(|sr| {
        matches!(
            (&sr.branch_current, &sr.branch_default),
            (Some(cur), Some(def)) if !cur.is_empty() && !def.is_empty() && cur != def
        )
    });
    if has_branch { GIT_BRANCH_TURN } else { GIT_TURN }
}

/// How session `sr`'s read went (`DiffStatus`).
pub fn status(sr: Option<&SessionReview>) -> &'static str {
    match sr {
        Some(sr) if sr.load.no_git() => "no-vcs",
        Some(sr) if sr.load.ready() => "ready",
        Some(sr) if sr.load.offline() => "offline",
        Some(sr) if sr.load.failed().is_some() => "error",
        _ => "loading",
    }
}

/// Its files, as the server listed them (`DiffFile`).
pub(super) fn files(sr: &SessionReview) -> Vec<spec::DiffFile> {
    sr.listed
        .iter()
        .filter_map(|path| sr.tree.get(path)?.data.as_ref())
        .map(|m| {
            let status = match m.status {
                FileStatus::Added => "added",
                FileStatus::Deleted => "deleted",
                FileStatus::Renamed => "renamed",
                _ => "modified",
            };
            spec::DiffFile {
                path: m.path.clone(),
                status: status.to_owned(),
                added: i64::from(m.additions),
                removed: i64::from(m.deletions),
            }
        })
        .collect()
}
