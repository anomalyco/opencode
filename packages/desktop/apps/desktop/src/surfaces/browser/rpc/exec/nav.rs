//! Navigation, tab-lifecycle, and workspace preview executors for `experimental.browser` v4
//! (`tabs.list`, `tabs.open`, `tabs.focus`, `tabs.close`, `navigate`, `back`, `forward`,
//! `reload`, `stop`, `preview`, `navigate.path`).

use std::path::Path;
use std::time::Duration;

use browser_pane::PreviewSpec;
use browser_pane::policy::local_file_path;
use browser_pane::policy::preview::relative_to_root;
use opencode_kit::browser_rpc::{Command, Outcome, Tab, failure_code};
use rune::Tx;
use rune::time::Instant;
use serde_json::Value;

use super::super::session::SessionAttachment;
use super::same_doc::SameDocProbe;
use super::settle;
use super::target_url::parse_agent_url;
use super::{
    ExecPhase, StepOutcome, check_page_guards, cmd_tab_id, engine_failure_outcome, op_fail,
    require_str_arg, resolve_guarded_tab, resolve_tab_and_guard, resolve_tab_id,
};
use crate::App;

const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
const LOAD_SETTLE_GRACE: Duration = Duration::from_millis(1_200);
/// Hard wall-clock cap for extending load/command waits while a cold browser engine downloads
/// and verifies on first use.
const ENGINE_DOWNLOAD_CAP: Duration = Duration::from_secs(300);
/// Deadline extension granted when a cold engine download advances or enters verification
/// (exceeds `net_trust::sidecar::STALL_TIMEOUT` = 25 s so slow chunks do not time out early).
const ENGINE_PROGRESS_EXTENSION: Duration = Duration::from_secs(30);

/// Explicit progress state while waiting on a cold browser-engine download or verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum EngineWaitProgress {
    /// Normal wait (not currently extending for an engine download/verify).
    #[default]
    Idle,
    /// Engine is downloading; records the highest byte count seen so only forward progress extends
    /// the deadline (capped at `origin + ENGINE_DOWNLOAD_CAP`).
    Downloading { downloaded_bytes: u64 },
    /// Engine archive finished downloading and is verifying signatures/unpacking; grants one verify
    /// extension (capped at `origin + ENGINE_DOWNLOAD_CAP`).
    Verifying,
}

impl EngineWaitProgress {
    /// Advances on `status` and extends `*deadline` while a cold download makes forward progress
    /// or enters verification, capped at `origin + ENGINE_DOWNLOAD_CAP`. Leaving
    /// `Downloading | Verifying` grants a fresh `base_timeout` window (still capped) so cold
    /// startup/navigation does not expire right after a download finishes.
    pub(super) fn extend(
        &mut self,
        status: &browser_pane::EngineStatus,
        now: Instant,
        origin: Instant,
        base_timeout: Duration,
        deadline: &mut Instant,
    ) {
        let cap = origin + ENGINE_DOWNLOAD_CAP;
        match (*self, status) {
            (Self::Idle | Self::Verifying, browser_pane::EngineStatus::Downloading { downloaded_bytes, .. }) => {
                *self = Self::Downloading { downloaded_bytes: *downloaded_bytes };
                *deadline = (*deadline).max((now + ENGINE_PROGRESS_EXTENSION).min(cap));
            }
            (
                Self::Downloading { downloaded_bytes: prev },
                browser_pane::EngineStatus::Downloading { downloaded_bytes, .. },
            ) => {
                if *downloaded_bytes > prev {
                    *self = Self::Downloading { downloaded_bytes: *downloaded_bytes };
                    *deadline = (*deadline).max((now + ENGINE_PROGRESS_EXTENSION).min(cap));
                }
            }
            (Self::Idle | Self::Downloading { .. }, browser_pane::EngineStatus::Verifying) => {
                *self = Self::Verifying;
                *deadline = (*deadline).max((now + ENGINE_PROGRESS_EXTENSION).min(cap));
            }
            (Self::Verifying, browser_pane::EngineStatus::Verifying) | (Self::Idle, _) => {}
            (Self::Downloading { .. } | Self::Verifying, _) => {
                *self = Self::Idle;
                *deadline = (*deadline).max((now + base_timeout).min(cap));
            }
        }
    }
}

/// Ownership snapshot for a newly opened tab eligible for `close_on_fail` cleanup.
#[derive(Clone, Copy, Debug)]
pub(super) struct CloseOnFailMeta {
    pub opened_takeovers: u64,
    pub opened_in_background: bool,
}

/// State carried while waiting for a tab navigation/load to settle.
pub(super) struct WaitLoadState {
    pub host_id: u64,
    pub wire_tab_id: String,
    pub preview_path: Option<String>,
    pub close_on_fail: Option<CloseOnFailMeta>,
    pub saw_loading: bool,
    pub commit_base: settle::CommitBaseline,
    /// Back/forward: the page they started from, whose commit settles the wait.
    pub history_from: Option<settle::HistoryFrom>,
    /// Back/forward while extensions run: the page's own answer for a same-document entry.
    pub same_doc: Option<SameDocProbe>,
    pub prev_rejected: u64,
    pub created_at: Instant,
    pub started_at: Instant,
    pub deadline: Instant,
    pub engine_wait: EngineWaitProgress,
}

