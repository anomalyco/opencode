//! `Browser`, `Composer` and `ui.browserSurface`: the window's pages as the app's embedded
//! browser engine (`crate::browser`, `browser_pane`) runs them, which starts and downloads the
//! engine, composites each page's frames, forwards input and carries DevTools calls. The browser
//! plugin keeps the tabs, their titles, the address bar, history, the element picker's notes,
//! the commands and the MCP tools.

#[cfg(not(target_arch = "wasm32"))]
use {
    super::super::cx::{self, Dep},
    super::super::services::{lazy_signals, spec_half, with_app},
    super::super::vm::Vmx,
    super::{handle_field, p},
    crate::App,
    browser_pane::EngineStatus,
    devtools::{app_later, builtin_method, is_builtin_chrome, is_builtin_user, require_builtin_browser},
    opencode_plugin_runtime::bindings::{Encoded, HostHandle, services::browser as binding},
    opencode_plugin_runtime::js::{
        Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_decode, data_to_val, map,
        method,
    },
    opencode_plugin_spec as spec,
    rune::time::Instant,
    rune::{El, Ime, Tx, WakeKey, col},
    rune_psychoscript::NodeArgs,
    std::hash::{Hash, Hasher},
    std::rc::Rc,
    std::time::Duration,
    tab::{later, read_tab, tab},
};

#[cfg(not(target_arch = "wasm32"))]
mod chrome;
mod composer;
pub use composer::composer;
#[cfg(not(target_arch = "wasm32"))]
mod cookies;
#[cfg(not(target_arch = "wasm32"))]
mod devtools;
#[cfg(not(target_arch = "wasm32"))]
mod extensions;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod github_pr;
#[cfg(not(target_arch = "wasm32"))]
mod history;
#[cfg(not(target_arch = "wasm32"))]
mod scope;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod session_links;
#[cfg(not(target_arch = "wasm32"))]
mod tab;
#[cfg(not(target_arch = "wasm32"))]
mod viewport;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::version;

/// `Browser.Prepare`: how long the engine it starts waits for a page by default, and at most.
#[cfg(not(target_arch = "wasm32"))]
const PREPARE_HOLD_DEFAULT: Duration = Duration::from_secs(5);
#[cfg(not(target_arch = "wasm32"))]
const PREPARE_HOLD_MAX_S: f64 = 60.0;

#[cfg(not(target_arch = "wasm32"))]
const OPEN_ASYNC_WRAPPER: &str = r#"
return (function(raw, svc) {
  return function(spec) {
    return raw(spec).then(function(id) {
      return id != null ? svc.Get(id) : null;
    });
  };
});
"#;

#[cfg(not(target_arch = "wasm32"))]
fn resolve_tab_handle(
    ctx: &mut HostCtx<'_>,
    what: &str,
    find: impl FnOnce(&App, &scope::TabScope) -> Option<u64>,
) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
    cx::read(Dep::Browser);
    let scope = scope::TabScope::capture(ctx);
    let found = with_app(what, |app| {
        Ok(find(app, &scope).filter(|&id| scope.check_tab(app, id, false).is_ok()))
    })?;
    found.map(|id| tab(ctx, id).map(HostHandle::new)).transpose()
}

#[cfg(not(target_arch = "wasm32"))]
fn has_tab(app: &App, id: u64) -> bool {
    app.workspace_panes.browser.host.tab(id).is_some()
}

#[cfg(not(target_arch = "wasm32"))]
fn visible_tabs(app: &App, include_find: bool) -> impl Iterator<Item = &browser_pane::BrowserTab> {
    app.workspace_panes.browser.host.tabs().iter().filter(move |t| {
        !super::embeds::is_embed_tab(app, t.id)
            && (include_find || scope::tab_visible_to_third_party(app, t.id))
    })
}

#[cfg(not(target_arch = "wasm32"))]
struct BrowserServiceHost {
    plugin: Rc<str>,
}

