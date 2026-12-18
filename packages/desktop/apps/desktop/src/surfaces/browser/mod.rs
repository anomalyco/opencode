//! The window's embedded Chromium 156 browser (`browser_pane::BrowserHost`): its pages, the
//! session each belongs to, the engine's background download, and the DevTools calls in flight.
//! The browser plugin (`plugins/browser`) draws the pane, its address bar and its menus over
//! this through the `Browser` service and `ui.browserSurface` (`plugin_host::native::browser`).
//!
//! On `wasm32`, no CEF sidecar engine exists (`EngineStatus::Unsupported`), so `browser-pane` is
//! omitted and this module exposes zero-sized no-op stubs.

pub mod host;
pub mod links;
pub mod persist;
#[cfg(not(target_arch = "wasm32"))]
mod activity;
#[cfg(not(target_arch = "wasm32"))]
mod audio;
#[cfg(not(target_arch = "wasm32"))]
pub mod app_icons;
#[cfg(not(target_arch = "wasm32"))]
pub mod comment;
#[cfg(not(target_arch = "wasm32"))]
mod comment_describe;
#[cfg(not(target_arch = "wasm32"))]
pub mod context_menu;
#[cfg(not(target_arch = "wasm32"))]
pub mod cookie_import;
#[cfg(not(target_arch = "wasm32"))]
mod cookie_migration;
#[cfg(not(target_arch = "wasm32"))]
mod keys;
#[cfg(not(target_arch = "wasm32"))]
pub mod extensions;
#[cfg(not(target_arch = "wasm32"))]
mod openers;
#[cfg(not(target_arch = "wasm32"))]
pub mod preview;
#[cfg(not(target_arch = "wasm32"))]
pub mod poll;
#[cfg(not(target_arch = "wasm32"))] pub(crate) mod poll_fast;
#[cfg(not(target_arch = "wasm32"))]
mod preview_pool;
#[cfg(not(target_arch = "wasm32"))]
pub mod prompts;
#[cfg(not(target_arch = "wasm32"))]
pub mod residency;
#[cfg(not(target_arch = "wasm32"))]
pub mod rpc;
#[cfg(not(target_arch = "wasm32"))]
mod rpc_host;
#[cfg(not(target_arch = "wasm32"))]
mod scene;
#[cfg(not(target_arch = "wasm32"))]
pub mod view;
mod host_impl;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use host_impl::from_session_pane as pane_target;
#[cfg(not(target_arch = "wasm32"))]
pub use host_impl::{BrowserFeature, claims_app_shortcut_for};
#[cfg(not(target_arch = "wasm32"))]
pub use rpc_host::BrowserRpcFeature;

/// The browser plugin's id: its tabs key as `browser:<page id>`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const PLUGIN: &str = "browser";

#[cfg(target_arch = "wasm32")]
mod web {
    use rune::{Tx, Waker};

    use crate::App;
    use crate::panels::SessionPane;

    #[derive(Default)]
    pub struct BrowserHost;

    impl BrowserHost {
        pub fn set_color_scheme(&self, _: bool) {}
        pub fn set_render_tier(&self, _: Option<rune::RenderTier>) {}
        pub fn set_display_hz(&self, _: f64) {}
    }

    #[derive(Default)]
    pub struct BrowserPane {
        pub host: BrowserHost,
    }

    impl App {
        pub fn browser_tab_external_url(&self, _: u64) -> Option<String> { None }
        pub fn external_url_allowed_for_session(&self, _: Option<&str>, _: &str) -> bool { true }
        pub fn open_browser_tab_externally(&mut self, _: u64, _: &mut Tx) {}
        pub fn side_tab_on_active_server(&self, _: &str) -> bool { true }
        pub fn setup_browser(&mut self, _: Waker) {}
        pub fn opens_as_page(&self, _: &str) -> bool { false }
        pub fn opens_as_page_for_session(&self, _: Option<&str>, _: &str) -> bool { false }
        pub fn can_preview_in_browser_for_session(&self, _: Option<&str>) -> bool { false }
        pub fn open_workspace_preview_tab(&mut self, _: &str, _: &str, _: Option<SessionPane>, _: bool) -> u64 { 0 }
        pub fn try_open_artifact_link(&mut self, _: &str, _: &str) -> bool { false }
        pub fn open_new_browser_tab_for_session(&mut self, _: Option<&str>, _: &str, _: Option<SessionPane>, _: bool) -> u64 { 0 }
        pub fn browser_links_in_opencode(&self) -> bool { false }
        pub fn browser_agent_pages_enabled(&self) -> bool { true }
        pub fn sync_visible_browser_tabs(&mut self) {}
        pub fn session_browser_heard(&self, _: &opencode_kit::servers::ServerKey, _: &str) -> Option<u64> { None }
        pub fn browser_heard_stamp(&self) -> u64 { 0 }
        pub fn session_browser_audio(&self, _: &opencode_kit::servers::ServerKey, _: &str) -> Option<bool> { None }
        pub fn set_session_browser_muted(&mut self, _: &opencode_kit::servers::ServerKey, _: &str, _: bool) {}
        pub fn reveal_browser_tab(&mut self, _: u64, _: &mut Tx) {}
        pub(crate) fn note_closing_browser_tab_viewport(&self, _: crate::panels::SessionPane, _: u64) {}
        pub fn set_browser_window_minimized(&mut self, _: bool) {}
        pub fn close_browser_tabs_for_session(&mut self, _: &opencode_kit::servers::ServerKey, _: &str) {}
        pub fn hibernate_browser_tabs_for_session(&mut self, _: &opencode_kit::servers::ServerKey, _: &str) {}
        pub fn hibernate_orphaned_browser_tabs(&mut self) {}
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::BrowserPane;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashMap;
    use rune::time::Instant;