pub(super) fn commit_baseline(att: &SessionAttachment, app: &App, host_id: u64, is_new_tab: bool) -> settle::CommitBaseline {
    let (document, target_blank) = app.workspace_panes.browser.host.tab(host_id)
        .map_or((0, false), |t| (t.prompts.document, t.url.is_empty() || t.url.eq_ignore_ascii_case("about:blank")));
    let (contexts_cleared, frame_navigations) = att
        .frames
        .get(&host_id)
        .map_or((0, 0), |f| (f.main_contexts_cleared, f.main_frame_navigations));
    settle::CommitBaseline { document, contexts_cleared, frame_navigations, is_new_tab, target_blank }
}

pub(super) fn tab_rejected_and_loading(app: &App, host_id: u64) -> (u64, bool) {
    app.workspace_panes.browser.host.tab(host_id).map_or((0, false), |t| (t.rejected, t.loading))
}

impl WaitLoadState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        host_id: u64, wire_tab_id: String, preview_path: Option<String>, close_on_fail: Option<CloseOnFailMeta>,
        saw_loading: bool, commit_base: settle::CommitBaseline, prev_rejected: u64, now: Instant,
    ) -> Self {
        Self {
            host_id,
            wire_tab_id,
            preview_path,
            close_on_fail,
            saw_loading,
            commit_base,
            history_from: None,
            same_doc: None,
            prev_rejected,
            created_at: now,
            started_at: now,
            deadline: now + LOAD_TIMEOUT,
            engine_wait: EngineWaitProgress::Idle,
        }
    }

    pub(super) fn pending_close_tab(&self) -> Option<super::super::agent_tabs::PendingCloseTab> {
        let meta = self.close_on_fail?;
        Some(super::super::agent_tabs::PendingCloseTab {
            host_id: self.host_id,
            opened_takeovers: meta.opened_takeovers,
            opened_in_background: meta.opened_in_background,
            commit_base: self.commit_base.clone(),
        })
    }
}

fn ok_wire_tab(att: &SessionAttachment, app: &App, host_id: u64, missing: &str) -> Result<StepOutcome, Outcome> {
    let tab = att.wire_tab(app, host_id).ok_or_else(|| op_fail(missing))?;
    Ok(StepOutcome::Done(Outcome::ok(serde_json::to_value(tab).unwrap_or(Value::Null), Vec::new())))
}

fn ok_tabs_state(att: &mut SessionAttachment, app: &mut App) -> Result<StepOutcome, Outcome> {
    let (state, _) = att.sync_tabs(app);
    Ok(StepOutcome::Done(Outcome::ok(serde_json::to_value(state).unwrap_or(Value::Null), Vec::new())))
}

fn require_preview_path(cmd: &Command) -> Result<&str, Outcome> {
    cmd.action
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, "Missing path."))
}

pub(super) fn prepare_agent_nav(
    att: &SessionAttachment, app: &mut App, host_id: u64, mark_unseen: bool,
) -> (settle::CommitBaseline, u64) {
    app.workspace_panes.browser.host.set_agent_driven(host_id, true);
    if mark_unseen {
        app.mark_browser_tab_unseen(host_id);
    }
    let commit_base = commit_baseline(att, app, host_id, super::wake::is_fresh_residency(app, host_id));
    let (prev_rejected, _) = tab_rejected_and_loading(app, host_id);
    (commit_base, prev_rejected)
}