#[cfg(not(target_arch = "wasm32"))]
impl binding::Service for BrowserServiceHost {
    fn tabs(
        &self,
        ctx: &mut HostCtx<'_>,
        sid: Option<String>,
    ) -> JsResult<Encoded<Vec<HostHandle<spec::BrowserTab>>>> {
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let ids: Vec<u64> = with_app("Browser.Tabs", |app| {
            let scoped = if scope.tool_sid.is_some() || !scope.is_builtin_browser {
                let Some(target) = scope.target_session(app, sid.as_deref()) else {
                    return Ok(Vec::new());
                };
                Some(target)
            } else if let Some(req) = sid.as_deref() {
                let Some(target) = scope.resolve_in_flight(req) else {
                    return Ok(Vec::new());
                };
                Some(target.to_owned())
            } else {
                None
            };
            let host = &app.workspace_panes.browser.host;
            Ok(match scoped {
                Some(sid) => app
                    .workspace_panes
                    .browser
                    .tabs_for(crate::servers::runtime::active(app), &sid)
                    .map(|ids| ids.iter().copied().filter(|&id| host.tab(id).is_some()).collect())
                    .unwrap_or_default(),
                None => host
                    .tabs()
                    .iter()
                    .filter(|t| !super::embeds::is_embed_tab(app, t.id))
                    .map(|t| t.id)
                    .collect(),
            })
        })?;
        let tabs: Vec<_> = ids.into_iter().map(|id| tab(ctx, id).map(HostHandle::new)).collect::<JsResult<_>>()?;
        Ok(tabs.into())
    }
    fn get(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        resolve_tab_handle(ctx, "Browser.Get", |app, _| {
            id.parse::<u64>().ok().filter(|&id| !super::embeds::is_embed_tab(app, id) && has_tab(app, id))
        })
    }
    fn list(
        &self,
        ctx: &mut HostCtx<'_>,
        _sid: String,
        open: Option<Vec<String>>,
    ) -> JsResult<Encoded<Vec<spec::BrowserTabInfo>>> {
        let open = open.unwrap_or_default();
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let rows: Vec<spec::BrowserTabInfo> = with_app("Browser.List", |app| {
            let host = &app.workspace_panes.browser.host;
            Ok(open
                .into_iter()
                .map(|raw| {
                    let page = raw
                        .parse::<u64>()
                        .ok()
                        .filter(|&id| scope.check_tab(app, id, false).is_ok())
                        .and_then(|id| host.tab(id));
                    spec::BrowserTabInfo {
                        id: raw,
                        url: page
                            .map(|t| t.url.clone())
                            .filter(|u| u != "about:blank")
                            .unwrap_or_default(),
                        title: page.map(|t| t.title.clone()).unwrap_or_default(),
                        open: page.is_some(),
                    }
                })
                .collect())
        })?;
        Ok(Encoded::Value(rows))
    }
    fn active(&self, ctx: &mut HostCtx<'_>, sid: String) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        resolve_tab_handle(ctx, "Browser.Active", |app, scope| {
            let sid = scope.target_session(app, Some(&sid))?;
            app.default_browser_tab_for_session(&sid).filter(|&id| has_tab(app, id))
        })
    }
    fn selected(&self, ctx: &mut HostCtx<'_>, sid: Option<String>) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        resolve_tab_handle(ctx, "Browser.Selected", |app, scope| {
            let sid = scope.target_session(app, sid.as_deref())?;
            let open = app.kernel.slots.get(&crate::panels::SIDE).sessions.get(app.panel_root(&sid))
                .is_some_and(|st| st.visibility.open())
                && !app.narrow();
            // An agent's tool hears of its own session's tab; the pane's chrome of the tab on the page,
            // whichever session of the family owns it (a subagent draws on its root's strip).
            let selected = if scope.tool_sid.is_some() {
                app.active_browser_tab_for_session(&sid)
            } else {
                app.shown_browser_tab_for_session(&sid)
            };
            selected.filter(|&id| open && has_tab(app, id))
        })
    }
    fn focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        resolve_tab_handle(ctx, "Browser.Focused", |app, _| {
            let field = super::super::editors::plugin_focused(app, &self.plugin);
            app.focused_browser_pane(field).and(app.active_browser_tab_id())
        })
    }
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Browser);
        with_app("Browser.Available", |app| Ok(!app.browser_unsupported()))
    }
    fn normalize_url(&self, ctx: &mut HostCtx<'_>, url: String, sid: Option<String>) -> JsResult<Encoded<String>> {
        let scope = scope::TabScope::capture(ctx);
        with_app("Browser.NormalizeUrl", |app| {
            scope.check_local_mcp_allowed(app).map_err(JsError::runtime)?;
            let target = scope.target_session(app, sid.as_deref());
            let normalized = if !scope.is_builtin_browser {
                browser_pane::normalize_url(&browser_pane::with_scheme(&url), &[])
            } else {
                app.normalize_browser_url_for_session(target.as_deref(), &url, true)
            }
            .map_err(JsError::runtime)?;
            Ok(Encoded::Value(normalized))
        })
    }
    fn prepare(&self, _ctx: &mut HostCtx<'_>, seconds: Option<f64>) -> JsResult<()> {
        let hold = seconds
            .filter(|s| s.is_finite())
            .and_then(|s| Duration::try_from_secs_f64(s.clamp(1.0, PREPARE_HOLD_MAX_S)).ok())
            .unwrap_or(PREPARE_HOLD_DEFAULT);
        app_later("Browser.Prepare", move |s, _| {
            if !s.use_mock_browser() && !s.browser_unsupported() {
                s.workspace_panes.browser.host.prepare(hold);
            }
        })
    }
}

