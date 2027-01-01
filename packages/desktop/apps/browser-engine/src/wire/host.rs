//! Host-to-engine wire commands (`HostMsg`).

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::Value;

use super::{
    ContextKind, ContextMenuCommand, CpuPixelFormat, PermissionKind, PointerBtn, PreviewSpec,
    RemoteProxyConfig, SitePermissionEntry, WireCookie, device,
};

fn default_frame_accepted() -> bool {
    true
}

#[derive(Deserialize)]
struct TypeTag<'a> {
    #[serde(rename = "type", borrow)]
    ty: Cow<'a, str>,
}

/// Defines a `"type"`-tagged `snake_case` IPC enum that decodes from `&str` via a borrowed
/// tag peek (avoiding `ContentDeserializer`) without emitting a reverse `Serialize` impl.
/// Field-level Serde options use `@serde(...)` after any `///` or `#[...]` attributes so they
/// attach only to the generated `Fields` helper structs and not to the plain enum declaration.
macro_rules! define_type_tagged_enum {
    (
        $(#[$enum_meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $tag:literal => $var:ident $({
                    $(
                        $(#[$field_meta:meta])*
                        $(@serde($($field_serde:tt)*))?
                        $field:ident : $ty:ty
                    ),* $(,)?
                })?
            ),* $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        $vis enum $name {
            $(
                $(#[$var_meta])*
                $var $({
                    $(
                        $(#[$field_meta])*
                        $field: $ty,
                    )*
                })?,
            )*
        }

        impl $name {
            /// Decodes a `"type"`-tagged JSON object directly into its variant without
            /// buffering through Serde's internal `ContentDeserializer`.
            pub(crate) fn from_json_str(text: &str) -> Result<Self, serde_json::Error> {
                const VARIANTS: &[&str] = &[$($tag),*];
                let peek: TypeTag<'_> = serde_json::from_str(text)?;
                match peek.ty.as_ref() {
                    $(
                        $tag => define_type_tagged_enum!(
                            @decode $name, $var, text,
                            $({ $($(#[serde($($field_serde)*)])? $field: $ty),* })?
                        ),
                    )*
                    other => Err(serde::de::Error::unknown_variant(other, VARIANTS)),
                }
            }
        }
    };
    (
        @decode $name:ident, $var:ident, $text:expr,
        { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? }
    ) => {{
        #[derive(serde::Deserialize)]
        struct Fields {
            $($(#[$field_meta])* $field: $ty,)*
        }
        let decoded: Fields = serde_json::from_str($text)?;
        Ok($name::$var { $($field: decoded.$field),* })
    }};
    (@decode $name:ident, $var:ident, $_text:expr,) => {
        Ok($name::$var)
    };
}

define_type_tagged_enum! {
    #[derive(Clone, Debug)]
    pub enum HostMsg {
        /// `prompts`: the app shows and answers page dialogs, permission prompts, and HTTP auth;
        /// older apps leave it false so the engine suppresses dialogs and denies permissions/auth.
        /// `extensions`: the app handles extension-initiated tab opens (`EngineMsg::ExtensionOpenTab`).
        /// `download_save`: the app handles `EngineMsg::DownloadSaveRequest` via a native Save dialog.
        "hello" => Hello {
            mach_service: Option<String>,
            #[allow(dead_code)]
            pid: u32,
            @serde(default)
            prompts: bool,
            @serde(default)
            extensions: bool,
            @serde(default)
            download_save: bool,
            @serde(default)
            tab_lifecycle: bool,
            /// The host window settled on software rendering and requires CPU BGRA frames.
            @serde(default)
            software_frames: bool,
            /// Highest damage-aware shared-memory CPU OSR protocol version supported by the host.
            @serde(default)
            cpu_shm_version: u32,
        },
        "open_tab" => OpenTab {
            tab_id: u64,
            url: String,
            width_pt: f32,
            height_pt: f32,
            scale: f32,
            focused: bool,
            #[allow(dead_code)]
            @serde(default)
            file_roots: Vec<String>,
            /// Partitioned `CefRequestContext` (`Default`, `IsolatedPreview`, `RemoteServer`, or
            /// `Private`). Non-default contexts are strictly invisible to extensions.
            @serde(default)
            context: ContextKind,
            @serde(default, skip_serializing_if = "Option::is_none")
            preview: Option<PreviewSpec>,
            /// Set before browser creation so cold-start / restarted agent tabs never race OS file choosers or HTTP auth.
            @serde(default)
            agent_driven: bool,
            /// Legacy shorthand for `ContextKind::Private` when `context` is `Default`.
            @serde(default)
            isolated: bool,
            /// Allows navigating to loaded `chrome-extension://` pages (user tabs & popups only;
            /// never set for agent-driven or non-default context tabs).
            @serde(default)
            allow_extension_pages: bool,
            /// True when this tab is an anchored extension popup (enables content auto-sizing).
            @serde(default)
            is_popup: bool,
            /// When answering `EngineMsg::ExtensionOpenTab`, correlates this newly opened pane tab.
            @serde(default)
            ext_open_request_id: Option<u64>,
        },
        "click_extension" => ClickExtension { ext_id: String },
        "list_extensions" => ListExtensions { request_id: u64 },
        "uninstall_extension" => UninstallExtension { ext_id: String },
        "reload_extension" => ReloadExtension { ext_id: String },
        "cancel_extension_open_tab" => CancelExtensionOpenTab { request_id: u64 },
        "extension_metrics" => ExtensionMetrics { request_id: u64 },
        "set_tab_policy" => SetTabPolicy {
            tab_id: u64,
            #[allow(dead_code)]
            file_roots: Vec<String>,
        },
        "close_tab" => CloseTab { tab_id: u64 },
        "focus_tab" => FocusTab { tab_id: u64 },
        /// Exact set of currently visible pane tabs (`vec![]` when panel closed, on Home/Settings, or hidden).
        "set_visible_tabs" => SetVisibleTabs { tab_ids: Vec<u64> },
        /// Explicit agent RPC unthrottle hold, decoupled from security-sticky `agent_driven`.
        "set_tab_unthrottled" => SetTabUnthrottled { tab_id: u64, active: bool },
        /// Freezes (`frozen: true`) or unfreezes (`frozen: false`) a hidden tab via Chromium Page
        /// Lifecycle (`Page.setWebLifecycleState` + `Memory.simulatePressureNotification`).
        "freeze_tab" => FreezeTab { tab_id: u64, frozen: bool },
        /// Closes the underlying CEF browser for `tab_id` to reclaim its renderer process while
        /// preserving completed downloads, staged uploads, and `ExtensionHost` discarded tab state.
        "hibernate_tab" => HibernateTab { tab_id: u64 },
        /// Host-authoritative hidden-frame eviction: releases `tab_id`'s retained GPU snapshot
        /// slots if `tab_id` is currently hidden.
        "drop_hidden_frame" => DropHiddenFrame { tab_id: u64 },
        "navigate" => Navigate { tab_id: u64, url: String },
        /// Navigates an existing isolated preview tab in place within its current `oc-preview://`
        /// grant so back/forward history is preserved. Replies via `EngineMsg::CdpResponse`.
        "navigate_preview" => NavigatePreview { tab_id: u64, request_id: u64, spec: PreviewSpec },
        "back" => Back { tab_id: u64 },
        "forward" => Forward { tab_id: u64 },
        "reload" => Reload {
            tab_id: u64,
            @serde(default)
            ignore_cache: bool,
        },
        "stop" => Stop { tab_id: u64 },
        "set_zoom" => SetZoom { tab_id: u64, factor: f64 },
        /// Mutes or unmutes the page's sound output (`CefBrowserHost::SetAudioMuted`); the page keeps
        /// playing and its media elements stay unmuted. Kept across navigations, not across a new
        /// browser (hibernation), so the app sends it again when `TabSnapshot::muted` differs.
        "set_audio_muted" => SetAudioMuted { tab_id: u64, muted: bool },
        "set_color_scheme" => SetColorScheme { dark: bool },
        "set_frame_rate" => SetFrameRate {
            @serde(default)
            tab_id: Option<u64>,
            fps: u32,
        },
        "resize" => Resize { tab_id: u64, width_pt: f32, height_pt: f32, scale: f32 },
        "emulate" => Emulate { tab_id: u64, device: Option<device::Device>, scale: f32 },
        "mouse_move" => MouseMove { tab_id: u64, x: f32, y: f32, mods: u8, leave: bool },
        "mouse_button" => MouseButton { tab_id: u64, x: f32, y: f32, button: PointerBtn, up: bool, clicks: u32, mods: u8 },
        "wheel" => Wheel { tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8 },
        "key" => Key { tab_id: u64, down: bool, text: Option<String>, named: Option<String>, mods: u8 },
        "edit_cmd" => EditCmd { tab_id: u64, cmd: String },
        /// Reads the focused frame's selected text (and deletes it when `cut` and editable) without
        /// touching CEF's OS clipboard; emits `EngineMsg::CopiedText` (#1308).
        "copy_selection" => CopySelection { tab_id: u64, cut: bool },
        /// Confirms the host wrote a cut selection to the OS clipboard so the engine may delete it.
        "confirm_cut" => ConfirmCut { tab_id: u64, token: u64 },
        /// Reports whether the host wrote a page `navigator.clipboard.writeText()` payload (#70903).
        "confirm_clipboard_write" => ConfirmClipboardWrite { tab_id: u64, token: u64, ok: bool },
        /// Inserts plain text from the host clipboard into the focused frame without reading CEF's
        /// OS clipboard (#1308).
        "paste_text" => PasteText { tab_id: u64, text: String },
        "ime" => Ime { tab_id: u64, commit: Option<String>, preedit: Option<String> },
        "set_inspect" => SetInspect { tab_id: u64, enabled: bool },
        "highlight_node" => HighlightNode { tab_id: u64, backend_node_id: Option<i64> },
        "cdp_call" => CdpCall { tab_id: u64, request_id: u64, method: String, params: Value, session_id: Option<String> },
        "site_cookies" => SiteCookies { tab_id: u64, request_id: u64 },
        "clear_site" => ClearSite { tab_id: u64, request_id: u64 },
        /// Clears origin-scoped cache storage, service workers, and HTTP cache while keeping cookies.
        "clear_site_cache" => ClearSiteCache { tab_id: u64, request_id: u64 },
        /// In-page text search (`FindHandler`).
        "find" => Find {
            tab_id: u64,
            query: String,
            forward: bool,
            match_case: bool,
            find_next: bool,
            @serde(default)
            user_initiated: bool,
        },
        "stop_find" => StopFind { tab_id: u64, clear_selection: bool },
        /// Executes or cancels a held page right-click context menu (`EngineMsg::ContextMenu`).
        "context_menu_action" => ContextMenuAction { tab_id: u64, id: u64, action: Option<ContextMenuCommand> },
        /// Updates or clears the local loopback tunnel proxy on a remote server partition.
        "set_partition_proxy" => SetPartitionProxy {
            @serde(alias = "partition")
            server_id: String,
            proxy: Option<RemoteProxyConfig>,
        },
        /// Closes all connections and drops a non-default preview or remote server context.
        "drop_context" => DropContext { context: ContextKind },
        /// Lists all cookies in the default profile (or a `RemoteServer` partition), excluding probe.
        "profile_cookies_list" => ProfileCookiesList {
            request_id: u64,
            @serde(default)
            partition: Option<String>,
        },
        /// Imports/writes cookies into the default profile (or a `RemoteServer` partition) and flushes.
        "profile_cookies_set" => ProfileCookiesSet {
            request_id: u64,
            @serde(default)
            partition: Option<String>,
            cookies: Vec<WireCookie>,
            /// When true, abort without writing if the target store already holds any non-probe cookie.
            @serde(default)
            only_if_empty: bool,
            /// When true, skip cookies whose normalized `(host, path, name)` already exists in the store.
            @serde(default)
            preserve_existing: bool,
        },
        /// Deletes a single cookie by URL and name and flushes the store.
        "profile_cookie_delete" => ProfileCookieDelete {
            request_id: u64,
            @serde(default)
            partition: Option<String>,
            url: String,
            name: String,
        },
        /// Writes a short-lived probe cookie and flushes so the host can verify disk persistence.
        "profile_probe_cookies" => ProfileProbeCookies { request_id: u64 },
        /// "Sign out everywhere": deletes all cookies, HTTP auth credentials, cert exceptions, and
        /// site storage/caches across the default profile and every active remote server partition.
        /// `sites`: origins the clear is checked against afterwards (every site the profile had cookies
        /// for); older apps send none, and only the cookies are checked.
        "clear_profile_data" => ClearProfileData {
            request_id: u64,
            @serde(default)
            sites: Vec<String>,
        },
        /// Toggles two-way cookie mirroring between the default profile and remote server partitions.
        "set_share_sign_ins" => SetShareSignIns { enabled: bool },
        /// Explicitly reconciles a remote server partition's cookies with the default profile.
        "sync_remote_cookies" => SyncRemoteCookies {
            request_id: u64,
            partition: String,
            @serde(default)
            from_remote: bool,
        },
        /// Linux: releases dmabuf slot(s) up to `frame_id` of buffer set `pool`, and when `accepted`
        /// is `true`, confirms the host imported/pushed the frame (`pool > 0` for dmabuf GPU read,
        /// `pool == 0` for Linux `State::Readback` BGRA `CpuFrame` acceptance). When `accepted` is
        /// `false` (missing surface, pure-CPU skip, or forgotten pool), the engine frees the dmabuf
        /// slot without disarming the first-frame watchdog.
        /// macOS: confirms the host received, imported, and pushed an accelerated `IOSurface` frame
        /// for `tab_id` (`pool == 0`, `accepted == true`).
        "frame_read" => FrameRead {
            #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
            tab_id: u64,
            #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
            pool: u64,
            #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
            frame_id: u64,
            #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
            @serde(default = "default_frame_accepted")
            accepted: bool,
        },
        /// Linux: the app can't import the engine's dmabufs; frames come as BGRA paints from now on.
        "dmabuf_failed" => DmabufFailed {
            #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
            reason: String,
        },
        /// Host grants bounded shared-memory ring slots for a tab's software OSR frames.
        /// On Unix, `slots` descriptors accompany this line via `SCM_RIGHTS`; on Windows, `handles`
        /// holds process-bound section handles duplicated into the engine PID.
        "cpu_shm_grant" => CpuShmGrant {
            tab_id: u64,
            request_id: u64,
            generation: u64,
            width: u32,
            height: u32,
            stride: u32,
            slots: u32,
            @serde(default)
            format: CpuPixelFormat,
            @serde(default, skip_serializing_if = "Vec::is_empty")
            handles: Vec<u64>,
        },
        /// Host declined shared-memory slot allocation; engine falls back to base64 `CpuFrame`.
        "cpu_shm_deny" => CpuShmDeny {
            tab_id: u64,
            request_id: u64,
            #[allow(dead_code)]
            reason: String,
        },
        /// Host finished reading dirty regions out of `slot` for `seq` and releases it for reuse.
        "cpu_shm_ack" => CpuShmAck {
            tab_id: u64,
            generation: u64,
            slot: u32,
            seq: u64,
            @serde(default = "default_frame_accepted")
            accepted: bool,
            @serde(default, skip_serializing_if = "std::ops::Not::not")
            need_keyframe: bool,
        },
        /// Host evicted or no longer holds `generation` for `tab_id`; engine drops to `Idle` and re-negotiates.
        "cpu_shm_reset" => CpuShmReset {
            tab_id: u64,
            generation: u64,
        },
        /// The app's answer to a held JavaScript dialog or `beforeunload` (`EngineMsg::Dialog`).
        "answer_dialog" => AnswerDialog { tab_id: u64, id: u64, accept: bool, text: String },
        /// The app's answer to a held permission request (`EngineMsg::PermissionRequest`).
        "answer_permission" => AnswerPermission {
            tab_id: u64,
            id: u64,
            allow: bool,
            /// When `true` and `!allow`, answers with `CEF_PERMISSION_RESULT_DISMISS` so Chromium does
            /// not permanently block the origin (for `"Not now"`, timeouts, and origin changes).
            @serde(default)
            dismiss: bool,
            /// When `true` (`"Always allow"` / `"Never allow"` in `Default`), keeps the grant/block
            /// persistent in Chromium's `HostContentSettingsMap` until changed in `Settings > Browser`.
            /// When `false` (`"Allow this time"`), tracked as a per-tab visit grant and reset on
            /// cross-origin navigation, tab close, or shutdown.
            @serde(default)
            persist: bool,
        },
        /// Resets Chromium's `HostContentSettingsMap` entry for `(origin, kind)` back to `DEFAULT`
        /// when a site permission is revoked or changed in `Settings > Browser`.
        "reset_permission" => ResetPermission { origin: String, kind: PermissionKind },
        /// Syncs Chromium's `Default` `HostContentSettingsMap` to match Rune's persisted
        /// `rune.sitePermissions` (`Default` `"Always allow"` / `"Never allow"` decisions).
        "sync_site_permissions" => SyncSitePermissions { entries: Vec<SitePermissionEntry> },
        /// The app's answer to an HTTP 401 auth challenge (`EngineMsg::AuthRequest`); `None` cancels.
        "answer_auth" => AnswerAuth { tab_id: u64, id: u64, username: Option<String>, password: Option<String> },
        /// The app's answer to a human download Save dialog (`EngineMsg::DownloadSaveRequest`); `None` cancels.
        "answer_download_save" => AnswerDownloadSave { tab_id: u64, id: u64, path: Option<String> },
        /// Marks a tab as agent-driven (cancels native file choosers, skips `beforeunload`, rejects HTTP auth).
        "set_agent_driven" => SetAgentDriven { tab_id: u64, agent_driven: bool },
        /// Typed CDP call issued strictly by Rune's native Rust `experimental.browser` executors
        /// (`browser_policy::check_typed_cdp`), never exposed to untrusted plugins.
        "typed_cdp_call" => TypedCdpCall {
            tab_id: u64,
            request_id: u64,
            method: String,
            params: Value,
            session_id: Option<String>,
            /// The frame an element ref came from; the engine checks it belongs to `session_id`.
            @serde(default)
            frame_id: Option<String>,
        },
        /// Sets files on a `<input type="file">` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
        "upload_files" => UploadFiles {
            tab_id: u64,
            request_id: u64,
            backend_node_id: i64,
            files: Vec<String>,
            @serde(default)
            session_id: Option<String>,
            @serde(default)
            frame_id: Option<String>,
        },
        /// Drops staged files onto `(x, y)` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
        "drop_files" => DropFiles { tab_id: u64, request_id: u64, x: f64, y: f64, files: Vec<String> },
        /// App-proxied response headers for a remote workspace or artifact `EngineMsg::PreviewFetch`.
        "preview_response_head" => PreviewResponseHead {
            req_id: u64,
            ok: bool,
            status: u16,
            mime: String,
            @serde(default, skip_serializing_if = "Option::is_none")
            content_length: Option<u64>,
            @serde(default, skip_serializing_if = "Option::is_none")
            content_range: Option<String>,
        },
        /// App-proxied base64 body chunk for a pending `EngineMsg::PreviewFetch`.
        "preview_response_chunk" => PreviewResponseChunk { req_id: u64, data_b64: String },
        /// Marks EOF (`ok: true`) or failure (`ok: false`) for a pending `EngineMsg::PreviewFetch`.
        "preview_response_end" => PreviewResponseEnd { req_id: u64, ok: bool },
        /// User clicked or dismissed an OS notification posted by an extension (`chrome.notifications`).
        "extension_notification_event" => ExtensionNotificationEvent {
            ext_id: String,
            notif_id: String,
            clicked: bool,
            by_user: bool,
        },
        /// Whether the app's OS notification sink & Settings > Notifications allow extension toasts.
        "set_notifications_enabled" => SetNotificationsEnabled { enabled: bool },
        "shutdown" => Shutdown,
    }
}