fn tab_or_preview_outcome(
    att: &SessionAttachment, app: &App, host_id: u64, wire_tab_id: &str,
    preview_path: Option<&str>, missing_code: &'static str, missing_msg: &str,
) -> Outcome {
    let Some(wire) = att.wire_tab(app, host_id) else {
        return Outcome::fail(missing_code, missing_msg);
    };
    #[derive(serde::Serialize)]
    struct PreviewOutcome<'a> {
        path: &'a str,
        #[serde(rename = "tabID")]
        tab_id: &'a str,
        url: &'a str,
        tab: &'a Tab,
    }
    if let Some(path) = preview_path {
        let payload = PreviewOutcome { path, tab_id: wire_tab_id, url: &wire.url, tab: &wire };
        Outcome::ok(serde_json::to_value(&payload).unwrap_or(Value::Null), Vec::new())
    } else {
        Outcome::ok(serde_json::to_value(wire).unwrap_or(Value::Null), Vec::new())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_mock_or_wait_load(
    att: &mut SessionAttachment, app: &mut App, host_id: u64, wire_tab_id: String,
    preview_path: Option<String>, close_on_fail: Option<CloseOnFailMeta>, commit_base: settle::CommitBaseline,
    prev_rejected: u64, now: Instant, missing_code: &'static str, missing_msg: &str,
) -> StepOutcome {
    if app.use_mock_browser() {
        let _ = att.sync_tabs(app);
        return StepOutcome::Done(tab_or_preview_outcome(
            att, app, host_id, &wire_tab_id, preview_path.as_deref(), missing_code, missing_msg,
        ));
    }
    let saw_loading = matches!(
        app.workspace_panes.browser.host.status(),
        browser_pane::EngineStatus::Ready
    ) && tab_rejected_and_loading(app, host_id).1;
    StepOutcome::Pending(ExecPhase::WaitLoad(WaitLoadState::new(
        host_id, wire_tab_id, preview_path, close_on_fail, saw_loading, commit_base, prev_rejected, now,
    )))
}

/// Dispatches navigation and tab-lifecycle actions. Returns `None` if the action belongs to
/// another family.
pub(super) fn try_start(
    att: &mut SessionAttachment, app: &mut App, cmd: &Command, now: Instant, tx: &mut Tx,
) -> Option<StepOutcome> {
    let res = match cmd.action_type()? {
        "tabs.list" => ok_tabs_state(att, app),
        "tabs.open" => start_tabs_open(att, app, cmd, now),
        "tabs.focus" => exec_tabs_focus(att, app, cmd),
        "tabs.close" => exec_tabs_close(att, app, cmd, tx),
        "navigate" => start_navigate(att, app, cmd, now),
        "back" => start_history(att, app, cmd, now, true),
        "forward" => start_history(att, app, cmd, now, false),
        "reload" => start_reload(att, app, cmd, now),
        "stop" => exec_stop(att, app, cmd),
        "preview" => start_preview(att, app, cmd, now, tx),
        "navigate.path" => start_navigate_path(att, app, cmd, now),
        _ => return None,
    };
    Some(StepOutcome::from_res(res))
}

fn require_remote_proxy_if_remote(att: &SessionAttachment, app: &App) -> Result<(), Outcome> {
    let same_machine = att.server_key.is_sidecar() && att.server.is_local();
    if same_machine || app.workspace_panes.browser.host.remote_proxy(att.server_key.as_str()).is_some() {
        return Ok(());
    }
    Err(Outcome::fail(
        failure_code::NAVIGATION_FAILED,
        "Remote-server browser navigation refused (browser.proxy.required): no live tunnel proxy is registered for this server.",
    ))
}

fn normalize_nav_url(att: &SessionAttachment, app: &App, raw_url: &str) -> Result<String, Outcome> {
    let parsed = parse_agent_url(raw_url).map_err(|msg| Outcome::fail(failure_code::NAVIGATION_FAILED, msg))?;
    app.normalize_browser_url_for_session_for(Some(&att.server_key), Some(&att.session_id), Some(att.location.directory.as_str()), &parsed, true)
        .map_err(|err| Outcome::fail(failure_code::NAVIGATION_FAILED, err))
}

fn start_tabs_open(
    att: &mut SessionAttachment,
    app: &mut App,
    cmd: &Command,
    now: Instant,
) -> Result<StepOutcome, Outcome> {
    if let Some(fail) = engine_failure_outcome(app) {
        return Err(fail);
    }
    require_remote_proxy_if_remote(att, app)?;
    let raw_url = cmd.action.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty());
    let focus = cmd.action.get("focus").and_then(Value::as_bool).unwrap_or(true);
    let target_url = match raw_url {
        Some(u) => normalize_nav_url(att, app, u)?,
        None => "about:blank".to_owned(),
    };

    let sid = att.session_id.clone();
    let preview = match app.resolve_preview_target_for(Some(&att.server_key), Some(&sid), Some(att.location.directory.as_str()), &target_url, true) {
        crate::browser::preview::PreviewTarget::Preview { display_url, spec } => Some((display_url, spec)),
        crate::browser::preview::PreviewTarget::Refused(code) => {
            return Err(Outcome::fail(failure_code::NAVIGATION_FAILED, preview_refusal_message(code)));
        }
        crate::browser::preview::PreviewTarget::NotPreview => None,
    };
    if let Some(step) = super::reuse::try_reuse_open_tab(att, app, &sid, &target_url, preview.as_ref(), focus, now)? {
        return Ok(step);
    }
    let opened_in_background = !focus || !shows_on_request(app, &att.server_key, &sid);
    let open = |app: &mut App| match preview {
        Some((display_url, spec)) => {
            Some(app.open_resolved_preview_tab_for(Some(&att.server_key), Some(&sid), &display_url, spec, None, focus, Some(browser_pane::TabDriver::Agent)))
        }
        None => Some(app.open_new_agent_browser_tab_for_owner(&att.server_key, Some(&sid), &target_url, None, focus)),
    };
    let was = crate::panels::panes_shown(app);
    let opened = if !focus {
        open_in_background(app, &att.server_key, &sid, open)
    } else if shows_on_request(app, &att.server_key, &sid) {
        open(app)
    } else {
        open_in_background(app, &att.server_key, &sid, |app| app.keeping_keyboard(open))
    };
    if crate::panels::panes_shown(app) != was {
        crate::panels::state::flight::note_moved(app);
    }
    let host_id = opened.ok_or_else(|| {
        Outcome::fail(failure_code::NAVIGATION_FAILED, preview_refusal_message("browser.address.workspace"))
    })?;
    super::super::agent_tabs::note_agent_opened_tab(app, host_id);
    let close_meta = CloseOnFailMeta {
        opened_takeovers: super::super::agent_tabs::tab_user_takeovers(app, host_id),
        opened_in_background,
    };
    super::super::hold::acquire_now(att, app, host_id);
    att.ensure_tab_cdp(app, host_id);
    let _ = att.sync_tabs(app);
    let wire_tab_id = att
        .host_to_wire
        .get(&host_id)
        .cloned()
        .ok_or_else(|| op_fail("Opened browser tab was not registered in this session."))?;
    if focus {
        att.agent_tab_id = Some(wire_tab_id.clone());
    }
    if target_url == "about:blank" {
        return ok_wire_tab(att, app, host_id, "Tab disappeared.");
    }
    let (prev_rejected, _) = tab_rejected_and_loading(app, host_id);
    let commit_base = commit_baseline(att, app, host_id, true);
    Ok(finish_mock_or_wait_load(
        att, app, host_id, wire_tab_id, None, Some(close_meta), commit_base, prev_rejected, now,
        failure_code::OPERATION_FAILED, "Tab disappeared.",
    ))
}