/// The `Browser` service.
#[cfg(not(target_arch = "wasm32"))]
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(BrowserServiceHost { plugin: vmx.half.id.clone() }),
    )?;
    method(ctx, obj, binding::KEY_ENGINE.as_str(), |ctx, _| {
        cx::read(Dep::Browser);
        let info = with_app("Browser.Engine", |app| {
            let (state, message) = engine(app);
            let h = &app.workspace_panes.browser.host;
            Ok(map([
                ("state", Data::String(state.into())),
                ("message", message.map_or(Data::Nil, Data::String)),
                ("downloads", Data::Bool(h.engine_downloads())),
                ("policy", Data::Bool(h.engine_policy())),
                ("preview", Data::Bool(h.engine_preview() || app.use_mock_browser())),
                ("find", Data::Bool(h.engine_find())),
                ("extensions", Data::Bool(h.engine_extensions())),
                ("permissionSync", Data::Bool(h.engine_permission_sync())),
                ("cookies", Data::Bool(h.engine_cookies())),
                ("clearCache", Data::Bool(h.engine_policy())),
                ("hardReload", Data::Bool(true)),
            ]))
        })?;
        Ok(data_to_val(ctx, &info))
    });
    chrome::service_methods(ctx, obj)?;
    history::service_methods(ctx, obj)?;
    session_links::service_methods(ctx, obj)?;
    cookies::service_methods(ctx, obj)?;
    extensions::service_methods(ctx, obj)?;

    let raw_open = opencode_plugin_runtime::js::tracked_async_fn(ctx, "Browser.OpenAsync", open)?;
    let open_wrapped = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Browser.OpenAsync",
        OPEN_ASYNC_WRAPPER,
        &[raw_open, obj],
    )?;
    ctx.obj_set(obj, binding::KEY_OPEN_ASYNC, open_wrapped);
    lazy_signals(
        ctx,
        vmx,
        obj,
        "Browser",
        &["Changed", "Picked", "SiteBack", "AddressSelectionChanged", "ImportSite"],
    )
}

