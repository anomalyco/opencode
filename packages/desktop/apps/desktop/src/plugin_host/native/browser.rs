//! `Browser`, `Composer` and `ui.browserSurface`: the window's pages as the app's embedded
//! browser engine (`crate::browser`, `browser_pane`) runs them, which starts and downloads the
//! engine, composites each page's frames, forwards input and carries DevTools calls. The browser
//! plugin keeps the tabs, their titles, the address bar, history, the element picker's notes,
//! the commands and the MCP tools.

#[cfg(not(target_arch = "wasm32"))]
use std::hash::{Hash, Hasher};
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use browser_pane::EngineStatus;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::bindings::{Encoded, services::browser as binding};
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_decode, arg_opt_str, arg_str,
    arg_str_vec, arg_val, data_to_val, json_to_data, map, method,
};
#[cfg(not(target_arch = "wasm32"))]
use rune::{El, Ime, Tx, col};
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::NodeArgs;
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
mod session_links;
#[cfg(not(target_arch = "wasm32"))]
mod tab;
#[cfg(not(target_arch = "wasm32"))]
mod viewport;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::{build, engine_state_hash, has_pages, ime, pages, version, view};

#[cfg(not(target_arch = "wasm32"))]
use super::super::cx::{self, Dep};
#[cfg(not(target_arch = "wasm32"))]
use super::super::services::{lazy_signals, spec_half, with_app};
#[cfg(not(target_arch = "wasm32"))]
use super::super::vm::Vmx;
#[cfg(not(target_arch = "wasm32"))]
use super::{handle_field, p};
#[cfg(not(target_arch = "wasm32"))]
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use tab::{later, read_tab, tab};

/// How long a DevTools call may take before it fails.
#[cfg(not(target_arch = "wasm32"))]
const DEVTOOLS_TIMEOUT: Duration = Duration::from_secs(10);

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
struct BrowserServiceHost;

#[cfg(not(target_arch = "wasm32"))]
impl binding::Service for BrowserServiceHost {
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
                    .map_err(JsError::runtime)?
            } else {
                app.normalize_browser_url_for_session(target.as_deref(), &url, true)
                    .map_err(JsError::runtime)?
            };
            Ok(Encoded::Value(normalized))
        })
    }
    fn prepare(&self, _ctx: &mut HostCtx<'_>, seconds: Option<f64>) -> JsResult<()> {
        let hold = seconds
            .filter(|s| s.is_finite())
            .and_then(|s| Duration::try_from_secs_f64(s.clamp(1.0, PREPARE_HOLD_MAX_S)).ok())
            .unwrap_or(PREPARE_HOLD_DEFAULT);
        with_app("Browser.Prepare", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                if !s.use_mock_browser() && !s.browser_unsupported() {
                    s.workspace_panes.browser.host.prepare(hold);
                }
            }));
            Ok(())
        })
    }
}