/// Whether an agent's show request (`tabs.open` with `focus`, `tabs.focus`) selects its tab. Not
/// while the strip is on the page for another session of its family (the person reads the parent,
/// or a sibling subagent): Desktop shows for the routed session only (`presentation.onScreen`,
/// `packages/gui-plugins/src/browser/model.ts`), and the strip is the whole family's here.
pub(super) fn shows_on_request(app: &App, server: &opencode_kit::servers::ServerKey, sid: &str) -> bool {
    *server == *crate::servers::runtime::active(app) && (matches!(&*app.route, crate::Route::Session { server: r, id } if r == server && id == sid) || !app.browser_panel_shows(server, sid))
}

/// `tabs.open` with `focus: false` keeps the new tab in the background (`agentTabShow`,
/// `packages/gui-plugins/src/browser/policy.ts:146-150` at `b9a60d9d`): it joins the session's
/// strip (its family's: `App::panel_root`), while the pane's open state, the tab it shows and the
/// focused page stay as they were.
fn open_in_background(app: &mut App, server: &opencode_kit::servers::ServerKey, sid: &str, open: impl FnOnce(&mut App) -> Option<u64>) -> Option<u64> {
    let (focused, on_active) = (app.workspace_panes.browser.host.focused_tab_id(), *server == *crate::servers::runtime::active(app));
    let strip = if on_active { app.panel_root(sid).to_owned() } else { crate::session_state::tab_root_of(app, server, sid).into_owned() };
    let (before, shared_open, pane_focus) = {
        let side = app.kernel.slots.get(&crate::panels::SIDE);
        (side.sessions.get(&strip).cloned(), side.shared_open, side.active_pane_focus)
    };
    let id = open(app)?;
    if on_active && app.active_session_id().is_some_and(|active| app.panel_root(active) == strip) {
        let _ = crate::plugin_host::ensure_plugin_running(app, crate::surfaces::browser::PLUGIN);
    }
    let key = crate::panels::panel_key(crate::surfaces::browser::PLUGIN, &id.to_string());
    let side = app.kernel.slots.get_mut(&crate::panels::SIDE);
    side.shared_open = shared_open;
    side.active_pane_focus = pane_focus;
    let mut kept = before.unwrap_or_default();
    if !kept.tab_state.tabs.all.contains(&key) {
        kept.tab_state.tabs.all.push(key);
    }
    side.sessions.insert(strip, kept);
    if let Some(prev) = focused.filter(|prev| *prev != id) {
        app.workspace_panes.browser.host.focus_tab(prev);
    }
    app.mark_browser_tab_unseen(id);
    Some(id)
}

fn exec_tabs_focus(att: &mut SessionAttachment, app: &mut App, cmd: &Command) -> Result<StepOutcome, Outcome> {
    let (wire_id, host_id) = resolve_tab_id(att, app, cmd)?;
    app.workspace_panes.browser.host.set_agent_driven(host_id, true);
    if att.server_key == *crate::servers::runtime::active(app) { app.workspace_panes.browser.host.focus_tab(host_id); }
    let key = crate::panels::panel_key(crate::surfaces::browser::PLUGIN, &host_id.to_string());
    let sid = att.session_id.clone();
    if shows_on_request(app, &att.server_key, &sid) {
        app.open_side_tab_for_owner_keeping_keyboard(&att.server_key, &sid, &key);
    }
    att.agent_tab_id = Some(wire_id.to_owned());
    let _ = att.sync_tabs(app);
    ok_wire_tab(att, app, host_id, "Tab unavailable.")
}

fn exec_tabs_close(att: &mut SessionAttachment, app: &mut App, cmd: &Command, tx: &mut Tx) -> Result<StepOutcome, Outcome> {
    let (_, host_id) = resolve_tab_id(att, app, cmd)?;
    let sid = att.session_id.clone();
    app.close_browser_tab_for_session_on(&att.server_key, &sid, host_id, tx);
    ok_tabs_state(att, app)
}