/// Opens the page on the next poll, in a new tab of its session's side region, and answers with
/// its id (null without an engine for this platform).
#[cfg(not(target_arch = "wasm32"))]
fn open(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let spec: opencode_plugin_spec::BrowserOpenSpec = arg_decode(ctx, args, 0, "BrowserOpenSpec")?;
    let scope = scope::TabScope::capture(ctx);
    app_later("Browser.OpenAsync", move |s, tx| {
        if s.browser_unsupported() { return done.complete(Data::Nil); }
        if let Err(err) = scope.check_local_mcp_allowed(s) {
            return if scope.is_builtin_mcp() { done.reject(err) } else { done.complete(Data::Nil) };
        }
        let sid = scope.target_session(s, spec.session_id.as_deref());
        if sid.is_none() && (scope.tool_sid.is_some() || !scope.is_builtin_browser || spec.session_id.is_some()) {
            return done.complete(Data::Nil);
        }
        let url = if spec.url.trim().is_empty() { "about:blank" } else { spec.url.as_str() };
        let candidate = browser_pane::with_scheme(url);
        let driver = scope.driver(s);
        let steal_focus = spec.background != Some(true);
        let target_pane = match spec.pane.as_deref() {
            Some("side") => Some(crate::panels::SessionPane::Side),
            Some("split") => Some(crate::panels::SessionPane::Split),
            Some("bottom") => Some(crate::panels::SessionPane::Bottom),
            _ => None,
        };
        // Opening a page from the browser's own chrome (New tab bar, Recent pages, shortcut)
        // takes the session's browser back from another window (`model.ts:868`, opencode#66818).
        if driver.is_none() && scope.is_builtin_browser && let Some(sid) = &sid {
            crate::surfaces::browser::rpc::person_came(s, sid);
        }
        // Third-party plugins may never mint preview/artifact grants (`notes/review-rd281.md` §9).
        let id = s.show_pane_tab(tx, |s| {
            let sid_ref = sid.as_deref();
            if !scope.is_builtin_browser
                && !matches!(
                    s.resolve_preview_target(sid_ref, &candidate, true),
                    crate::browser::preview::PreviewTarget::NotPreview
                )
            {
                let refused = s.open_refused_browser_tab(sid_ref, "browser.address.web", target_pane, steal_focus);
                if let Some(driver) = driver {
                    s.workspace_panes.browser.host.set_tab_driver(refused, driver);
                }
                refused
            } else if let Some(driver) = driver {
                let is_agent = matches!(driver, browser_pane::TabDriver::Agent);
                let id = s.open_new_controlled_browser_tab_for_session(sid_ref, url, target_pane, steal_focus, driver);
                if is_agent {
                    crate::surfaces::browser::rpc::note_agent_opened_tab(s, id);
                }
                id
            } else {
                s.open_new_browser_tab_for_session(sid_ref, url, target_pane, steal_focus)
            }
        });
        done.complete(Data::String(id.to_string()));
    })
}

/// The contract's `BrowserEngine` state label derived from one `EngineStatus` snapshot.
#[cfg(not(target_arch = "wasm32"))]
fn engine_state_of(mock: bool, status: &EngineStatus) -> &'static str {
    if mock {
        return "ready";
    }
    match status {
        EngineStatus::Unsupported => "unsupported",
        EngineStatus::NotInstalled => "missing",
        EngineStatus::Downloading { .. } => "downloading",
        EngineStatus::Verifying => "verifying",
        EngineStatus::Paused(_) => "paused",
        EngineStatus::Failed(f) if matches!(f.fault, browser_pane::Fault::NotPublished) => "unsupported",
        EngineStatus::Failed(_) => "failed",
        EngineStatus::Unchecked | EngineStatus::Installed | EngineStatus::Connecting => "starting",
        EngineStatus::Ready => "ready",
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn engine(app: &App) -> (&'static str, Option<String>) {
    let mock = app.use_mock_browser();
    let status = app.workspace_panes.browser.host.status();
    let detail = match &status {
        EngineStatus::Failed(f) if !mock => Some(crate::browser::view::fault_text(&f.fault)),
        _ => None,
    };
    (engine_state_of(mock, &status), detail)
}

/// Zero-allocation structural hash of `EngineStatus` (replaces `format!("{:?}", status)`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn hash_engine_status(status: &EngineStatus, h: &mut impl Hasher) {
    use browser_pane::{Distrust, Ended, Fault};
    match status {
        EngineStatus::Unsupported => 0u8.hash(h),
        EngineStatus::Unchecked => 1u8.hash(h),
        EngineStatus::NotInstalled => 2u8.hash(h),
        EngineStatus::Downloading { downloaded_bytes, total_bytes } => (3u8, downloaded_bytes, total_bytes).hash(h),
        EngineStatus::Verifying => 4u8.hash(h),
        EngineStatus::Paused(reason) => (5u8, *reason as u8).hash(h),
        EngineStatus::Installed => 6u8.hash(h),
        EngineStatus::Connecting => 7u8.hash(h),
        EngineStatus::Ready => 8u8.hash(h),
        EngineStatus::Failed(f) => {
            (9u8, f.retry_at).hash(h);
            match &f.fault {
                Fault::NotPublished => 0u8.hash(h),
                Fault::Incompatible { expected, served } => (1u8, expected, served.cef, served.revision).hash(h),
                Fault::Unreachable { host, why } => (2u8, host, *why as u8).hash(h),
                Fault::Blocked { host, status } => (3u8, host, status).hash(h),
                Fault::Server { host, status } => (4u8, host, status).hash(h),
                Fault::Unexpected { host } => (5u8, host).hash(h),
                Fault::Interrupted { have, total } => (6u8, have, total).hash(h),
                Fault::Corrupt => 7u8.hash(h),
                Fault::Untrusted(Distrust::Signer { file, signer }) => (8u8, 0u8, file, signer).hash(h),
                Fault::Untrusted(Distrust::Unsigned { file }) => (8u8, 1u8, file).hash(h),
                Fault::Untrusted(Distrust::Rule) => (8u8, 2u8).hash(h),
                Fault::NoSpace { need, free } => (9u8, need, free).hash(h),
                Fault::DiskFull => 10u8.hash(h),
                Fault::NoMemory => 11u8.hash(h),
                Fault::Write(why) => (12u8, why).hash(h),
                Fault::Dirs(what) => (13u8, what).hash(h),
                Fault::Busy => 14u8.hash(h),
                Fault::Launch(why) => (15u8, why).hash(h),
                Fault::Prevented(why) => (16u8, why).hash(h),
                Fault::Damaged(code) => (17u8, code).hash(h),
                Fault::Exited(code) => (18u8, code).hash(h),
                Fault::Stopped { ended, stderr } => {
                    let ended = ended.map(|e| match e {
                        Ended::Code(c) => (0u8, i64::from(c)),
                        Ended::Signal(s) => (1u8, i64::from(s)),
                    });
                    (19u8, ended, stderr).hash(h);
                }
                Fault::OutOfMemory => 20u8.hash(h),
                Fault::Hung => 21u8.hash(h),
            }
        }
    }
}

