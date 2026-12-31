//! Host-to-engine wire commands (`HostMsg`).

use serde::Serialize;
use serde_json::Value;

use super::{
    ContextKind, ContextMenuCommand, CpuPixelFormat, PermissionKind, PointerBtn, PreviewSpec,
    RemoteProxyConfig, SitePermissionEntry, WireCookie,
};

define_type_tagged_serialize_enum! {
    #[derive(Clone, Debug, Serialize)]
    pub enum HostMsg {
        "hello" => Hello {
            mach_service: Option<String>,
            pid: u32,
            /// This app shows and answers page dialogs, permissions, and HTTP auth (`prompts.rs`).
            #[serde(default)]
            prompts: bool,
            /// This app handles extension-initiated tab opens (`EngineMsg::ExtensionOpenTab`).
            #[serde(default)]
            extensions: bool,
            /// This app handles `EngineMsg::DownloadSaveRequest` via a native OS Save dialog.
            #[serde(default)]
            download_save: bool,
            /// This app manages multi-pane tab visibility via `SetVisibleTabs` and `SetTabUnthrottled`.
            #[serde(default)]
            tab_lifecycle: bool,
            /// This app settled on software rendering and requires CPU BGRA frames.
            #[serde(default)]
            software_frames: bool,
            /// Highest damage-aware shared-memory CPU OSR protocol version supported by this host.
            #[serde(default)]
            cpu_shm_version: u32,
        },
        "open_tab" => OpenTab {
            tab_id: u64,
            url: String,
            width_pt: f32,
            height_pt: f32,
            scale: f32,
            focused: bool,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            file_roots: Vec<String>,
            #[serde(default, skip_serializing_if = "ContextKind::is_default")]
            context: ContextKind,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            preview: Option<PreviewSpec>,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            agent_driven: bool,
            /// Allows navigating to loaded `chrome-extension://` pages (user tabs & popups only;
            /// never set for agent-driven or isolated tabs).
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            allow_extension_pages: bool,
            /// True when this tab is an anchored extension popup (enables content auto-sizing).
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            is_popup: bool,
            /// When answering `EngineMsg::ExtensionOpenTab`, correlates this newly opened pane tab.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            ext_open_request_id: Option<u64>,
        },
        "click_extension" => ClickExtension { ext_id: String },
        "list_extensions" => ListExtensions { request_id: u64 },
        "uninstall_extension" => UninstallExtension { ext_id: String },
        "reload_extension" => ReloadExtension { ext_id: String },
        "cancel_extension_open_tab" => CancelExtensionOpenTab { request_id: u64 },
        "set_tab_policy" => SetTabPolicy { tab_id: u64, file_roots: Vec<String> },
        "close_tab" => CloseTab { tab_id: u64 },
        "focus_tab" => FocusTab { tab_id: u64 },
        /// Exact set of currently visible pane tabs (`vec![]` when panel closed, on Home/Settings, or hidden).
        "set_visible_tabs" => SetVisibleTabs { tab_ids: Vec<u64> },
        /// Explicit agent RPC unthrottle hold, decoupled from security-sticky `agent_driven`.
        "set_tab_unthrottled" => SetTabUnthrottled { tab_id: u64, active: bool },
        /// Freezes (`frozen: true`) or unfreezes (`frozen: false`) a hidden tab via Chromium Page
        /// Lifecycle (`Page.setWebLifecycleState("frozen")`).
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
            #[serde(default)]
            ignore_cache: bool,
        },
        "stop" => Stop { tab_id: u64 },
        "set_zoom" => SetZoom { tab_id: u64, factor: f64 },
        /// Mutes or unmutes the page's sound output; the page keeps playing. Kept across navigations,
        /// not across a new browser, so the app sends it again when `TabSnapshot::muted` differs.
        "set_audio_muted" => SetAudioMuted { tab_id: u64, muted: bool },
        /// Pages draw in the app's scheme (their `prefers-color-scheme`, scrollbars, blank page), as
        /// Desktop's follow `nativeTheme.themeSource`. An engine from before it ignores the line.
        "set_color_scheme" => SetColorScheme { dark: bool },
        /// The window's display refresh rate in Hz (clamped by the engine to 60..=240), scoped to
        /// `tab_id` so windows on mixed-refresh displays never clobber each other. An engine from
        /// before it ignores the line.
        "set_frame_rate" => SetFrameRate {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            tab_id: Option<u64>,
            fps: u32,
        },
        "resize" => Resize { tab_id: u64, width_pt: f32, height_pt: f32, scale: f32 },
        "emulate" => Emulate { tab_id: u64, device: Option<crate::device::Device>, scale: f32 },
        "mouse_move" => MouseMove { tab_id: u64, x: f32, y: f32, mods: u8, leave: bool },
        "mouse_button" => MouseButton {
            tab_id: u64,
            x: f32,
            y: f32,
            button: PointerBtn,
            up: bool,
            clicks: u32,
            mods: u8,
        },
        "wheel" => Wheel { tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8 },
        "key" => Key {
            tab_id: u64,
            down: bool,
            text: Option<String>,
            named: Option<String>,
            mods: u8,
        },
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
        "cdp_call" => CdpCall {
            tab_id: u64,
            request_id: u64,
            method: String,
            params: Value,
            session_id: Option<String>,
        },
        "site_cookies" => SiteCookies { tab_id: u64, request_id: u64 },
        "clear_site" => ClearSite { tab_id: u64, request_id: u64 },
        /// Linux: releases dmabuf slot(s) up to `frame_id` of buffer set `pool`, and when `accepted`
        /// is `true`, confirms the host imported/pushed the frame (`pool > 0` for dmabuf GPU read,
        /// `pool == 0` for Linux `State::Readback` BGRA `CpuFrame` acceptance). When `accepted` is
        /// `false` (missing surface, pure-CPU skip, or forgotten pool), the engine frees the dmabuf
        /// slot without disarming the first-frame watchdog.
        /// macOS: confirms the host received, imported, and pushed an accelerated `IOSurface` frame
        /// for `tab_id` (`pool == 0`, `accepted == true`).
        "frame_read" => FrameRead {
            tab_id: u64,
            pool: u64,
            frame_id: u64,
            accepted: bool,
        },
        /// Linux: this app can't import the engine's dmabufs; it paints BGRA from now on.
        "dmabuf_failed" => DmabufFailed { reason: String },
        /// Host grants bounded shared-memory ring slots for a tab's software OSR frames.
        "cpu_shm_grant" => CpuShmGrant {
            tab_id: u64,
            request_id: u64,
            generation: u64,
            width: u32,
            height: u32,
            stride: u32,
            slots: u32,
            #[serde(default)]
            format: CpuPixelFormat,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            handles: Vec<u64>,
        },
        /// Host declined shared-memory slot allocation; engine falls back to base64 `CpuFrame`.
        "cpu_shm_deny" => CpuShmDeny {
            tab_id: u64,
            request_id: u64,
            reason: String,
        },
        /// Host finished reading dirty regions out of `slot` for `seq` and releases it for reuse.
        "cpu_shm_ack" => CpuShmAck {
            tab_id: u64,
            generation: u64,
            slot: u32,
            seq: u64,
            accepted: bool,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            need_keyframe: bool,
        },
        /// Host evicted or no longer holds `generation` for `tab_id`; engine drops to `Idle` and re-negotiates.
        "cpu_shm_reset" => CpuShmReset {
            tab_id: u64,
            generation: u64,
        },
        "answer_dialog" => AnswerDialog { tab_id: u64, id: u64, accept: bool, text: String },
        "answer_permission" => AnswerPermission {
            tab_id: u64,
            id: u64,
            allow: bool,
            #[serde(default)]
            dismiss: bool,
            #[serde(default)]
            persist: bool,
        },
        "reset_permission" => ResetPermission { origin: String, kind: PermissionKind },
        "sync_site_permissions" => SyncSitePermissions { entries: Vec<SitePermissionEntry> },
        "answer_auth" => AnswerAuth {
            tab_id: u64,
            id: u64,
            username: Option<String>,
            password: Option<String>,
        },
        "answer_download_save" => AnswerDownloadSave { tab_id: u64, id: u64, path: Option<String> },
        "set_agent_driven" => SetAgentDriven { tab_id: u64, agent_driven: bool },
        "clear_site_cache" => ClearSiteCache { tab_id: u64, request_id: u64 },
        "find" => Find {
            tab_id: u64,
            query: String,
            forward: bool,
            match_case: bool,
            find_next: bool,
            #[serde(default)]
            user_initiated: bool,
        },
        "stop_find" => StopFind { tab_id: u64, clear_selection: bool },
        "context_menu_action" => ContextMenuAction { tab_id: u64, id: u64, action: Option<ContextMenuCommand> },
        "set_partition_proxy" => SetPartitionProxy {
            #[serde(alias = "partition")]
            server_id: String,
            proxy: Option<RemoteProxyConfig>,
        },
        "drop_context" => DropContext { context: ContextKind },
        "profile_cookies_list" => ProfileCookiesList {
            request_id: u64,
            #[serde(default)]
            partition: Option<String>,
        },
        "profile_cookies_set" => ProfileCookiesSet {
            request_id: u64,
            #[serde(default)]
            partition: Option<String>,
            cookies: Vec<WireCookie>,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            only_if_empty: bool,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            preserve_existing: bool,
        },
        "profile_cookie_delete" => ProfileCookieDelete {
            request_id: u64,
            #[serde(default)]
            partition: Option<String>,
            url: String,
            name: String,
        },
        "profile_probe_cookies" => ProfileProbeCookies { request_id: u64 },
        /// `sites`: origins the engine checks after the clear (an older engine ignores them).
        "clear_profile_data" => ClearProfileData {
            request_id: u64,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            sites: Vec<String>,
        },
        "set_share_sign_ins" => SetShareSignIns { enabled: bool },
        "sync_remote_cookies" => SyncRemoteCookies {
            request_id: u64,
            partition: String,
            #[serde(default)]
            from_remote: bool,
        },
        "typed_cdp_call" => TypedCdpCall {
            tab_id: u64,
            request_id: u64,
            method: String,
            params: Value,
            session_id: Option<String>,
            /// The frame an element ref came from; the engine checks it belongs to `session_id`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            frame_id: Option<String>,
        },
        "upload_files" => UploadFiles {
            tab_id: u64,
            request_id: u64,
            backend_node_id: i64,
            files: Vec<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            frame_id: Option<String>,
        },
        "drop_files" => DropFiles { tab_id: u64, request_id: u64, x: f64, y: f64, files: Vec<String> },
        /// App-proxied response headers for a remote workspace or artifact `EngineMsg::PreviewFetch`.
        "preview_response_head" => PreviewResponseHead {
            req_id: u64,
            ok: bool,
            status: u16,
            mime: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            content_length: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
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