    use browser_pane::{BrowserHost, EngineStatus, bare_url};
    use opencode_kit::servers::ServerKey;
    use rune::{Tx, Waker};

    use super::PLUGIN;
    use crate::App;
    use crate::panels::{SessionPane, panel_key, split_panel_key};

    /// One DevTools call in flight for a plugin or MCP tool.
    pub struct PendingDevtools {
        pub done: rune_psychoscript::Completer,
        pub deadline: Instant,
        pub tab_id: u64,
        pub is_dialog: bool,
    }

    #[derive(Default)]
    pub struct BrowserPane {
        pub host: BrowserHost,
        /// Each `(server, session)` pair's pages, oldest first.
        pub session_tabs: HashMap<(ServerKey, String), Vec<u64>>,
        /// DevTools calls a plugin waits on, by the engine's request id.
        pub devtools: HashMap<u64, PendingDevtools>,
        /// Settings > Browser's cookie import, Clear browsing data and cookie count (`cookie_import`).
        pub cookies: super::cookie_import::CookieJobs,
        /// Each other browser's icon and the browsers' list for Settings > Browser, read off the UI thread (`app_icons`).
        pub app_icons: super::app_icons::AppIcons,
        /// Last observed plugin store version for `plugin.browser/rune.sitePermissions`.
        pub site_permissions_version: u64,
        /// The store generation `plugin.browser/preferences`' mute rules were last read at.
        pub audio_prefs_gen: Option<u64>,
        /// Async preview proxy errors `(tab_id, binding_generation, code)` (e.g. artifact 404).
        pub preview_errors: Option<(
            std::sync::mpsc::Sender<(u64, u64, String)>,
            std::sync::mpsc::Receiver<(u64, u64, String)>,
        )>,
        /// Per-tab server & grant-liveness bindings for `PreviewFetch` (strictly bound by `tab_id`
        /// to the owning session's live server — never consulting the window's active server).
        pub(crate) preview_bindings: HashMap<u64, super::preview::PreviewTabBinding>,
        /// Monotonic generation assigned to each `PreviewTabBinding` to guard `preview_errors`.
        pub(crate) next_preview_gen: u64,
        /// Active host-owned app-scheme link reviews keyed by `tab_id` (rendered natively above
        /// the browser panel with a 128-bit CSPRNG token and 500 ms visible+stationary guard).
        pub active_app_reviews: std::cell::RefCell<HashMap<u64, super::links::AppLinkReview>>,
        /// Persistent SQLite browsing history store (`history.sqlite`, lazily opened).
        pub history: std::cell::RefCell<Option<browser_pane::history::HistoryStore>>,
        /// Serializes human download OS Save dialogs (`EngineMsg::DownloadSaveRequest`) one at a time.
        pub save_dialog_open: bool,
        /// Tabs an agent opened or drove while hidden (`machine.ts` `unseen`, blue `tab.activity` dot).
        pub unseen_tabs: std::collections::HashSet<u64>,
        /// Tabs whose strip close is in flight (`UP-148` `strip.closing`) so reconciliation never re-adds them.
        pub closing_tabs: std::collections::HashSet<u64>,
        /// Tabs a page opened (`PopupOpen`): one whose first navigation only became a download
        /// closes itself once the download has its place (official `closesUnshown`).
        pub page_opened_tabs: std::collections::HashSet<u64>,
        /// Chrome-style opener chains and initial `"New tab"` title holds (`UP-118`).
        pub openers: super::openers::TabOpeners,
        /// Floating element-comment spotlight/editor and whole-page note editor (`panel.tsx:1525-1665`).
        pub overlay: super::comment::BrowserOverlay,
        /// True while Site information popover is on View 2 ("Site settings") so Escape steps back.
        pub site_detailed: bool,
        /// Live Shift key state tracked in `home_modifiers` for synchronous Shift+Click checks.
        pub shift_held: bool,
        /// Window visibility and close-slide grace state for multi-pane browser throttling.
        pub visibility: super::poll::BrowserVisibilityState,
        /// Browser tab IDs rendered via `ui.browserSurface` inside each visible `(panel_sid, panel_key)`
        /// (ensures third-party plugins rendering browser surfaces stay awake while visible).
        pub panel_surfaces: std::cell::RefCell<HashMap<(String, String), Vec<u64>>>,
        /// One-shot auto-wake retry guard for hibernated `RemoteServer` tabs refused with
        /// `browser.proxy.required`, keyed by `tab_id -> "host:port"` so persistent engine refusals
        /// never loop while a fresh tunnel port still auto-recovers once.
        pub(crate) proxy_wake_tried: HashMap<u64, String>,
        /// Saved tab ID -> rekeyed runtime tab ID while Stage B lazy favicons hydrate.
        pub(crate) restored_id_map: HashMap<u64, u64>,
    }