fn start_navigate(att: &mut SessionAttachment, app: &mut App, cmd: &Command, now: Instant) -> Result<StepOutcome, Outcome> {
    require_remote_proxy_if_remote(att, app)?;
    let wire_id = cmd_tab_id(cmd)?;
    let raw_url = require_str_arg(cmd, "url", "Missing url.")?;
    let host_id = resolve_tab_and_guard(att, app, wire_id, "navigate")?;
    let candidate = normalize_nav_url(att, app, raw_url)?;
    let (mut commit_base, prev_rejected) = prepare_agent_nav(att, app, host_id, true);
    commit_base.target_blank = candidate.eq_ignore_ascii_case("about:blank");
    match app.resolve_preview_target_for(Some(&att.server_key), Some(&att.session_id), Some(att.location.directory.as_str()), &candidate, true) {
        crate::browser::preview::PreviewTarget::Preview { display_url, spec } => {
            app.reopen_resolved_preview_tab_for(host_id, Some(&att.server_key), Some(&att.session_id), &display_url, spec);
        }
        crate::browser::preview::PreviewTarget::Refused(code) => {
            return Err(Outcome::fail(failure_code::NAVIGATION_FAILED, preview_refusal_message(code)));
        }
        crate::browser::preview::PreviewTarget::NotPreview => {
            app.navigate_browser_tab(host_id, &candidate);
        }
    }
    Ok(finish_mock_or_wait_load(
        att, app, host_id, wire_id.to_owned(), None, None, commit_base, prev_rejected, now,
        failure_code::OPERATION_FAILED, "Tab unavailable.",
    ))
}

fn start_history(
    att: &mut SessionAttachment,
    app: &mut App,
    cmd: &Command,
    now: Instant,
    is_back: bool,
) -> Result<StepOutcome, Outcome> {
    let (wire_id, host_id) = resolve_guarded_tab(att, app, cmd, if is_back { "back" } else { "forward" })?;
    if app.workspace_panes.browser.host.tab(host_id).is_some_and(|t| t.residency().is_hibernated()) {
        return Err(Outcome::fail(
            failure_code::NAVIGATION_FAILED,
            "Navigation history is unavailable after tab hibernation.",
        ));
    }
    app.workspace_panes.browser.host.set_agent_driven(host_id, true);
    app.mark_browser_tab_unseen(host_id);
    let commit_base = commit_baseline(att, app, host_id, false);
    // The tab's history ends are not consulted: the engine refreshes them only when loading
    // changes, so a click-made same-document entry could look absent (READER-12b, #696 F1). With
    // no entry the back does nothing and the wait ends at the grace, as before.
    let (prev_rejected, url) = app
        .workspace_panes
        .browser
        .host
        .tab(host_id)
        .map(|t| (t.rejected, t.url.clone()))
        .ok_or_else(|| op_fail("Tab unavailable."))?;
    // Always a history wait, so a back/forward never ends at a load it happened to see (#706). With no
    // frame tracker for the tab yet its counts start at zero: only events the tracker then counts, or
    // the grace, end the wait.
    let (contexts_cleared, frame_navigations, same_document) = att.frames.get(&host_id).map_or((0, 0, 0), |f| {
        (f.main_contexts_cleared, f.main_frame_navigations, f.main_same_document_navigations)
    });
    let history_from = Some(settle::HistoryFrom { url, contexts_cleared, frame_navigations, same_document });
    let main_context = att.frames.get(&host_id).and_then(|f| {
        let (cid, sid) = f.main_contexts.get(f.main_frame_id.as_ref()?)?;
        sid.is_none().then_some(*cid)
    });
    let same_doc = SameDocProbe::start(main_context, app.workspace_panes.browser.host.extensions_active());
    let before_takeovers = super::super::agent_tabs::tab_user_takeovers(app, host_id);
    if is_back {
        app.workspace_panes.browser.host.back(host_id);
    } else {
        app.workspace_panes.browser.host.forward(host_id);
    }
    super::super::agent_tabs::note_agent_nav(app, host_id, before_takeovers);
    if app.use_mock_browser() {
        let _ = att.sync_tabs(app);
        return ok_wire_tab(att, app, host_id, "Tab unavailable.");
    }
    let mut state = WaitLoadState::new(host_id, wire_id.to_owned(), None, None, false, commit_base, prev_rejected, now);
    state.history_from = history_from;
    state.same_doc = same_doc;
    Ok(StepOutcome::Pending(ExecPhase::WaitLoad(state)))
}

fn start_reload(att: &mut SessionAttachment, app: &mut App, cmd: &Command, now: Instant) -> Result<StepOutcome, Outcome> {
    let (wire_id, host_id) = resolve_guarded_tab(att, app, cmd, "reload")?;
    let ignore_cache = cmd.action.get("ignoreCache").and_then(Value::as_bool).unwrap_or(false);
    let (commit_base, prev_rejected) = prepare_agent_nav(att, app, host_id, true);
    super::wake::reload_or_wake(app, host_id, ignore_cache)?;
    Ok(finish_mock_or_wait_load(
        att, app, host_id, wire_id.to_owned(), None, None, commit_base, prev_rejected, now,
        failure_code::OPERATION_FAILED, "Tab unavailable.",
    ))
}