/// O(1) untracked guard covering `Dep::Browser` (`version(app)`) when no comment overlay or
/// active app-link review is open; returns `None` when callers must fall back to full stamping.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dep_fast_stamp(
    app: &App,
) -> Option<crate::surfaces::browser::poll_fast::BrowserVersionStamp> {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let can_cache = matches!(browser.overlay.state, crate::surfaces::browser::comment::Overlay::Idle)
        && browser.active_app_reviews.borrow().is_empty();
    if !can_cache {
        return None;
    }
    let gh_gen = github_pr::generation();
    let editor_focused = super::super::editors::plugin_focused(app, "browser");
    Some(crate::surfaces::browser::poll_fast::browser_version_stamp(
        app,
        gh_gen,
        editor_focused,
    ))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn dep_fast_stamp(_: &crate::App) -> Option<()> {
    None
}

/// What `Dep::Browser` reads now, as a number that changes with it.
#[cfg(not(target_arch = "wasm32"))]
pub fn version(app: &App) -> u64 {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let gh_gen = github_pr::generation();
    let editor_focused = super::super::editors::plugin_focused(app, "browser");
    let can_cache = matches!(browser.overlay.state, crate::surfaces::browser::comment::Overlay::Idle)
        && browser.active_app_reviews.borrow().is_empty();
    // Subscribe enclosing `region_with` scopes to `BROWSER_PROMPTS` on both hit and miss paths:
    // `surfaces.rs` renders `ui.browserSurface` inside `memo_with_hash`, which pauses `Tracked` reads.
    let prompts = &crate::surfaces::browser::prompts::BROWSER_PROMPTS;
    let _ = app.kernel.slots.try_get(prompts);
    let cache_key = can_cache.then(|| crate::surfaces::browser::poll_fast::browser_version_stamp(app, gh_gen, editor_focused));
    if let Some(k) = cache_key && let Some((prev, hash)) = browser.visibility.cache.dep_version.get() && prev == k {
        // Mirror miss-path Tracked reads: omit `Tracked<BrowserPane>` (#2554) and avoid
        // subscribing to `app.sessions` on direct root tabs (`panel_session_id` reads it only for subagents).
        let _ = (app.kernel.slots.get(&crate::panels::SIDE), app.panel_session_id());
        if !browser.host.tabs().is_empty() || browser.host.focused_tab_id().is_some() {
            let _ = app.kernel.slots.get(&super::embeds::EMBEDS);
        }
        return hash;
    }
    let mut h = std::hash::DefaultHasher::new();
    let host = &browser.host;
    hash_engine_status(&host.status(), &mut h);
    (
        host.engine_downloads(),
        host.engine_policy(),
        host.engine_permission_sync(),
        host.engine_caps_known(),
        host.engine_cookies(),
        host.share_sign_ins(),
        host.engine_preview(),
        browser.app_icons.finished(),
        browser.app_icons.sources.generation(),
        browser.cookies.counted(),
        gh_gen,
    )
        .hash(&mut h);
    for t in host.tabs().iter().filter(|t| !super::embeds::is_embed_tab(app, t.id)) {
        if let Some(d) = &t.device {
            (&d.preset, d.width, d.height, d.scale.map(f32::to_bits)).hash(&mut h);
        }
        (
            t.id,
            &t.url,
            &t.title,
            t.loading,
            t.can_go_back,
            t.can_go_forward,
            t.zoom.to_bits(),
            t.inspecting,
            &t.load_error,
            &t.favicon,
            &t.refusal,
            t.rejected,
        )
            .hash(&mut h);
        // `t.cursor` is intentionally omitted: `plugins/browser/panel.js` never reads it, and
        // `browser-surface` pushes engine cursor changes straight to Rune via `Tx::set_cursor`.
        (
            browser.openers.is_unnamed(t.id),
            host.surface_ime_stamp("browser-surface", t.id),
            t.preview.map(|p| p as u8),
            t.audio,
        )
            .hash(&mut h);
        t.prompts.hash_state(&mut h);
        t.find.hash_state(&mut h);
        // A download's step or end: `BrowserTab.Files` reads them.
        t.files.iter().for_each(|f| (&f.id, f.bytes, f.state as u8, &f.error).hash(&mut h));
    }
    host.focused_tab_id().filter(|&id| !super::embeds::is_embed_tab(app, id)).hash(&mut h);
    host.popup_ime_stamp().hash(&mut h);
    browser.overlay.hash_state(&mut h);
    app.kernel
        .slots
        .try_tracked(prompts)
        .map_or((0, 0), |t| (rune::Tracked::id(t), rune::Tracked::version(t)))
        .hash(&mut h);
    {
        let mut acc = super::UnorderedHash::default();
        for (&id, r) in browser.active_app_reviews.borrow().iter() {
            acc.insert((id, r.token.as_str(), r.target_fits, r.action as u8));
        }
        acc.finish_into(&mut h);
    }
    let mut unseen = super::UnorderedHash::default();
    browser.unseen_tabs.iter().for_each(|&id| unseen.insert_hash(id));
    unseen.finish_into(&mut h);
    let mut sessions = super::UnorderedHash::default();
    for ((srv, sid), ids) in &browser.session_tabs {
        let mut sh = std::hash::DefaultHasher::new();
        (srv.as_str(), sid, ids.len()).hash(&mut sh);
        ids.iter().for_each(|&id| (id, browser.openers.is_unnamed(id)).hash(&mut sh));
        sessions.insert_hash(sh.finish());
    }
    sessions.finish_into(&mut h);
    // Only the composer's focus: a region reading the composer would build again per keystroke.
    // The side region passes it in (`panels::view::side_region`).
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    (
        rune::Tracked::untracked(&app.composer).focused,
        side.focus.is_focused(),
        side.active_pane_focus,
        app.active_browser_tab_id(),
        editor_focused,
        app.panel_session_id().and_then(|sid| side.sessions.get(sid)).map(|st| st.visibility.open()),
    )
        .hash(&mut h);
    let out = h.finish();
    browser.visibility.cache.dep_version.set(cache_key.map(|k| (k, out)));
    out
}

/// Whether any non-embed page is visible to `Browser.Changed` (excluding the built-in plugin's
/// synthetic `""` engine-state entry).
#[cfg(not(target_arch = "wasm32"))]
pub fn has_pages(app: &App, include_find: bool) -> bool {
    visible_tabs(app, include_find).next().is_some()
}

/// Hash of `Browser.Engine().state` for the built-in plugin's synthetic `""` `Browser.Changed`
/// entry without allocating a `fault_text` string or `pages()` vector.
#[cfg(not(target_arch = "wasm32"))]
pub fn engine_state_hash(app: &App) -> Option<u64> {
    let mut h = std::hash::DefaultHasher::new();
    engine_state_of(app.use_mock_browser(), &app.workspace_panes.browser.host.status()).hash(&mut h);
    Some(h.finish())
}

/// Each open page's id and a number that moves with its address, title, loading and refusal, for
/// `Browser.Changed`. `include_find` is `true` only for the bundled built-in `browser` plugin so
/// third-party plugins never observe user Find-bar state ticks (`review-rd274.md` #311 §5).
#[cfg(not(target_arch = "wasm32"))]
pub fn pages(app: &App, include_find: bool) -> Vec<(String, u64)> {
    visible_tabs(app, include_find)
        .map(|t| {
            let mut h = std::hash::DefaultHasher::new();
            (
                &t.url,
                &t.title,
                t.loading,
                t.preview.map(|p| p as u8),
                &t.refusal,
                t.rejected,
                &t.favicon,
                app.browser_tab_unnamed(t.id),
            )
                .hash(&mut h);
            if include_find {
                t.find.hash_state(&mut h);
                app.workspace_panes
                    .browser
                    .active_app_reviews
                    .borrow()
                    .get(&t.id)
                    .map(|r| r.token.as_str())
                    .hash(&mut h);
            }
            (t.id.to_string(), h.finish())
        })
        // The built-in plugin also hears "" when the engine's state (`Browser.Engine().state`)
        // moves, so its MCP tools follow the start-up index read without polling.
        .chain(include_find.then(|| engine_state_hash(app).map(|h| (String::new(), h))).flatten())
        .collect()
}

/// `ui.browserSurface`: page `tab` filling the rest of the pane, or the engine's state.
#[cfg(not(target_arch = "wasm32"))]
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        cx::read(Dep::Browser);
        let id = handle_field(a, "tab", "Id")
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or("ui.browserSurface needs a page from the Browser service")?;
        if super::embeds::is_embed_tab(app, id) {
            return Err("ui.browserSurface cannot display plugin embed tabs".into());
        }
        let node_key = match a.get("key") {
            Some(rune_psychoscript::Prop::String(s)) => Some(s.clone()),
            Some(rune_psychoscript::Prop::Number(n)) => Some(if *n == 0.0 { "0".to_owned() } else { n.to_string() }),
            _ => None,
        };
        let plugin = cx::rendering();
        let surface_id = crate::browser::view::surface_instance_id(0, plugin.as_deref().unwrap_or(""), "", node_key.as_deref());
        let pal = p(a);
        let surface = crate::browser::view::surface(app, &pal, surface_id, id, rune::Tracked::untracked(&app.plugins).panel_scale.get())
            .unwrap_or_else(|| col().key("browser-no-page").grow(1.0).w_full());
        let surface = viewport::frame(a, app, id, surface);
        // Preserve the node's key on this frame (reading `"key"` above marks it consumed) so the
        // page (`"browser-surface"`) and the engine's states keep their own inner keys.
        let frame = col().grow(1.0).min_h(0.0).w_full().child(surface);
        Ok(match node_key {
            Some(k) => frame.key(k),
            None => frame,
        })
    })
    .ok_or_else(|| "ui.browserSurface draws only in a render".to_owned())?
}

