//! Browser (`wasm32`) host stubs for the `Browser` JS service and `ui.browserSurface`.
//!
//! No CEF sidecar runs in a browser, so `Browser.Available()` is `false`, `Browser.Engine()`
//! reports `"unsupported"`, and no browser tabs exist — matching `browser-pane` without its
//! `engine` feature.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, HostHandle, services::browser as binding};
use opencode_plugin_runtime::js::{
    Completer, Data, HostCtx, JsError, JsResult, Val, arg_str, async_method, data_to_val, map,
    method, record,
};
use opencode_plugin_spec as spec;
use rune::{El, Ime, col};
use rune_psychoscript::NodeArgs;

use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::services::{lazy_signals, spec_half};
use crate::plugin_host::vm::Vmx;

const STABLE: bool = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(channel) => matches!(channel.as_bytes(), b"stable"),
    None => false,
};
const UNSUPPORTED: &str = if STABLE {
    "The browser isn't available on this platform yet in OpenCode"
} else {
    "The browser isn't available on this platform yet in OpenCode (Rune)"
};

struct WebBrowserHost;

impl binding::Service for WebBrowserHost {
    fn tabs(
        &self,
        _ctx: &mut HostCtx<'_>,
        _session_id: Option<String>,
    ) -> JsResult<Encoded<Vec<HostHandle<spec::BrowserTab>>>> {
        cx::read(Dep::Browser);
        Ok(Encoded::Value(Vec::new()))
    }

    fn get(
        &self,
        _ctx: &mut HostCtx<'_>,
        _id: String,
    ) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        cx::read(Dep::Browser);
        Ok(None)
    }

    fn list(
        &self,
        _ctx: &mut HostCtx<'_>,
        _session_id: String,
        open: Option<Vec<String>>,
    ) -> JsResult<Encoded<Vec<spec::BrowserTabInfo>>> {
        cx::read(Dep::Browser);
        let rows: Vec<spec::BrowserTabInfo> = open
            .unwrap_or_default()
            .into_iter()
            .map(|raw| spec::BrowserTabInfo {
                id: raw,
                url: String::new(),
                title: String::new(),
                open: false,
            })
            .collect();
        Ok(Encoded::Value(rows))
    }

    fn active(
        &self,
        _ctx: &mut HostCtx<'_>,
        _session_id: String,
    ) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        cx::read(Dep::Browser);
        Ok(None)
    }

    fn selected(
        &self,
        _ctx: &mut HostCtx<'_>,
        _session_id: Option<String>,
    ) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        cx::read(Dep::Browser);
        Ok(None)
    }

    fn focused(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<HostHandle<spec::BrowserTab>>> {
        cx::read(Dep::Browser);
        Ok(None)
    }

    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Browser);
        Ok(false)
    }

    fn normalize_url(
        &self,
        _ctx: &mut HostCtx<'_>,
        _url: String,
        _session_id: Option<String>,
    ) -> JsResult<Encoded<String>> {
        Err(JsError::runtime(UNSUPPORTED))
    }

    fn prepare(&self, _ctx: &mut HostCtx<'_>, _seconds: Option<f64>) -> JsResult<()> {
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(WebBrowserHost))?;

    method(ctx, obj, "SessionLinks", |ctx, _| {
        cx::read(Dep::Browser);
        Ok(ctx.new_array(0))
    });
    method(ctx, obj, "SessionLinkKey", |ctx, args| {
        let url = arg_str(ctx, args, 0)?;
        Ok(ctx.new_str(&url))
    });
    method(ctx, obj, "Engine", |ctx, _| {
        cx::read(Dep::Browser);
        Ok(data_to_val(
            ctx,
            &map([
                ("state", Data::String("unsupported".into())),
                ("message", Data::Nil),
                ("downloads", Data::Bool(false)),
                ("policy", Data::Bool(false)),
                ("preview", Data::Bool(false)),
                ("find", Data::Bool(false)),
                ("extensions", Data::Bool(false)),
                ("cookies", Data::Bool(false)),
                ("clearCache", Data::Bool(false)),
                ("hardReload", Data::Bool(false)),
            ]),
        ))
    });

    method(ctx, obj, "TakeAppLinkReview", |_, _| Ok(Val::NULL));
    method(ctx, obj, "HistoryPrepare", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "HistorySearch", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "HistoryVisit", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "HistoryRetitle", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "HistoryAdopt", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "HistoryForget", |_, _| Ok(Val::bool(false)));
    method(ctx, obj, "HistoryClear", |_, _| Ok(Val::bool(false)));
    method(ctx, obj, "HistoryCount", |_, _| Ok(Val::from(0i64)));
    method(ctx, obj, "HistoryImportSources", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "HistoryImportIcon", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "HistoryImportProfile", |ctx, _| {
        Ok(record(ctx, 1, |o| {
            o.str("error", "Browser history import is available in the desktop app.");
        }))
    });
    async_method(ctx, obj, "HistoryImportProfileAsync", |_, _, done: Completer| {
        done.complete(map([(
            "error",
            Data::String("Browser history import is available in the desktop app.".into()),
        )]));
        Ok(())
    })?;
    method(ctx, obj, "ExtAvailable", |_, _| Ok(Val::bool(false)));
    method(ctx, obj, "ExtList", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "ExtBrowserSources", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "ExtBrowserList", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "ExtCancelReview", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "ExtSetEnabled", |ctx, _| {
        Ok(data_to_val(ctx, &map([("ok", Data::Bool(false))])))
    });
    method(ctx, obj, "ExtRemove", |ctx, _| {
        Ok(data_to_val(ctx, &map([("ok", Data::Bool(false))])))
    });
    method(ctx, obj, "ExtSync", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "ExtActions", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "ExtClick", |_, _| Ok(Val::UNDEFINED));
    method(ctx, obj, "ExtClosePopup", |_, _| Ok(Val::UNDEFINED));

    for name in [
        "ExtStageStoreAsync",
        "ExtStageBrowserAsync",
        "ExtStageFolderAsync",
        "ExtApproveAsync",
    ] {
        async_method(ctx, obj, name, |_, _, done: Completer| {
            done.complete(map([
                ("type", Data::String("failed".into())),
                ("reason", Data::String("load".into())),
            ]));
            Ok(())
        })?;
    }
    async_method(ctx, obj, "OpenAsync", |_, _, done: Completer| {
        done.complete(Data::Nil);
        Ok(())
    })?;
    lazy_signals(
        ctx,
        vmx,
        obj,
        "Browser",
        &["Changed", "Picked", "SiteBack", "AddressSelectionChanged", "ImportSite"],
    )
}

/// Preserves `Dep::Browser` invalidation for `Layout.RegionOpen` even without `browser-pane`.
pub fn version(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    (
        rune::Tracked::untracked(&app.composer).focused,
        side.focus.is_focused(),
        side.active_pane_focus,
    )
        .hash(&mut h);
    app.panel_session_id()
        .and_then(|sid| side.sessions.get(sid))
        .map(|st| st.visibility.open())
        .hash(&mut h);
    h.finish()
}

pub fn has_pages(_: &App, _include_find: bool) -> bool {
    false
}

pub fn engine_state_hash(_: &App) -> Option<u64> {
    None
}

pub fn pages(_: &App, _include_find: bool) -> Vec<(String, u64)> {
    Vec::new()
}

pub fn view(_: &mut NodeArgs) -> Result<El, String> {
    Ok(col().key("browser-no-page").grow(1.0).w_full())
}

pub fn ime(_: &mut App, _: &Ime) -> bool {
    false
}