fn exec_stop(att: &mut SessionAttachment, app: &mut App, cmd: &Command) -> Result<StepOutcome, Outcome> {
    let (_, host_id) = resolve_tab_id(att, app, cmd)?;
    app.workspace_panes.browser.host.set_agent_driven(host_id, true);
    app.workspace_panes.browser.host.stop(host_id);
    let _ = att.sync_tabs(app);
    ok_wire_tab(att, app, host_id, "Tab unavailable.")
}

fn start_preview(att: &mut SessionAttachment, app: &mut App, cmd: &Command, now: Instant, tx: &mut Tx) -> Result<StepOutcome, Outcome> {
    let path = require_preview_path(cmd)?;
    if !super::super::pending_previews::is_html_preview_request(att, app, path) {
        return Ok(StepOutcome::Done(super::super::pending_previews::request(att, app, path, tx)));
    }
    let preview = resolve_workspace_preview(att, app, path)
        .map_err(|msg| Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, msg))?;
    let existing = super::super::agent_tabs::find_reusable_agent_tab_for_rpc(
        app, att, &preview.0, Some(&preview),
    )
    .and_then(|hid| att.host_to_wire.get(&hid).cloned().map(|wid| (hid, wid)));
    let (display_url, spec) = preview;
    let (host_id, wire_tab_id, close_on_fail, prev_rejected) = if let Some((hid, wid)) = existing {
        check_page_guards(app, hid, "navigate")?;
        super::super::hold::acquire_now(att, app, hid);
        att.ensure_tab_cdp(app, hid);
        app.workspace_panes.browser.host.set_agent_driven(hid, true);
        let (prev_rejected, _) = tab_rejected_and_loading(app, hid);
        app.reopen_resolved_preview_tab_for(hid, Some(&att.server_key), Some(&att.session_id), &display_url, spec);
        (hid, wid, None, prev_rejected)
    } else {
        let sid = att.session_id.clone();
        let opened_in_background = !shows_on_request(app, &att.server_key, &sid);
        let open = |app: &mut App| {
            Some(app.open_resolved_preview_tab_for(
                Some(&att.server_key), Some(&sid),
                &display_url,
                spec,
                None,
                false,
                Some(browser_pane::TabDriver::Agent),
            ))
        };
        let hid = (if !opened_in_background { open(app) } else { open_in_background(app, &att.server_key, &sid, open) })
            .ok_or_else(|| Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, "Preview tab could not be opened."))?;
        super::super::agent_tabs::note_agent_opened_tab(app, hid);
        let close_meta = CloseOnFailMeta {
            opened_takeovers: super::super::agent_tabs::tab_user_takeovers(app, hid),
            opened_in_background,
        };
        super::super::hold::acquire_now(att, app, hid);
        att.ensure_tab_cdp(app, hid);
        let _ = att.sync_tabs(app);
        let wid = att
            .host_to_wire
            .get(&hid)
            .cloned()
            .ok_or_else(|| Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, "Preview tab could not be opened."))?;
        let (prev_rejected, _) = tab_rejected_and_loading(app, hid);
        (hid, wid, Some(close_meta), prev_rejected)
    };
    app.workspace_panes.browser.host.set_agent_driven(host_id, true);
    att.agent_tab_id = Some(wire_tab_id.clone());
    let commit_base = commit_baseline(att, app, host_id, true);
    Ok(finish_mock_or_wait_load(
        att, app, host_id, wire_tab_id, Some(path.to_owned()), close_on_fail, commit_base,
        prev_rejected, now, failure_code::PREVIEW_UNAVAILABLE, "Preview tab unavailable.",
    ))
}

fn start_navigate_path(att: &mut SessionAttachment, app: &mut App, cmd: &Command, now: Instant) -> Result<StepOutcome, Outcome> {
    let wire_id = cmd_tab_id(cmd)?;
    let path = require_preview_path(cmd)?;
    let host_id = resolve_tab_and_guard(att, app, wire_id, "navigate")?;
    let (display_url, spec) = resolve_workspace_preview(att, app, path)
        .map_err(|msg| Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, msg))?;
    let (commit_base, prev_rejected) = prepare_agent_nav(att, app, host_id, false);
    app.reopen_resolved_preview_tab_for(host_id, Some(&att.server_key), Some(&att.session_id), &display_url, spec);
    att.agent_tab_id = Some(wire_id.to_owned());
    Ok(finish_mock_or_wait_load(
        att, app, host_id, wire_id.to_owned(), Some(path.to_owned()), None, commit_base,
        prev_rejected, now, failure_code::PREVIEW_UNAVAILABLE, "Tab unavailable.",
    ))
}

fn maybe_close_failed_open(
    att: &SessionAttachment,
    app: &mut App,
    st: &WaitLoadState,
    reason: Option<&str>,
    tx: &mut Tx,
) -> bool {
    let Some(item) = st.pending_close_tab() else {
        return false;
    };
    super::super::agent_tabs::close_failed_open_if_eligible(
        app,
        &att.server_key, &att.session_id,
        att.frames.get(&st.host_id),
        &item,
        reason,
        Some(tx),
    )
}