/// Keyed Rune frame wake for browser polling deadlines (prompts, DevTools timeouts, cookie jobs,
/// close-slide grace, and tab residency freeze/hibernate timers).
#[cfg(not(target_arch = "wasm32"))]
const BROWSER_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x6272_7773_706f_6c6c);

#[cfg(not(target_arch = "wasm32"))]
fn browser_cursor_occluded(browser: &crate::surfaces::browser::BrowserPane) -> bool {
    !matches!(browser.overlay.state, crate::surfaces::browser::comment::Overlay::Idle)
        || browser.host.popup_tab_id().is_some()
}

#[cfg(not(target_arch = "wasm32"))]
fn browser_cursor_tab_visible(
    app: &App,
    browser: &crate::surfaces::browser::BrowserPane,
    tid: u64,
) -> bool {
    browser.host.visible_tabs().contains(&tid)
        || (app.kernel.slots.try_untracked(&super::embeds::EMBEDS).is_some_and(|e| e.is_embed_tab(tid))
            && super::embeds::active_mounted_tab_ids(app).contains(&tid))
        || (crate::surfaces::files::pdf::is_pdf_tab(app, tid)
            && crate::surfaces::files::pdf::active_visible_tab_ids(app).contains(&tid))
        || (crate::surfaces::mcp_apps::is_mcp_app_tab(app, tid)
            && crate::surfaces::mcp_apps::active_visible_tab_ids(app).contains(&tid))
}