    pub use super::keys::claims_app_shortcut;

    /// `url` when the default browser can open it: a credential-free `http:` or `https:` page,
    /// not `about:blank`, `chrome:`, `data:`, or embedded credentials.
    pub fn external_url(url: &str) -> Option<&str> {
        browser_pane::destination_origin(url).map(|_| url.trim())
    }

    pub(super) fn browser_pref_bool(key: &str, default: bool) -> bool {
        struct Key<'de>(std::borrow::Cow<'de, str>);
        impl<'de> serde::Deserialize<'de> for Key<'de> {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct KeyVisitor;
                impl<'de> serde::de::Visitor<'de> for KeyVisitor {
                    type Value = Key<'de>;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("a JSON object key")
                    }
                    fn visit_borrowed_str<E: serde::de::Error>(
                        self,
                        v: &'de str,
                    ) -> Result<Self::Value, E> {
                        Ok(Key(std::borrow::Cow::Borrowed(v)))
                    }
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        Ok(Key(std::borrow::Cow::Owned(v.to_owned())))
                    }
                    fn visit_string<E: serde::de::Error>(
                        self,
                        v: String,
                    ) -> Result<Self::Value, E> {
                        Ok(Key(std::borrow::Cow::Owned(v)))
                    }
                }
                d.deserialize_str(KeyVisitor)
            }
        }

        struct PrefBoolVisitor<'a>(&'a str);
        impl<'de> serde::de::Visitor<'de> for PrefBoolVisitor<'_> {
            type Value = Option<bool>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a preferences JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Option<bool>, A::Error> {
                let mut found = None;
                while let Some(Key(k)) = map.next_key::<Key<'de>>()? {
                    if k.as_ref() == self.0 {
                        found = map.next_value::<Option<bool>>()?;
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(found)
            }
        }

        crate::storage::text("plugin.browser", "preferences")
            .and_then(|raw| {
                let mut de = serde_json::Deserializer::from_str(&raw);
                let val = serde::Deserializer::deserialize_map(&mut de, PrefBoolVisitor(key)).ok()?;
                de.end().ok()?;
                val
            })
            .unwrap_or(default)
    }

    pub(crate) fn permission_store() -> browser_pane::PermissionStore {
        browser_pane::PermissionStore {
            read: Box::new(|| crate::storage::text("plugin.browser", "rune.sitePermissions").map(|t| t.to_string())),
            write: Box::new(|json| {
                crate::storage::set("plugin.browser", "rune.sitePermissions", json);
                crate::plugin_host::services::store::store_changed("browser", "rune.sitePermissions");
            }),
        }
    }

    /// Whether `url` is a local/loopback/unspecified HTTP(S) address (`127.0.0.0/8`, `0.0.0.0/8`,
    /// `localhost`, `*.localhost`, `[::1]`, `[::]`, IPv4-mapped IPv6, octal/hex/decimal forms).
    fn is_local_or_loopback_http_url(url: &str) -> bool {
        let Some(origin) = browser_pane::destination_origin(url) else { return false };
        let Some((_, authority)) = origin.split_once("://") else { return false };
        let host = if let Some(rest) = authority.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        browser_pane::policy::is_local_or_loopback_host(host)
    }

    impl App {
        /// Resolves the canonical `ServerKey` that owns session `sid`, checking the checked-out
        /// server first (route, open non-draft tab, or loaded session), then `session_server_key`,
        /// `BROWSER_RPC`, and existing `session_tabs` ownership before falling back to `active`.
        pub fn browser_server_for_session(&self, sid: Option<&str>) -> ServerKey {
            let active = crate::servers::runtime::active(self);
            if let Some(id) = sid {
                let on_active = matches!(&*self.route, crate::Route::Session { server, id: rid } if server == active && rid == id)
                    || self.tabs.iter().any(|t| !t.is_draft() && t.server == *active && t.id == id)
                    || self.session_untracked(id).is_some();
                if on_active {
                    return active.clone();
                }
                if let Some(k) = crate::servers::runtime::session_server_key(self, id) {
                    return k;
                }
                if let Some(k) = crate::surfaces::browser::rpc::server_for_session(self, id) {
                    return k;
                }
                if let Some(k) = self.workspace_panes.browser.session_tabs.keys().find_map(|(k, s)| (s == id).then(|| k.clone())) {
                    return k;
                }
            }
            active.clone()
        }

        /// Whether `url` clicked in session `sid` may be handed to the local OS default browser:
        /// refuses non-HTTP(S), credentialed URLs, and any local/loopback URL on a remote server.
        pub fn external_url_allowed_for_session(&self, sid: Option<&str>, url: &str) -> bool {
            let Some(clean) = external_url(url) else { return false };
            let remote = !crate::servers::runtime::is_local_sidecar(&self.browser_server_for_session(sid));
            !(remote && is_local_or_loopback_http_url(clean))
        }

        /// Whether `url` shown in tab `id` may be handed to the local OS default browser:
        /// refuses non-HTTP(S), credentialed URLs, and any local/loopback URL from remote-server tabs.
        pub fn external_url_allowed_for_tab(&self, id: u64, url: &str) -> bool {
            let Some(clean) = external_url(url) else { return false };
            let owner_srv = self.browser_tab_owner(id).map_or_else(|| crate::servers::runtime::active(self), |(k, _)| k);
            let remote = self
                .workspace_panes
                .browser
                .host
                .tab(id)
                .is_some_and(|t| matches!(t.context, browser_pane::ContextKind::RemoteServer { .. }))
                || !crate::servers::runtime::is_local_sidecar(owner_srv);
            !(remote && is_local_or_loopback_http_url(clean))
        }

        /// The page browser tab `id` shows, when the default browser can safely open it.
        pub fn browser_tab_external_url(&self, id: u64) -> Option<String> {
            let url = self.workspace_panes.browser.host.tab(id)?.url.clone();
            self.external_url_allowed_for_tab(id, &url).then(|| url.trim().to_owned())
        }

        /// Opens browser tab `id`'s page in the default browser.
        pub fn open_browser_tab_externally(&mut self, id: u64, tx: &mut Tx) {
            if let Some(url) = self.browser_tab_external_url(id) {
                crate::open_in::open_external(tx, &url);
            }
        }

        /// Whether stored strip key `key` is visible on the currently checked-out server: returns
        /// `false` only for `browser:<id>` keys owned by a different server, keeping standalone
        /// browser tabs and non-browser plugin tabs visible. Reads `session_tabs` untracked so
        /// `resolve_side_region` does not subscribe to unrelated `BrowserPane` ticks (#2554).
        pub fn side_tab_on_active_server(&self, key: &str) -> bool {
            let Some((plugin, tid)) = split_panel_key(key) else {
                return true;
            };
            if plugin == crate::surfaces::mcp_apps::PLUGIN {
                return crate::surfaces::mcp_apps::panel_tab_on_active_server(self, tid);
            }
            if plugin != PLUGIN {
                return true;
            }
            let Ok(id) = tid.parse::<u64>() else {
                return true;
            };
            let active = crate::servers::runtime::active(self);
            rune::Tracked::untracked(&self.workspace_panes.browser)
                .session_tabs
                .iter()
                .find(|(_, ids)| ids.contains(&id))
                .is_none_or(|((srv, _), _)| *srv == *active)
        }

        pub fn setup_browser(&mut self, waker: Waker) {
            self.workspace_panes.browser.overlay.set_waker(waker.clone());
            self.workspace_panes.browser.host.set_waker(waker);
            self.workspace_panes.browser.host.set_shell_shortcut(claims_app_shortcut);
            browser_pane::set_page_zoom_resolver(super::keys::page_zoom_dir);
            browser_pane::set_page_reload_resolver(super::keys::page_reload_kind);
            // The last tab's close leaves the engine up for its idle minute, so a page opened again skips its start.
            self.workspace_panes.browser.host.set_keep_engine(true);
            // The levels live in `plugin.browser` (Desktop's browser plugin namespace); a change goes behind like any other.
            if self.persists() {
                self.workspace_panes.browser.host.remember_site_zoom(browser_pane::ZoomStore {
                    read: Box::new(|| crate::storage::text("plugin.browser", "rune.siteZoom").map(|t| t.to_string())),
                    write: Box::new(|levels| crate::storage::set("plugin.browser", "rune.siteZoom", levels)),
                });
                self.workspace_panes.browser.host.remember_site_permissions(permission_store());
                self.workspace_panes.browser.site_permissions_version =
                    crate::plugin_host::services::store::store_version("browser", "rune.sitePermissions");
            }
        }

        /// Whether `Settings > Browser` (`Open links in`) picks OpenCode's browser over the OS
        /// default browser for a clicked link (defaults to `false`).
        pub fn browser_links_in_opencode(&self) -> bool {
            browser_pref_bool("linksInOpenCode", false)
        }

        /// Whether "Open browser automatically" (`Settings > Browser`) is enabled (defaults to `true`).
        pub fn browser_agent_pages_enabled(&self) -> bool {
            browser_pref_bool("agentPages", true)
        }

        /// No engine can drive live tabs in this build (`Unsupported` or `Fault::NotPublished`).
        pub(crate) fn browser_unsupported(&self) -> bool {
            !self.use_mock_browser() && matches!(
                self.workspace_panes.browser.host.status(),
                EngineStatus::Unsupported | EngineStatus::Failed(browser_pane::Failure { fault: browser_pane::Fault::NotPublished, .. })
            )
        }

        pub(crate) fn use_mock_browser(&self) -> bool {
            (crate::headless() || self.fixture_run.stage.is_some())
                && !self.workspace_panes.browser.host.has_socket_override()
                && std::env::var_os("OPENCODE_BROWSER_LIVE_TEST").as_deref() != Some(std::ffi::OsStr::new("1"))
        }

        /// Whether `experimental.browser` RPC may attach or probe on this window: requires a
        /// supported browser engine, loaded plugin override records, and the built-in `browser`
        /// plugin not disabled in Settings -> Extensions -> Plugins.
        pub(crate) fn browser_rpc_enabled(&self) -> bool {
            if self.browser_unsupported() {
                return false;
            }
            let plugins = rune::Tracked::untracked(&self.plugins);
            plugins.records_known() && plugins.plugin_available(PLUGIN)
        }

        pub fn browser_plugin_ready(&self) -> bool {
            !self.browser_unsupported()
                && !self.narrow()
                && rune::Tracked::untracked(&self.plugins).plugin_available(PLUGIN)
        }

        /// Whether `path`, inside the session's folder, opens as a preview page in the browser pane
        /// rather than as a file tab (`renderer.tsx` `fileOrPage`): an HTML file, the browser
        /// running in a wide window, AND an engine supporting isolated `oc-preview://` (`Ready.preview`).
        /// Older engines lacking `Ready.preview` ALWAYS return `false` so local HTML opens in the
        /// Files source viewer instead of ever falling back to native `file://`.
        pub fn opens_as_page(&self, path: &str) -> bool {
            browser_pane::policy::preview::is_html_path(path)
                && self.browser_plugin_ready()
                && self.browser_preview_supported()
        }

        pub fn opens_as_page_for_session(&self, sid: Option<&str>, path: &str) -> bool {
            self.opens_as_page(path) && self.browser_offers_workspace(sid)
        }

        pub fn can_preview_in_browser_for_session(&self, sid: Option<&str>) -> bool {
            self.browser_plugin_ready()
                && self.browser_preview_supported()
                && self.browser_offers_workspace(sid)
        }

        /// Zero-allocation lookup of the browser tab the page's side panel has selected, whichever
        /// session of the routed session's family owns it (a subagent draws on its root's strip).
        pub fn active_browser_tab_id(&self) -> Option<u64> {
            let active = crate::servers::runtime::active(self);
            self.strip_browser_tab(self.panel_session_id()?)
                .filter(|&id| self.browser_tab_owner(id).is_some_and(|(srv, _)| *srv == *active))
        }

        /// The browser tab session `sid`'s side panel has selected, whichever session of its
        /// family owns it: what the pane's own chrome acts on.
        pub fn shown_browser_tab_for_session(&self, sid: &str) -> Option<u64> {
            let active = crate::servers::runtime::active(self);
            self.strip_browser_tab(self.panel_root(sid))
                .filter(|&id| self.browser_tab_owner(id).is_some_and(|(srv, _)| *srv == *active))
        }

        /// The live browser tab strip `sid` (a panel session) has selected, if one is.
        pub(super) fn strip_browser_tab(&self, sid: &str) -> Option<u64> {
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            let st = side.sessions.get(sid)?;
            let act = st.tab_state.tabs.active.as_deref()?;
            let (plugin, tid) = split_panel_key(act)?;
            if plugin != PLUGIN || !st.tab_state.tabs.all.iter().any(|k| k == act) {
                return None;
            }
            let pane = crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, act);
            if side.adding.iter().any(|n| n.session_id == sid && n.pane == pane && n.over.as_deref() == Some(act)) {
                return None;
            }
            tid.parse::<u64>().ok().filter(|&id| self.workspace_panes.browser.host.tab(id).is_some())
        }

        /// The pane of the routed session's selected browser tab while the keyboard is in it: its
        /// page, or a field of the browser plugin (its address field) when `field` says one has it.
        pub fn focused_browser_pane(&self, field: bool) -> Option<SessionPane> {
            if self.composer.focused {
                return None;
            }
            let sid = self.panel_session_id()?;
            let key = panel_key(PLUGIN, &self.active_browser_tab_id()?.to_string());
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            let st = side.sessions.get(sid)?;
            let pane = crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &key);
            let in_pane = side.focus.is_focused() && side.active_pane_focus == pane;
            (field || in_pane).then_some(pane)
        }

        /// A press on page `id`: the keyboard is in its pane now, as a click inside Desktop's side
        /// region makes it, so ⌘W, ⌘L and ⌘T act on the browser rather than the session's tab.
        pub fn focus_browser_page(&mut self, id: u64) {
            super::rpc::on_user_selected_tab(self, id);
            self.workspace_panes.browser.host.close_extension_popup();
            let Some((srv, owner)) = self.browser_tab_owner(id) else { return };
            if *srv != *crate::servers::runtime::active(self) {
                return;
            }
            let sid = self.panel_root(owner).to_owned();
            let key = panel_key(PLUGIN, &id.to_string());
            let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
            let Some(st) = side.sessions.get(&sid) else { return };
            side.active_pane_focus = crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &key);
            side.focus.focus();
            self.composer.focused = false;
        }

        /// Safe local workspace root for classifying local `file:///` paths into isolated
        /// `PreviewSpec::Local` grants (`#63002`); never forwarded as engine `file_roots`.
        pub fn browser_file_roots(&self, sid: Option<&str>) -> Vec<String> {
            self.browser_file_roots_for(None, sid, None)
        }

        pub(crate) fn browser_file_roots_for(
            &self, owner: Option<&opencode_kit::servers::ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>,
        ) -> Vec<String> {
            if !self.session_server_is_local_for(owner, sid) {
                return Vec::new();
            }
            let Some(id) = sid else { return Vec::new() };
            let dir = self.browser_session_directory_for(owner, id, fallback_dir);
            self.pinned_sidecar_root(&dir).into_iter().collect()
        }

        /// Default browser isolation context for tabs opened in session `sid`: derived from `sid`'s
        /// owning server (NEVER solely from whichever server happens to be active in the window).
        pub fn browser_context_for_session(&self, sid: Option<&str>) -> browser_pane::ContextKind {
            self.browser_context_for_session_for(None, sid)
        }

        pub(crate) fn browser_context_for_session_for(
            &self, owner: Option<&ServerKey>, sid: Option<&str>,
        ) -> browser_pane::ContextKind {
            let inferred;
            let server = match owner {
                Some(k) => k,
                None => {
                    inferred = self.browser_server_for_session(sid);
                    &inferred
                }
            };
            let same_machine = server.is_sidecar()
                && if *server == *crate::servers::runtime::active(self) {
                    match &*self.source {
                        crate::Source::Live { server: live, .. } => live.is_local(),
                        crate::Source::Fixture => true,
                    }
                } else {
                    crate::servers::runtime::own_server().is_none_or(|own| own.is_local())
                };
            if same_machine {
                browser_pane::ContextKind::Default
            } else {
                let id = server.as_str();
                browser_pane::ContextKind::RemoteServer {
                    server_id: id.to_owned(),
                    proxy: self.workspace_panes.browser.host.remote_proxy(id).cloned(),
                }
            }
        }


        /// Context and optional `TabDriver` inherited by a pop-up or "Open link/image in new tab"
        /// triggered from `opener_tab_id`:
        /// - Live `RemoteServer` opener -> same `RemoteServer` with current registered loopback proxy.
        /// - Live `Preview` / `Artifact` / `Private` opener -> fresh `ContextKind::Private`.
        /// - Live `Default` opener -> `ContextKind::Default` (never active server).
        /// - Already-closed opener -> `None` (refuse the open; NEVER downgrade to direct `Private`).
        pub fn browser_context_for_opener(
            &self,
            opener_tab_id: u64,
        ) -> Option<(Option<browser_pane::TabDriver>, browser_pane::ContextKind)> {
            let t = self.workspace_panes.browser.host.tab(opener_tab_id)?;
            let ctx = match &t.context {
                browser_pane::ContextKind::RemoteServer { server_id, proxy } => {
                    let sid = server_id.trim();
                    browser_pane::ContextKind::RemoteServer {
                        server_id: sid.to_owned(),
                        proxy: self.workspace_panes.browser.host.remote_proxy(sid).cloned().or_else(|| proxy.clone()),
                    }
                }
                browser_pane::ContextKind::Default if t.preview.is_none() => browser_pane::ContextKind::Default,
                _ => browser_pane::ContextKind::Private,
            };
            let driver = t.prompts.agent_driven.then(|| t.prompts.driver.clone().unwrap_or(browser_pane::TabDriver::Agent));
            Some((driver, ctx))
        }

        pub fn open_new_browser_tab(&mut self, url: &str) -> u64 {
            self.open_new_browser_tab_in(url, None)
        }

        pub fn open_new_browser_tab_in(&mut self, url: &str, target_pane: Option<SessionPane>) -> u64 {
            let sid = self.active_session_id().map(str::to_owned);
            self.open_new_browser_tab_for_session(sid.as_deref(), url, target_pane, true)
        }

        pub fn open_new_browser_tab_for_session(&mut self, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool) -> u64 {
            self.open_new_browser_tab_for_session_with(sid, url, target_pane, steal_focus, false)
        }

        pub fn open_new_browser_tab_for_session_with(
            &mut self, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool, from_address: bool,
        ) -> u64 {
            let ctx = self.browser_context_for_session(sid);
            self.open_new_browser_tab_with_context(sid, url, target_pane, steal_focus, from_address, ctx, None)
        }

        pub fn open_new_agent_browser_tab_for_session(
            &mut self, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool,
        ) -> u64 {
            self.open_new_controlled_browser_tab_for_session(sid, url, target_pane, steal_focus, browser_pane::TabDriver::Agent)
        }

        pub(crate) fn open_new_agent_browser_tab_for_owner(
            &mut self, owner: &ServerKey, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool,
        ) -> u64 {
            let ctx = self.browser_context_for_session_for(Some(owner), sid);
            self.open_new_browser_tab_with_context_for(
                Some(owner), sid, url, target_pane, steal_focus, false, ctx, Some(browser_pane::TabDriver::Agent),
            )
        }

        pub fn open_new_controlled_browser_tab_for_session(
            &mut self, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool, driver: browser_pane::TabDriver,
        ) -> u64 {
            let ctx = self.browser_context_for_session(sid);
            self.open_new_browser_tab_with_context(sid, url, target_pane, steal_focus, false, ctx, Some(driver))
        }

        fn grant_remote_if_needed_for(
            &mut self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str, agent: bool, ctx: &browser_pane::ContextKind,
        ) {
            if !agent && matches!(ctx, browser_pane::ContextKind::RemoteServer { .. }) {
                super::rpc::grant_remote_navigation_for(self, owner, sid, url);
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn open_web_or_mock_tab(
            &mut self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str, candidate: &str, from_address: bool,
            context: browser_pane::ContextKind, agent_driven: bool, bare_title: bool,
        ) -> u64 {
            if self.use_mock_browser() {
                let refused = browser_pane::refusal(candidate, &[]);
                let resolved = if refused.is_some() { "about:blank" } else { candidate };
                let title = if resolved == "about:blank" { String::new() } else if bare_title { bare_url(resolved) } else { resolved.to_owned() };
                let id = self.insert_mock_blank_tab(resolved, &title);
                if let Some(why) = refused {
                    self.workspace_panes.browser.host.set_mock_refusal(id, why.code());
                }
                id
            } else {
                self.grant_remote_if_needed_for(owner, sid, candidate, agent_driven, &context);
                self.workspace_panes.browser.host.open_tab_with_context(url, Vec::new(), context, from_address, agent_driven)
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub fn open_new_browser_tab_with_context(
            &mut self, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool,
            from_address: bool, context: browser_pane::ContextKind, driver: Option<browser_pane::TabDriver>,
        ) -> u64 {
            self.open_new_browser_tab_with_context_for(None, sid, url, target_pane, steal_focus, from_address, context, driver)
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn open_new_browser_tab_with_context_for(
            &mut self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str, target_pane: Option<SessionPane>, steal_focus: bool,
            from_address: bool, context: browser_pane::ContextKind, driver: Option<browser_pane::TabDriver>,
        ) -> u64 {
            let agent_driven = driver.is_some();
            let candidate = if from_address { browser_pane::resolve_address(url) } else { browser_pane::with_scheme(url) };
            match self.resolve_preview_target_for(owner, sid, None, &candidate, agent_driven) {
                super::preview::PreviewTarget::Preview { display_url, spec } => {
                    return self.open_resolved_preview_tab_for(owner, sid, &display_url, spec, target_pane, steal_focus, driver);
                }
                super::preview::PreviewTarget::Refused(code) => {
                    return self.open_refused_with_driver_for(owner, sid, code, target_pane, steal_focus, driver);
                }
                super::preview::PreviewTarget::NotPreview => {}
            }
            let id = self.open_web_or_mock_tab(owner, sid, url, &candidate, from_address, context, agent_driven, true);
            self.finish_opened_browser_tab_for(owner, sid, id, target_pane, steal_focus, driver)
        }

        /// Loads `url` (or a `:port`) in page `id`. Switches context cleanly between isolated
        /// `oc-preview://` tabs and normal web tabs; bans raw `file://` unconditionally.
        pub fn navigate_browser_tab(&mut self, id: u64, url: &str) {
            self.navigate_browser_tab_with_agent(id, url, false);
        }

        pub fn navigate_browser_tab_with_agent(&mut self, id: u64, url: &str, agent: bool) {
            self.workspace_panes.browser.proxy_wake_tried.remove(&id);
            if !agent {
                self.note_browser_addressed(id);
                crate::plugin_host::services::browser_contract::revoke_tab(self, id);
            }
            let owner = self.browser_tab_owner(id).map(|(k, s)| (k.clone(), s.to_owned()));
            let owner_srv = owner.as_ref().map(|(k, _)| k);
            let sid = owner.as_ref().map(|(_, s)| s.as_str());
            let resolved = browser_pane::resolve_address(url);
            match self.resolve_preview_target_for(owner_srv, sid, None, &resolved, agent) {
                super::preview::PreviewTarget::Preview { display_url, spec } => {
                    return self.reopen_resolved_preview_tab_for(id, owner_srv, sid, &display_url, spec);
                }
                super::preview::PreviewTarget::Refused(code) => {
                    return self.workspace_panes.browser.host.set_mock_refusal(id, code);
                }
                super::preview::PreviewTarget::NotPreview => {}
            }
            let was_preview = self.workspace_panes.browser.host.tab(id).is_some_and(|t| t.preview.is_some());
            if self.use_mock_browser() || was_preview {
                if let Some(why) = browser_pane::refusal(&resolved, &[]) {
                    return self.workspace_panes.browser.host.set_mock_refusal(id, why.code());
                }
                if was_preview {
                    self.revoke_preview_binding(id);
                }
                if self.use_mock_browser() {
                    if was_preview {
                        self.workspace_panes.browser.host.set_mock_preview_clear(id);
                    }
                    let title = if resolved == "about:blank" { String::new() } else { bare_url(&resolved) };
                    self.workspace_panes.browser.host.set_mock_page(id, &resolved, &title);
                } else {
                    let ctx = self.browser_context_for_session_for(owner_srv, sid);
                    self.grant_remote_if_needed_for(owner_srv, sid, &resolved, agent, &ctx);
                    self.workspace_panes.browser.host.reopen_tab_as_web(id, &resolved, ctx);
                }
                return;
            }
            let tab_ctx = self.workspace_panes.browser.host.tab(id).map(|t| (t.residency().is_hibernated(), t.context.clone()));
            if let Some((hibernated, ctx)) = tab_ctx {
                self.grant_remote_if_needed_for(owner_srv, sid, &resolved, agent, &ctx);
                if hibernated {
                    let focused = !agent && self.active_browser_tab_id() == Some(id);
                    self.wake_browser_tab_to_url(id, &resolved, ctx, focused);
                    return;
                }
            }
            self.workspace_panes.browser.host.navigate_with_policy(id, &resolved, false);
        }

        pub fn start_browser_install(&mut self) {
            self.workspace_panes.browser.host.start_install();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{BrowserPane, PendingDevtools, claims_app_shortcut};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::permission_store;