pub(super) fn step_wait_load(
    att: &mut SessionAttachment,
    app: &mut App,
    st: &mut WaitLoadState,
    now: Instant,
    tx: &mut Tx,
) -> Option<Outcome> {
    if let Some(fail) = engine_failure_outcome(app) {
        maybe_close_failed_open(att, app, st, Some("engine_failed"), tx);
        return Some(fail);
    }
    let status = app.workspace_panes.browser.host.status();
    if !matches!(status, browser_pane::EngineStatus::Ready) {
        st.saw_loading = false;
        st.engine_wait.extend(&status, now, st.created_at, LOAD_TIMEOUT, &mut st.deadline);
        if now >= st.deadline {
            maybe_close_failed_open(att, app, st, Some("engine_timeout"), tx);
            return Some(Outcome::fail(
                failure_code::NAVIGATION_FAILED,
                "Timed out waiting for the browser engine to become ready.",
            ));
        }
        // Don't consume LOAD_SETTLE_GRACE while the CEF engine is still cold-starting.
        st.started_at = now;
        return None;
    }
    st.engine_wait.extend(&status, now, st.created_at, LOAD_TIMEOUT, &mut st.deadline);
    if let Some(site) = app.workspace_panes.browser.host.take_agent_passkey_refused(st.host_id) {
        return Some(Outcome::fail(
            failure_code::SIGN_IN_REQUIRED,
            browser_pane::prompts::agent_passkey_refusal_message((!site.is_empty()).then_some(site.as_str())),
        ));
    }
    if let (Some(probe), Some(from)) = (st.same_doc.as_mut(), st.history_from.as_ref()) {
        let url = app.workspace_panes.browser.host.tab(st.host_id).map(|t| t.url.clone()).unwrap_or_default();
        probe.step(app, st.host_id, &url, &from.url);
    }
    if app.workspace_panes.browser.host.tab(st.host_id).is_some_and(browser_pane::BrowserTab::engine_confirmed) {
        att.ensure_tab_cdp(app, st.host_id);
    }
    let (tab_url, tab_loading, tab_doc, tab_load_error) = {
        let Some(tab) = app.workspace_panes.browser.host.tab(st.host_id) else {
            return Some(Outcome::fail(failure_code::NAVIGATION_FAILED, "Browser tab closed while loading."));
        };
        if let Some(origin) = &tab.prompts.agent_auth_required {
            return Some(Outcome::fail(
                failure_code::SIGN_IN_REQUIRED,
                format!("The site {origin} asked for HTTP authentication. Only the user can sign in from the browser pane."),
            ));
        }
        if tab.prompts.dialog.open().is_some() {
            return Some(op_fail(
                "[browser.dialog_interrupted] A JavaScript dialog opened while the page was loading. Answer or dismiss it with browser.dialog before continuing.",
            ));
        }
        if tab.rejected > st.prev_rejected {
            let reason = tab.refusal.clone().unwrap_or_else(|| "blocked".into());
            maybe_close_failed_open(att, app, st, Some(&reason), tx);
            return Some(Outcome::fail(failure_code::NAVIGATION_FAILED, format!("Navigation was refused by browser URL policy ({reason}).")));
        }
        (tab.url.clone(), tab.loading, tab.prompts.document, tab.load_error.clone())
    };
    if tab_loading { st.saw_loading = true; }
    let frames = att.frames.get(&st.host_id).map(|f| settle::FramesNow {
        contexts_cleared: f.main_contexts_cleared,
        frame_navigations: f.main_frame_navigations,
        same_document: f.main_same_document_navigations + u64::from(st.same_doc.as_ref().is_some_and(|p| p.confirmed)),
        main_context: f.main_frame_id.as_ref().is_some_and(|id| f.main_contexts.contains_key(id)),
    });
    let tab_now = settle::TabNow { url: &tab_url, loading: tab_loading, document: tab_doc };
    let is_blank_url = tab_url.is_empty() || tab_url.eq_ignore_ascii_case("about:blank");
    if now >= st.deadline && tab_loading && tab_load_error.is_none() {
        // `navigationProgressDeadline` (`opencode#66217`): return a committed document immediately;
        // close uncommitted abandoned `about:blank` opens; keep slow real-URL opens (`UP-147`).
        if settle::deadline_outcome(&st.commit_base, tab_now, frames) == settle::DeadlineOutcome::TimedOut {
            let closed_blank = is_blank_url && maybe_close_failed_open(att, app, st, Some("nav_timeout"), tx);
            let _ = att.sync_tabs(app);
            return Some(nav_timeout_outcome(closed_blank, st.close_on_fail.is_some(), &st.wire_tab_id));
        }
    } else {
        let waiting = settle::Waiting {
            history: st.history_from.as_ref(),
            saw_loading: st.saw_loading,
            has_load_error: tab_load_error.is_some(),
            elapsed: now.duration_since(st.started_at),
            deadline: st.deadline.duration_since(st.started_at),
        };
        let extensions_active = app.workspace_panes.browser.host.extensions_active();
        match settle::settle(&waiting, &st.commit_base, Some(tab_now), frames, extensions_active, LOAD_SETTLE_GRACE) {
            settle::Settle::Wait => return None,
            settle::Settle::Closed => return Some(Outcome::fail(failure_code::NAVIGATION_FAILED, "Browser tab closed while loading.")),
            settle::Settle::Done => {}
        }
        if now >= st.deadline && tab_load_error.is_none() && is_blank_url && !settle::is_committed(&st.commit_base, tab_now, frames)
            && maybe_close_failed_open(att, app, st, Some("nav_timeout"), tx)
        {
            let _ = att.sync_tabs(app);
            return Some(nav_timeout_outcome(true, true, &st.wire_tab_id));
        }
    }
    if let Some(err) = tab_load_error {
        let msg = match settle::classify_load_error(&err, &st.commit_base, tab_now, frames) {
            settle::LoadErrorDisposition::WaitReplacement if now < st.deadline => return None,
            settle::LoadErrorDisposition::CommittedOk => None,
            settle::LoadErrorDisposition::AbortedNoCommit | settle::LoadErrorDisposition::WaitReplacement => Some(
                "No page committed. The navigation was cancelled, failed, or became a download. Check the tab and its downloads before navigating again.".to_owned(),
            ),
            settle::LoadErrorDisposition::Failed => Some(format!("Page failed to load ({err}).")),
        };
        if let Some(msg) = msg {
            maybe_close_failed_open(att, app, st, None, tx);
            return Some(Outcome::fail(failure_code::NAVIGATION_FAILED, msg));
        }
    }
    let _ = att.sync_tabs(app);
    Some(tab_or_preview_outcome(
        att,
        app,
        st.host_id,
        &st.wire_tab_id,
        st.preview_path.as_deref(),
        failure_code::NAVIGATION_FAILED,
        "Tab unavailable after load.",
    ))
}