/// Untracked check for whether the hovered browser, embed, or PDF cursor override must be updated
/// or cleared, matching `sync_browser_hovered_cursor`'s occlusion and visibility rules.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn has_pending_cursor_update(app: &App) -> bool {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    browser.host.has_pending_hovered_cursor_update_with(browser_cursor_occluded(browser), |tid| {
        browser_cursor_tab_visible(app, browser, tid)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_browser_hovered_cursor(app: &App, tx: &mut Tx) {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    if browser.host.tabs().is_empty() && !has_pending_cursor_update(app) {
        return;
    }
    browser.host.sync_hovered_cursor(tx, browser_cursor_occluded(browser), |tid| {
        browser_cursor_tab_visible(app, browser, tid)
    });
}

/// The engine's messages, DevTools answers and picks.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let now_clock = tx.clock();
    if crate::surfaces::browser::poll_fast::is_browser_poll_quiet(app, now, now_clock) {
        sync_browser_hovered_cursor(app, tx);
        return false;
    }
    let (mut changed, connected, ready) = app.poll_browser_at(now);
    changed |= devtools::poll_pending(app, now, connected);
    let (prompts_changed, prompts_wake) = crate::surfaces::browser::prompts::poll(app, tx, now, ready);
    changed |= prompts_changed
        | crate::surfaces::browser::context_menu::poll(app, tx)
        | crate::surfaces::browser::comment::poll(app, tx)
        | crate::surfaces::browser::extensions::poll_popup_focus(app, tx);
    sync_browser_hovered_cursor(app, tx);
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let earliest = [
        prompts_wake,
        browser.host.filter_gate_deadline(),
        browser.devtools.values().map(|p| p.deadline).min(),
        app.cookie_jobs_deadline(),
        app.browser_visibility_wake_at(now, connected),
    ]
    .into_iter()
    .flatten()
    .min();
    let wake_cell = &browser.visibility.poll_wake;
    let mut wake = wake_cell.get();
    match wake.step(now, now_clock, earliest) {
        crate::surfaces::browser::poll::BrowserPollWakeEffect::None => {}
        crate::surfaces::browser::poll::BrowserPollWakeEffect::Arm(due) => {
            tx.wake_at_key(BROWSER_POLL_WAKE_KEY, due);
        }
        crate::surfaces::browser::poll::BrowserPollWakeEffect::Cancel => {
            tx.cancel_wake(BROWSER_POLL_WAKE_KEY);
        }
    }
    wake_cell.set(wake);
    if app.workspace_panes.browser.host.has_picked() {
        let picks: Vec<_> = app.workspace_panes.browser.host.drain_picked_elements().collect();
        for pick in picks {
            app.open_browser_element_comment(pick.clone());
            let third_party_ok = scope::tab_visible_to_third_party(app, pick.tab_id);
            let payload = map([
                ("tabId", Data::String(pick.tab_id.to_string())),
                ("ref", Data::String(pick.eref)),
                ("selector", Data::String(pick.selector)),
            ]);
            for i in 0..app.plugins.list.len() {
                if third_party_ok || app.plugins.list[i].half.is_builtin("browser") {
                    let _ = super::super::fire_named(app, i, "Browser.Picked", payload.clone());
                }
            }
            changed = true;
        }
    }
    changed
}

/// IME for the page that has the keyboard.
#[cfg(not(target_arch = "wasm32"))]
pub fn ime(app: &mut App, ime: &Ime) -> bool {
    let focused_id = app
        .workspace_panes
        .browser
        .host
        .focused_surface_tab_id("browser-surface")
        .filter(|&id| !super::embeds::is_embed_tab(app, id));
    let Some(id) = focused_id.or_else(|| app.active_browser_tab_id()) else { return false };
    let blocked = !(app.side_open() || app.bottom_open())
        || app.composer.focused
        || super::super::field_focused(app)
        || app.browser_overlay_active(id)
        || app
            .workspace_panes
            .browser
            .host
            .tab(id)
            .is_some_and(|t| t.prompts.dialog.open().is_some() || t.prompts.auth.active().is_some());
    !blocked
        && rune::Tracked::untracked(&app.workspace_panes.browser)
            .host
            .send_tab_ime_needs_dispatch(id, ime)
        && app.workspace_panes.browser.host.send_tab_ime(id, ime)
}
