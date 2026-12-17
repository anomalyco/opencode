//! Host-to-engine wire commands (`HostMsg`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ContextKind, ContextMenuCommand, CpuPixelFormat, PermissionKind, PointerBtn, PreviewSpec,
    RemoteProxyConfig, SitePermissionEntry, WireCookie,
};

fn default_frame_accepted() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    Hello {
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
    OpenTab {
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
    ClickExtension { ext_id: String },
    ListExtensions { request_id: u64 },
    UninstallExtension { ext_id: String },
    ReloadExtension { ext_id: String },
    CancelExtensionOpenTab { request_id: u64 },
    SetTabPolicy { tab_id: u64, file_roots: Vec<String> },
    CloseTab { tab_id: u64 },
    FocusTab { tab_id: u64 },
    /// Exact set of currently visible pane tabs (`vec![]` when panel closed, on Home/Settings, or hidden).
    SetVisibleTabs { tab_ids: Vec<u64> },
    /// Explicit agent RPC unthrottle hold, decoupled from security-sticky `agent_driven`.
    SetTabUnthrottled { tab_id: u64, active: bool },
    /// Freezes (`frozen: true`) or unfreezes (`frozen: false`) a hidden tab via Chromium Page
    /// Lifecycle (`Page.setWebLifecycleState("frozen")`).
    FreezeTab { tab_id: u64, frozen: bool },
    /// Closes the underlying CEF browser for `tab_id` to reclaim its renderer process while
    /// preserving completed downloads, staged uploads, and `ExtensionHost` discarded tab state.
    HibernateTab { tab_id: u64 },
    /// Host-authoritative hidden-frame eviction: releases `tab_id`'s retained GPU snapshot
    /// slots if `tab_id` is currently hidden.
    DropHiddenFrame { tab_id: u64 },
    Navigate { tab_id: u64, url: String },
    Back { tab_id: u64 },
    Forward { tab_id: u64 },
    Reload {
        tab_id: u64,
        #[serde(default)]
        ignore_cache: bool,
    },
    Stop { tab_id: u64 },
    SetZoom { tab_id: u64, factor: f64 },
    /// Mutes or unmutes the page's sound output; the page keeps playing. Kept across navigations,
    /// not across a new browser, so the app sends it again when `TabSnapshot::muted` differs.
    SetAudioMuted { tab_id: u64, muted: bool },
    /// Pages draw in the app's scheme (their `prefers-color-scheme`, scrollbars, blank page), as
    /// Desktop's follow `nativeTheme.themeSource`. An engine from before it ignores the line.
    SetColorScheme { dark: bool },
    /// The window's display refresh rate in Hz (clamped by the engine to 60..=240), scoped to
    /// `tab_id` so windows on mixed-refresh displays never clobber each other. An engine from
    /// before it ignores the line.
    SetFrameRate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<u64>,
        fps: u32,
    },
    Resize { tab_id: u64, width_pt: f32, height_pt: f32, scale: f32 },
    Emulate { tab_id: u64, device: Option<crate::device::Device>, scale: f32 },
    MouseMove { tab_id: u64, x: f32, y: f32, mods: u8, leave: bool },
    MouseButton {
        tab_id: u64,
        x: f32,
        y: f32,
        button: PointerBtn,
        up: bool,
        clicks: u32,
        mods: u8,
    },
    Wheel { tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8 },
    Key {
        tab_id: u64,
        down: bool,
        text: Option<String>,
        named: Option<String>,
        mods: u8,
    },
    EditCmd { tab_id: u64, cmd: String },
    /// Reads the focused frame's selected text (and deletes it when `cut` and editable) without
    /// touching CEF's OS clipboard; emits `EngineMsg::CopiedText` (#1308).
    CopySelection { tab_id: u64, cut: bool },
    /// Confirms the host wrote a cut selection to the OS clipboard so the engine may delete it.
    ConfirmCut { tab_id: u64, token: u64 },
    /// Reports whether the host wrote a page `navigator.clipboard.writeText()` payload (#70903).
    ConfirmClipboardWrite { tab_id: u64, token: u64, ok: bool },
    /// Inserts plain text from the host clipboard into the focused frame without reading CEF's
    /// OS clipboard (#1308).
    PasteText { tab_id: u64, text: String },
    Ime { tab_id: u64, commit: Option<String>, preedit: Option<String> },
    SetInspect { tab_id: u64, enabled: bool },
    HighlightNode { tab_id: u64, backend_node_id: Option<i64> },
    CdpCall {
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    SiteCookies { tab_id: u64, request_id: u64 },
    ClearSite { tab_id: u64, request_id: u64 },
    /// Linux: releases dmabuf slot(s) up to `frame_id` of buffer set `pool`, and when `accepted`
    /// is `true`, confirms the host imported/pushed the frame (`pool > 0` for dmabuf GPU read,
    /// `pool == 0` for Linux `State::Readback` BGRA `CpuFrame` acceptance). When `accepted` is
    /// `false` (missing surface, pure-CPU skip, or forgotten pool), the engine frees the dmabuf
    /// slot without disarming the first-frame watchdog.
    /// macOS: confirms the host received, imported, and pushed an accelerated `IOSurface` frame
    /// for `tab_id` (`pool == 0`, `accepted == true`).
    FrameRead {
        tab_id: u64,
        pool: u64,
        frame_id: u64,
        #[serde(default = "default_frame_accepted")]
        accepted: bool,
    },
    /// Linux: this app can't import the engine's dmabufs; it paints BGRA from now on.
    DmabufFailed { reason: String },
    /// Host grants bounded shared-memory ring slots for a tab's software OSR frames.
    CpuShmGrant {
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
    CpuShmDeny {
        tab_id: u64,
        request_id: u64,
        reason: String,
    },
    /// Host finished reading dirty regions out of `slot` for `seq` and releases it for reuse.
    CpuShmAck {
        tab_id: u64,
        generation: u64,
        slot: u32,
        seq: u64,
        #[serde(default = "default_frame_accepted")]
        accepted: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        need_keyframe: bool,
    },
    /// Host evicted or no longer holds `generation` for `tab_id`; engine drops to `Idle` and re-negotiates.
    CpuShmReset {
        tab_id: u64,
        generation: u64,
    },
    AnswerDialog { tab_id: u64, id: u64, accept: bool, text: String },
    AnswerPermission {
        tab_id: u64,
        id: u64,
        allow: bool,
        #[serde(default)]
        dismiss: bool,
        #[serde(default)]
        persist: bool,
    },
    ResetPermission { origin: String, kind: PermissionKind },
    SyncSitePermissions { entries: Vec<SitePermissionEntry> },
    AnswerAuth {
        tab_id: u64,
        id: u64,
        username: Option<String>,
        password: Option<String>,
    },
    AnswerDownloadSave { tab_id: u64, id: u64, path: Option<String> },
    SetAgentDriven { tab_id: u64, agent_driven: bool },
    ClearSiteCache { tab_id: u64, request_id: u64 },
    Find {
        tab_id: u64,
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
        #[serde(default)]
        user_initiated: bool,
    },
    StopFind { tab_id: u64, clear_selection: bool },
    ContextMenuAction { tab_id: u64, id: u64, action: Option<ContextMenuCommand> },
    SetPartitionProxy {
        #[serde(alias = "partition")]
        server_id: String,
        proxy: Option<RemoteProxyConfig>,
    },
    DropContext { context: ContextKind },
    ProfileCookiesList {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
    },
    ProfileCookiesSet {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        cookies: Vec<WireCookie>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        only_if_empty: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preserve_existing: bool,
    },
    ProfileCookieDelete {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        url: String,
        name: String,
    },
    ProfileProbeCookies { request_id: u64 },
    /// `sites`: origins the engine checks after the clear (an older engine ignores them).
    ClearProfileData {
        request_id: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sites: Vec<String>,
    },
    SetShareSignIns { enabled: bool },
    SyncRemoteCookies {
        request_id: u64,
        partition: String,
        #[serde(default)]
        from_remote: bool,
    },
    TypedCdpCall {
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
        /// The frame an element ref came from; the engine checks it belongs to `session_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    UploadFiles {
        tab_id: u64,
        request_id: u64,
        backend_node_id: i64,
        files: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    DropFiles { tab_id: u64, request_id: u64, x: f64, y: f64, files: Vec<String> },
    /// App-proxied response headers for a remote workspace or artifact `EngineMsg::PreviewFetch`.
    PreviewResponseHead {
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
    PreviewResponseChunk { req_id: u64, data_b64: String },
    /// Marks EOF (`ok: true`) or failure (`ok: false`) for a pending `EngineMsg::PreviewFetch`.
    PreviewResponseEnd { req_id: u64, ok: bool },
    /// User clicked or dismissed an OS notification posted by an extension (`chrome.notifications`).
    ExtensionNotificationEvent {
        ext_id: String,
        notif_id: String,
        clicked: bool,
        by_user: bool,
    },
    /// Whether the app's OS notification sink & Settings > Notifications allow extension toasts.
    SetNotificationsEnabled { enabled: bool },
    Shutdown,
}