fn nav_timeout_outcome(closed_blank: bool, keeps_open: bool, wire_tab_id: &str) -> Outcome {
    let secs = LOAD_TIMEOUT.as_secs();
    let msg = if closed_blank {
        format!("Navigation timed out after {secs}s before a page committed; the blank tab was closed.")
    } else if keeps_open {
        format!("Navigation timed out after {secs}s. The tab stays open as {wire_tab_id}: use that tabID with browser.wait, browser.reload or browser.tabs.close, and do not open the address again.")
    } else {
        format!("Navigation timed out after {secs}s. The page may still be loading.")
    };
    Outcome::fail(failure_code::NAVIGATION_FAILED, msg)
}

fn preview_refusal_message(code: &str) -> String {
    match code {
        "browser.address.home" => browser_pane::policy::Refusal::HomeWorkspace.agent_message(false).to_owned(),
        "browser.address.broad_workspace" => browser_pane::policy::Refusal::BroadWorkspace.agent_message(false).to_owned(),
        "browser.address.credentials" => browser_pane::policy::Refusal::Credentials.agent_message(false).to_owned(),
        _ => "The workspace file is outside this session's workspace or cannot be read.".to_owned(),
    }
}

fn resolve_workspace_preview(
    att: &SessionAttachment,
    app: &App,
    raw_path: &str,
) -> Result<(String, PreviewSpec), String> {
    if !app.browser_preview_supported() {
        return Err("Previews require an updated browser engine.".into());
    }
    let (owner, sid, dir) = (Some(&att.server_key), att.session_id.as_str(), Some(att.location.directory.as_str()));
    let rel_in_roots = |p: &str| {
        let roots = app.browser_file_roots_for(owner, Some(sid), dir);
        roots.iter().find_map(|r| relative_to_root(p, r)).ok_or_else(|| {
            app.broad_workspace_refusal_for_path(owner, Some(sid), dir, p)
                .map_or_else(|| preview_refusal_message("browser.address.workspace"), |r| r.agent_message(false).to_owned())
        })
    };
    let trimmed = raw_path.trim();
    let suffix = trimmed.find(['?', '#']).map(|i| &trimmed[i..]).unwrap_or("");
    let rel = if trimmed.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        let local = local_file_path(trimmed).ok_or_else(|| "Invalid workspace file URL.".to_owned())?;
        rel_in_roots(&local)?
    } else {
        let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
        if opencode_kit::path::is_absolute(clean) {
            rel_in_roots(&clean.replace('\\', "/"))?
        } else {
            clean.to_owned()
        }
    };
    // Agent previews strictly refuse hidden/dotfile and secret entry documents (`agent = true`).
    match app.resolve_workspace_file_target_with_suffix(owner, sid, dir, &rel, suffix, true) {
        crate::browser::preview::PreviewTarget::Preview { display_url, spec } => {
            if let PreviewSpec::Local { ref root, ref document } = spec
                && !Path::new(root).join(document).is_file()
            {
                return Err("The workspace file no longer exists or cannot be read by this session.".into());
            }
            Ok((display_url, spec))
        }
        crate::browser::preview::PreviewTarget::Refused(code) => Err(preview_refusal_message(code)),
        crate::browser::preview::PreviewTarget::NotPreview => Err(preview_refusal_message("browser.address.workspace")),
    }
}