/// The `Browser` service.
#[cfg(not(target_arch = "wasm32"))]
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "Tabs", |ctx, args| {
        let sid = arg_opt_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let ids: Vec<u64> = with_app("Browser.Tabs", |app| {
            let scoped = if scope.tool_sid.is_some() || !scope.is_builtin_browser {
                let Some(target) = scope.target_session(app, sid.as_deref()) else {
                    return Ok(Vec::new());
                };
                Some(target)
            } else {
                sid
            };
            Ok(match scoped {
                Some(sid) => app
                    .workspace_panes
                    .browser
                    .session_tabs
                    .get(&sid)
                    .map(|ids| {
                        ids.iter()
                            .copied()
                            .filter(|&id| app.workspace_panes.browser.host.tab(id).is_some())
                            .collect()
                    })
                    .unwrap_or_default(),
                None => app
                    .workspace_panes
                    .browser
                    .host
                    .tabs()
                    .iter()
                    .filter(|t| !super::embeds::is_embed_tab(app, t.id))
                    .map(|t| t.id)
                    .collect(),
            })
        })?;
        let mut tabs = Vec::with_capacity(ids.len());
        for id in ids {
            tabs.push(tab(ctx, id)?);
        }
        Ok(ctx.new_array_from(&tabs))
    });
    method(ctx, obj, "Get", |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let found = with_app("Browser.Get", |app| {
            Ok(id.parse::<u64>().ok().filter(|&id| {
                !super::embeds::is_embed_tab(app, id)
                    && app.workspace_panes.browser.host.tab(id).is_some()
                    && scope.check_tab(app, id, false).is_ok()
            }))
        })?;
        match found {
            Some(id) => tab(ctx, id),
            None => Ok(Val::NULL),
        }
    });
    method(ctx, obj, "List", |ctx, args| {
        let _sid = arg_str(ctx, args, 0)?;
        let open = if arg_val(args, 1).is_nullish() {
            Vec::new()
        } else {
            arg_str_vec(ctx, args, 1)?
        };
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let rows = with_app("Browser.List", |app| {
            Ok(open
                .iter()
                .map(|raw| {
                    let page = raw
                        .parse::<u64>()
                        .ok()
                        .filter(|&id| scope.check_tab(app, id, false).is_ok())
                        .and_then(|id| app.workspace_panes.browser.host.tab(id));
                    map([
                        ("id", Data::String(raw.clone())),
                        (
                            "url",
                            Data::String(
                                page.map(|t| t.url.clone())
                                    .filter(|u| u != "about:blank")
                                    .unwrap_or_default(),
                            ),
                        ),
                        ("title", Data::String(page.map(|t| t.title.clone()).unwrap_or_default())),
                        ("open", Data::Bool(page.is_some())),
                    ])
                })
                .collect())
        })?;
        Ok(data_to_val(ctx, &Data::List(rows)))
    });
    method(ctx, obj, "Active", |ctx, args| {
        let sid = arg_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let found = with_app("Browser.Active", |app| {
            let Some(sid) = scope.target_session(app, Some(&sid)) else {
                return Ok(None);
            };
            Ok(app.default_browser_tab_for_session(&sid).filter(|&id| {
                app.workspace_panes.browser.host.tab(id).is_some()
                    && scope.check_tab(app, id, false).is_ok()
            }))
        })?;
        match found {
            Some(id) => tab(ctx, id),
            None => Ok(Val::NULL),
        }
    });
    method(ctx, obj, "Selected", |ctx, args| {
        let sid = arg_opt_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let found = with_app("Browser.Selected", |app| {
            let Some(sid) = scope.target_session(app, sid.as_deref()) else {
                return Ok(None);
            };
            let open = app
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .get(app.panel_root(&sid))
                .is_some_and(|st| st.visibility.open())
                && !app.narrow();
            // An agent's tool hears of its own session's tab; the pane's chrome of the tab on the page,
            // whichever session of the family owns it (a subagent draws on its root's strip).
            let selected = if scope.tool_sid.is_some() {
                app.active_browser_tab_for_session(&sid)
            } else {
                app.shown_browser_tab_for_session(&sid)
            };
            Ok(selected.filter(|&id| {
                open
                    && app.workspace_panes.browser.host.tab(id).is_some()
                    && scope.check_tab(app, id, false).is_ok()
            }))
        })?;
        match found {
            Some(id) => tab(ctx, id),
            None => Ok(Val::NULL),
        }
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "Focused", move |ctx, _| {
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let found = with_app("Browser.Focused", |app| {
            let field = super::super::editors::plugin_focused(app, &plugin);
            Ok(app
                .focused_browser_pane(field)
                .and(app.active_browser_tab_id())
                .filter(|&id| scope.check_tab(app, id, false).is_ok()))
        })?;
        match found {
            Some(id) => tab(ctx, id),
            None => Ok(Val::NULL),
        }
    });
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(BrowserServiceHost))?;
    method(ctx, obj, binding::KEY_ENGINE.as_str(), |ctx, _| {
        cx::read(Dep::Browser);
        let info = with_app("Browser.Engine", |app| {
            let (state, message) = engine(app);
            Ok(map([
                ("state", Data::String(state.into())),
                ("message", message.map_or(Data::Nil, Data::String)),
                ("downloads", Data::Bool(app.workspace_panes.browser.host.engine_downloads())),
                ("policy", Data::Bool(app.workspace_panes.browser.host.engine_policy())),
                (
                    "preview",
                    Data::Bool(app.workspace_panes.browser.host.engine_preview() || app.use_mock_browser()),
                ),
                ("find", Data::Bool(app.workspace_panes.browser.host.engine_find())),
                ("extensions", Data::Bool(app.workspace_panes.browser.host.engine_extensions())),
                (
                    "permissionSync",
                    Data::Bool(app.workspace_panes.browser.host.engine_permission_sync()),
                ),
                ("cookies", Data::Bool(app.workspace_panes.browser.host.engine_cookies())),
                ("clearCache", Data::Bool(app.workspace_panes.browser.host.engine_policy())),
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
    with_app("Browser.OpenAsync", |app| {
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            if s.browser_unsupported() {
                return done.complete(Data::Nil);
            }
            let sid = scope.target_session(s, spec.session_id.as_deref());
            if sid.is_none() && (scope.tool_sid.is_some() || !scope.is_builtin_browser) {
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
                if !scope.is_builtin_browser
                    && !matches!(
                        s.resolve_preview_target(sid.as_deref(), &candidate, true),
                        crate::browser::preview::PreviewTarget::NotPreview
                    )
                {
                    let refused_id = s.open_refused_browser_tab(sid.as_deref(), "browser.address.web", target_pane, steal_focus);
                    if let Some(driver) = driver {
                        s.workspace_panes.browser.host.set_tab_driver(refused_id, driver);
                    }
                    refused_id
                } else if let Some(driver) = driver {
                    s.open_new_controlled_browser_tab_for_session(sid.as_deref(), url, target_pane, steal_focus, driver)
                } else {
                    s.open_new_browser_tab_for_session(sid.as_deref(), url, target_pane, steal_focus)
                }
            });
            done.complete(Data::String(id.to_string()));
        }));
        Ok(())
    })
}

/// Why the engine can't take a DevTools call now.
#[cfg(not(target_arch = "wasm32"))]
fn not_running(status: &EngineStatus) -> String {
    match status {
        EngineStatus::Unsupported => "The browser isn't available on this platform yet in OpenCode (Rune)".to_owned(),
        EngineStatus::NotInstalled | EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => {
            "Browser engine isn't installed yet in OpenCode (Rune)".to_owned()
        }
        EngineStatus::Failed(err) => format!("Browser engine failed to start: {err}"),
        _ => "Browser engine is still starting; try again in a moment".to_owned(),
    }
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

/// The contract's `BrowserEngine` for the engine's status.
#[cfg(not(target_arch = "wasm32"))]
fn engine_state(app: &App) -> &'static str {
    let status = app.workspace_panes.browser.host.status();
    engine_state_of(app.use_mock_browser(), &status)
}

#[cfg(not(target_arch = "wasm32"))]
fn engine(app: &App) -> (&'static str, Option<String>) {
    let mock = app.use_mock_browser();
    let status = app.workspace_panes.browser.host.status();
    let state = engine_state_of(mock, &status);
    let detail = if mock {
        None
    } else if let EngineStatus::Failed(f) = &status {
        Some(crate::browser::view::fault_text(&f.fault))
    } else {
        None
    };
    (state, detail)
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

/// What `Dep::Browser` reads now, as a number that changes with it.
#[cfg(not(target_arch = "wasm32"))]
pub fn version(app: &App) -> u64 {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let gh_gen = github_pr::generation();
    let editor_focused = super::super::editors::plugin_focused(app, "browser");
    let can_cache = matches!(browser.overlay.state, crate::surfaces::browser::comment::Overlay::Idle)
        && browser.active_app_reviews.borrow().is_empty();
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
    hash_engine_status(&browser.host.status(), &mut h);
    browser.host.engine_downloads().hash(&mut h);
    browser.host.engine_policy().hash(&mut h);
    browser.host.engine_permission_sync().hash(&mut h);
    browser.host.engine_caps_known().hash(&mut h);
    browser.host.engine_cookies().hash(&mut h);
    browser.host.share_sign_ins().hash(&mut h);
    browser.host.engine_preview().hash(&mut h);
    browser.app_icons.finished().hash(&mut h);
    browser.app_icons.sources.generation().hash(&mut h);
    browser.cookies.counted().hash(&mut h);
    gh_gen.hash(&mut h);
    for t in browser
        .host
        .tabs()
        .iter()
        .filter(|t| !super::embeds::is_embed_tab(app, t.id))
    {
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
        (browser.openers.is_unnamed(t.id), t.cursor as u8, browser.host.surface_ime_stamp("browser-surface", t.id)).hash(&mut h);
        t.preview.map(|p| p as u8).hash(&mut h);
        t.prompts.hash_state(&mut h);
        t.find.hash_state(&mut h);
        // A download's step or end: `BrowserTab.Files` reads them.
        t.files
            .iter()
            .for_each(|f| (&f.id, f.bytes, f.state as u8, &f.error).hash(&mut h));
    }
    browser
        .host
        .focused_tab_id()
        .filter(|&id| !super::embeds::is_embed_tab(app, id))
        .hash(&mut h);
    browser.host.popup_ime_stamp().hash(&mut h);
    browser.overlay.hash_state(&mut h);
    {
        let reviews = browser.active_app_reviews.borrow();
        let mut acc = super::UnorderedHash::default();
        for (&id, r) in reviews.iter() {
            acc.insert((id, r.token.as_str(), r.target_fits, r.action as u8));
        }
        acc.finish_into(&mut h);
    }
    let mut unseen = super::UnorderedHash::default();
    for &id in &browser.unseen_tabs {
        unseen.insert_hash(id);
    }
    unseen.finish_into(&mut h);
    let mut sessions = super::UnorderedHash::default();
    for (sid, ids) in &browser.session_tabs {
        let mut sh = std::hash::DefaultHasher::new();
        sid.hash(&mut sh);
        ids.len().hash(&mut sh);
        for &id in ids {
            (id, browser.openers.is_unnamed(id)).hash(&mut sh);
        }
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
    )
        .hash(&mut h);
    app.panel_session_id()
        .and_then(|sid| side.sessions.get(sid))
        .map(|st| st.visibility.open())
        .hash(&mut h);
    let out = h.finish();
    browser.visibility.cache.dep_version.set(cache_key.map(|k| (k, out)));
    out
}

/// Whether any non-embed page is visible to `Browser.Changed` (excluding the built-in plugin's
/// synthetic `""` engine-state entry).
#[cfg(not(target_arch = "wasm32"))]
pub fn has_pages(app: &App, include_find: bool) -> bool {
    app.workspace_panes.browser.host.tabs().iter().any(|t| {
        !super::embeds::is_embed_tab(app, t.id)
            && (include_find || scope::tab_visible_to_third_party(app, t.id))
    })
}

/// Hash of `Browser.Engine().state` for the built-in plugin's synthetic `""` `Browser.Changed`
/// entry without allocating a `fault_text` string or `pages()` vector.
#[cfg(not(target_arch = "wasm32"))]
pub fn engine_state_hash(app: &App) -> Option<u64> {
    let mut h = std::hash::DefaultHasher::new();
    engine_state(app).hash(&mut h);
    Some(h.finish())
}

/// Each open page's id and a number that moves with its address, title, loading and refusal, for
/// `Browser.Changed`. `include_find` is `true` only for the bundled built-in `browser` plugin so
/// third-party plugins never observe user Find-bar state ticks (`review-rd274.md` #311 §5).
#[cfg(not(target_arch = "wasm32"))]
pub fn pages(app: &App, include_find: bool) -> Vec<(String, u64)> {
    app.workspace_panes
        .browser
        .host
        .tabs()
        .iter()
        .filter(|t| {
            !super::embeds::is_embed_tab(app, t.id)
                && (include_find || scope::tab_visible_to_third_party(app, t.id))
        })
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
        let pal = p(a);
        let surface = crate::browser::view::surface(app, &pal, id, app.plugins.panel_scale.get())
            .unwrap_or_else(|| col().key("browser-no-page").grow(1.0).w_full());
        let surface = viewport::frame(a, app, id, surface);
        // The node's key lands on this frame, so the page and the engine's states keep their own.
        Ok(col().grow(1.0).min_h(0.0).w_full().child(surface))
    })
    .ok_or_else(|| "ui.browserSurface draws only in a render".to_owned())?
}

/// The engine's messages, DevTools answers and picks.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let (mut changed, connected, ready) = app.poll_browser_at(now);
    if !rune::Tracked::untracked(&app.workspace_panes.browser).devtools.is_empty() {
        let requests: Vec<u64> = app.workspace_panes.browser.devtools.keys().copied().collect();
        for request in requests {
            let answer = match app.workspace_panes.browser.host.take_cdp_response(request) {
                Some(Ok(v)) => map([("result", json_to_data(&v))]),
                Some(Err(e)) => map([("error", Data::String(e["message"].as_str().map(str::to_owned).unwrap_or_else(|| e.to_string())))]),
                None if !connected => map([("error", Data::String(not_running(&app.workspace_panes.browser.host.status())))]),
                None if app.workspace_panes.browser.devtools.get(&request).is_some_and(|p| p.deadline <= now) => {
                    map([("error", Data::String("Browser command timed out".into()))])
                }
                None => continue,
            };
            if let Some(pending) = app.workspace_panes.browser.devtools.remove(&request) {
                pending.done.complete(answer);
                changed = true;
            }
        }
    }
    let (prompts_changed, prompts_wake) = crate::surfaces::browser::prompts::poll(app, tx, now, ready);
    changed |= prompts_changed
        | crate::surfaces::browser::context_menu::poll(app, tx)
        | crate::surfaces::browser::comment::poll(app, tx)
        | crate::surfaces::browser::extensions::poll_popup_focus(app, tx);
    let earliest = [
        prompts_wake,
        rune::Tracked::untracked(&app.workspace_panes.browser).devtools.values().map(|p| p.deadline).min(),
        app.cookie_jobs_deadline(),
        app.browser_visibility_wake_at(now, connected),
    ]
    .into_iter()
    .flatten()
    .min();
    let wake_cell = &rune::Tracked::untracked(&app.workspace_panes.browser).visibility.poll_wake;
    let mut wake = wake_cell.get();
    if let Some(delay) = wake.step(now, earliest) {
        tx.wake_after(delay);
    }
    wake_cell.set(wake);
    let picks: Vec<_> = if app.workspace_panes.browser.host.has_picked() {
        app.workspace_panes.browser.host.drain_picked_elements().collect()
    } else {
        Vec::new()
    };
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
