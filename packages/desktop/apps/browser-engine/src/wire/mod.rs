//! Wire message definitions matching `crates/browser-pane/src/protocol.rs` without pulling `rune`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[path = "../../../../crates/browser-pane/src/device.rs"]
pub mod device;
mod types;
pub use types::*;

/// Chromium reports starts even for sources without a corresponding stop signal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    #[default]
    Idle,
    Started,
    Playing,
}

pub const MOD_SHIFT: u8 = 1 << 0;
pub const MOD_CTRL: u8 = 1 << 1;
pub const MOD_ALT: u8 = 1 << 2;
pub const MOD_CMD: u8 = 1 << 3;
/// Version of the damage-aware shared-memory CPU OSR transport negotiated in `Hello`/`Ready`.
pub const CPU_SHM_PROTOCOL_VERSION: u32 = 1;

/// Pixel format stored inside host-allocated CPU shared-memory slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuPixelFormat {
    #[default]
    Bgra8Premul,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerBtn {
    #[default]
    Primary,
    Secondary,
    Middle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorKind {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    ResizeColumn,
    ResizeRow,
    Grab,
    Grabbing,
    NotAllowed,
    Move,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f64,
    pub cursor: CursorKind,
    /// Why the page shows no document: Chromium's net error for a main-frame load that failed, or
    /// `page_crashed` when its renderer went away. Cleared by the next document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
    /// Site favicon as a bounded `data:image/png;base64,...` data URL (`UP-109` `#65094`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    /// Isolation scope of this tab (with proxy credentials stripped), preserved across reconnects.
    #[serde(default, skip_serializing_if = "ContextKind::is_default")]
    pub context: ContextKind,
    /// Set on isolated `oc-preview://` tabs so browser chrome marks them as previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewKindTag>,
    /// Whether this tab is agent-driven (preserved across reconnects so file choosers / HTTP auth stay guarded).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_driven: bool,
    /// Counts main-frame document loads (`on_load_start`); unchanged by `history.pushState`,
    /// `replaceState` and hash changes. `0` from engines before it existed.
    #[serde(default)]
    pub document: u64,
    /// Whether this tab has active audio playback (`HTMLMediaElement` / `AudioContext` via
    /// `TabMediaGate`) or active camera/microphone capture (`DisplayHandler::on_media_access_change`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audible: bool,
    #[serde(default)]
    pub playback: Playback,
    /// Whether the engine mutes the page's sound (`HostMsg::SetAudioMuted`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKindTag {
    Local,
    Remote,
    Artifact,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewSpec {
    Local { root: String, document: String },
    Remote { root: String, session_prefix: String, document: String },
    Artifact { artifact_id: String, path: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PickedElement {
    pub tab_id: u64,
    pub eref: String,
    pub backend_node_id: i64,
    pub selector: String,
    pub label: String,
    pub role: Option<String>,
    pub name: Option<String>,
    pub text: Option<String>,
    pub rect: [f32; 4],
}

fn default_frame_accepted() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    /// `prompts`: the app shows and answers page dialogs, permission prompts, and HTTP auth;
    /// older apps leave it false so the engine suppresses dialogs and denies permissions/auth.
    /// `extensions`: the app handles extension-initiated tab opens (`EngineMsg::ExtensionOpenTab`).
    /// `download_save`: the app handles `EngineMsg::DownloadSaveRequest` via a native Save dialog.
    Hello {
        mach_service: Option<String>,
        pid: u32,
        #[serde(default)]
        prompts: bool,
        #[serde(default)]
        extensions: bool,
        #[serde(default)]
        download_save: bool,
        #[serde(default)]
        tab_lifecycle: bool,
        /// The host window settled on software rendering and requires CPU BGRA frames.
        #[serde(default)]
        software_frames: bool,
        /// Highest damage-aware shared-memory CPU OSR protocol version supported by the host.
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
        #[serde(default)]
        file_roots: Vec<String>,
        /// Partitioned `CefRequestContext` (`Default`, `IsolatedPreview`, `RemoteServer`, or
        /// `Private`). Non-default contexts are strictly invisible to extensions.
        #[serde(default)]
        context: ContextKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<PreviewSpec>,
        /// Set before browser creation so cold-start / restarted agent tabs never race OS file choosers or HTTP auth.
        #[serde(default)]
        agent_driven: bool,
        /// Legacy shorthand for `ContextKind::Private` when `context` is `Default`.
        #[serde(default)]
        isolated: bool,
        /// Allows navigating to loaded `chrome-extension://` pages (user tabs & popups only;
        /// never set for agent-driven or non-default context tabs).
        #[serde(default)]
        allow_extension_pages: bool,
        /// True when this tab is an anchored extension popup (enables content auto-sizing).
        #[serde(default)]
        is_popup: bool,
        /// When answering `EngineMsg::ExtensionOpenTab`, correlates this newly opened pane tab.
        #[serde(default)]
        ext_open_request_id: Option<u64>,
    },
    ClickExtension { ext_id: String },
    ListExtensions { request_id: u64 },
    UninstallExtension { ext_id: String },
    ReloadExtension { ext_id: String },
    CancelExtensionOpenTab { request_id: u64 },
    ExtensionMetrics { request_id: u64 },
    SetTabPolicy { tab_id: u64, file_roots: Vec<String> },
    CloseTab { tab_id: u64 },
    FocusTab { tab_id: u64 },
    /// Exact set of currently visible pane tabs (`vec![]` when panel closed, on Home/Settings, or hidden).
    SetVisibleTabs { tab_ids: Vec<u64> },
    /// Explicit agent RPC unthrottle hold, decoupled from security-sticky `agent_driven`.
    SetTabUnthrottled { tab_id: u64, active: bool },
    /// Freezes (`frozen: true`) or unfreezes (`frozen: false`) a hidden tab via Chromium Page
    /// Lifecycle (`Page.setWebLifecycleState` + `Memory.simulatePressureNotification`).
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
    /// Mutes or unmutes the page's sound output (`CefBrowserHost::SetAudioMuted`); the page keeps
    /// playing and its media elements stay unmuted. Kept across navigations, not across a new
    /// browser (hibernation), so the app sends it again when `TabSnapshot::muted` differs.
    SetAudioMuted { tab_id: u64, muted: bool },
    SetColorScheme { dark: bool },
    SetFrameRate {
        #[serde(default)]
        tab_id: Option<u64>,
        fps: u32,
    },
    Resize { tab_id: u64, width_pt: f32, height_pt: f32, scale: f32 },
    Emulate { tab_id: u64, device: Option<device::Device>, scale: f32 },
    MouseMove { tab_id: u64, x: f32, y: f32, mods: u8, leave: bool },
    MouseButton { tab_id: u64, x: f32, y: f32, button: PointerBtn, up: bool, clicks: u32, mods: u8 },
    Wheel { tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8 },
    Key { tab_id: u64, down: bool, text: Option<String>, named: Option<String>, mods: u8 },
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
    CdpCall { tab_id: u64, request_id: u64, method: String, params: Value, session_id: Option<String> },
    SiteCookies { tab_id: u64, request_id: u64 },
    ClearSite { tab_id: u64, request_id: u64 },
    /// Clears origin-scoped cache storage, service workers, and HTTP cache while keeping cookies.
    ClearSiteCache { tab_id: u64, request_id: u64 },
    /// In-page text search (`FindHandler`).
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
    /// Executes or cancels a held page right-click context menu (`EngineMsg::ContextMenu`).
    ContextMenuAction { tab_id: u64, id: u64, action: Option<ContextMenuCommand> },
    /// Updates or clears the local loopback tunnel proxy on a remote server partition.
    SetPartitionProxy {
        #[serde(alias = "partition")]
        server_id: String,
        proxy: Option<RemoteProxyConfig>,
    },
    /// Closes all connections and drops a non-default preview or remote server context.
    DropContext { context: ContextKind },
    /// Lists all cookies in the default profile (or a `RemoteServer` partition), excluding probe.
    ProfileCookiesList {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
    },
    /// Imports/writes cookies into the default profile (or a `RemoteServer` partition) and flushes.
    ProfileCookiesSet {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        cookies: Vec<WireCookie>,
        /// When true, abort without writing if the target store already holds any non-probe cookie.
        #[serde(default)]
        only_if_empty: bool,
        /// When true, skip cookies whose normalized `(host, path, name)` already exists in the store.
        #[serde(default)]
        preserve_existing: bool,
    },
    /// Deletes a single cookie by URL and name and flushes the store.
    ProfileCookieDelete {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        url: String,
        name: String,
    },
    /// Writes a short-lived probe cookie and flushes so the host can verify disk persistence.
    ProfileProbeCookies { request_id: u64 },
    /// "Sign out everywhere": deletes all cookies, HTTP auth credentials, cert exceptions, and
    /// site storage/caches across the default profile and every active remote server partition.
    /// `sites`: origins the clear is checked against afterwards (every site the profile had cookies
    /// for); older apps send none, and only the cookies are checked.
    ClearProfileData {
        request_id: u64,
        #[serde(default)]
        sites: Vec<String>,
    },
    /// Toggles two-way cookie mirroring between the default profile and remote server partitions.
    SetShareSignIns { enabled: bool },
    /// Explicitly reconciles a remote server partition's cookies with the default profile.
    SyncRemoteCookies {
        request_id: u64,
        partition: String,
        #[serde(default)]
        from_remote: bool,
    },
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
    /// Linux: the app can't import the engine's dmabufs; frames come as BGRA paints from now on.
    DmabufFailed { reason: String },
    /// Host grants bounded shared-memory ring slots for a tab's software OSR frames.
    /// On Unix, `slots` descriptors accompany this line via `SCM_RIGHTS`; on Windows, `handles`
    /// holds process-bound section handles duplicated into the engine PID.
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
    /// The app's answer to a held JavaScript dialog or `beforeunload` (`EngineMsg::Dialog`).
    AnswerDialog { tab_id: u64, id: u64, accept: bool, text: String },
    /// The app's answer to a held permission request (`EngineMsg::PermissionRequest`).
    AnswerPermission {
        tab_id: u64,
        id: u64,
        allow: bool,
        /// When `true` and `!allow`, answers with `CEF_PERMISSION_RESULT_DISMISS` so Chromium does
        /// not permanently block the origin (for `"Not now"`, timeouts, and origin changes).
        #[serde(default)]
        dismiss: bool,
        /// When `true` (`"Always allow"` / `"Never allow"` in `Default`), keeps the grant/block
        /// persistent in Chromium's `HostContentSettingsMap` until changed in `Settings > Browser`.
        /// When `false` (`"Allow this time"`), tracked as a per-tab visit grant and reset on
        /// cross-origin navigation, tab close, or shutdown.
        #[serde(default)]
        persist: bool,
    },
    /// Resets Chromium's `HostContentSettingsMap` entry for `(origin, kind)` back to `DEFAULT`
    /// when a site permission is revoked or changed in `Settings > Browser`.
    ResetPermission { origin: String, kind: PermissionKind },
    /// Syncs Chromium's `Default` `HostContentSettingsMap` to match Rune's persisted
    /// `rune.sitePermissions` (`Default` `"Always allow"` / `"Never allow"` decisions).
    SyncSitePermissions { entries: Vec<SitePermissionEntry> },
    /// The app's answer to an HTTP 401 auth challenge (`EngineMsg::AuthRequest`); `None` cancels.
    AnswerAuth { tab_id: u64, id: u64, username: Option<String>, password: Option<String> },
    /// The app's answer to a human download Save dialog (`EngineMsg::DownloadSaveRequest`); `None` cancels.
    AnswerDownloadSave { tab_id: u64, id: u64, path: Option<String> },
    /// Marks a tab as agent-driven (cancels native file choosers, skips `beforeunload`, rejects HTTP auth).
    SetAgentDriven { tab_id: u64, agent_driven: bool },
    /// Typed CDP call issued strictly by Rune's native Rust `experimental.browser` executors
    /// (`browser_policy::check_typed_cdp`), never exposed to untrusted plugins.
    TypedCdpCall {
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
        /// The frame an element ref came from; the engine checks it belongs to `session_id`.
        #[serde(default)]
        frame_id: Option<String>,
    },
    /// Sets files on a `<input type="file">` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
    UploadFiles {
        tab_id: u64,
        request_id: u64,
        backend_node_id: i64,
        files: Vec<String>,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        frame_id: Option<String>,
    },
    /// Drops staged files onto `(x, y)` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineMsg {
    /// `downloads`: keeps page downloads; `policy`: enforces URL/CDP policy; `prompts`: holds
    /// dialogs/permissions/auth for the app; `popups`: routes pop-ups to managed tabs; `find`:
    /// supports in-page `FindHandler`; `context_menu`: routes right-click menus to the app;
    /// `partitions` / `remote_proxy`: isolated `CefRequestContext` partitions; `agent_tools`:
    /// supports `TypedCdpCall` and flattened OOPIF `sessionId` CDP events; `preview`: serves
    /// isolated `oc-preview://` tabs; `extensions`: hosts verified MV3 extensions over the private
    /// in-process CDP pipe; `agent_files`: confined `UploadFiles` and `DropFiles`.
    Ready {
        chromium_major: u32,
        pid: u32,
        downloads: bool,
        policy: bool,
        #[serde(default)]
        prompts: bool,
        #[serde(default)]
        popups: bool,
        #[serde(default)]
        find: bool,
        #[serde(default)]
        context_menu: bool,
        #[serde(default)]
        partitions: bool,
        #[serde(default)]
        remote_proxy: bool,
        #[serde(default)]
        agent_tools: bool,
        #[serde(default)]
        preview: bool,
        /// The engine tracks one-time vs persistent permissions and supports
        /// `HostMsg::SyncSitePermissions`, `HostMsg::ResetPermission`, and `AnswerPermission.{dismiss,persist}`.
        #[serde(default)]
        permission_sync: bool,
        #[serde(default)]
        preview_credit: bool,
        /// The engine owns `Target.setAutoAttach` / frame exclusion authority (`EngineCdpLedger`).
        #[serde(default)]
        frame_authority: bool,
        #[serde(default)]
        extensions: bool,
        /// The engine exposes `CefCookieManager` list/import/delete/probe/clear & two-way remote cookie mirroring.
        #[serde(default)]
        cookies: bool,
        #[serde(default)]
        agent_files: bool,
        /// The engine enforces the WebAuthn / passkey gate (`TabPasskeyGate`) and emits `PasskeyRefused`.
        #[serde(default)]
        passkeys: bool,
        /// The engine enforces committed-main-frame renderer PID trace isolation and a single engine-wide trace lock.
        #[serde(default)]
        trace_isolation: bool,
        /// The engine runs Copy image / Spellcheck / Languages page-menu commands and fills
        /// `PageContextMenu.{spellcheck, languages, dictionaries}`.
        #[serde(default)]
        menu_extras: bool,
        /// The engine supports `SetVisibleTabs` and `SetTabUnthrottled` tab visibility lifecycle.
        #[serde(default)]
        tab_lifecycle: bool,
        /// The engine supports `FreezeTab`, `HibernateTab`, and `ExtensionWakeTab`.
        #[serde(default)]
        tab_hibernation: bool,
        /// The engine supports host-bridged text copy/cut/paste (`CopySelection`, `PasteText`,
        /// `CopiedText`, and `ContextMenuCommand::{CopyToHost, CutToHost}`).
        #[serde(default)]
        host_clipboard: bool,
        /// Linux: CEF initialized with X11 Ozone (`ozone-platform=x11`), whose clipboard is X11.
        #[serde(default)]
        x11_clipboard: bool,
        /// The engine retains a bounded LRU of single last-frame snapshots across tab switches.
        #[serde(default)]
        retain_hidden_frame: bool,
        /// Chromium's OS process sandbox (`no_sandbox: 0`) is active for this engine run.
        #[serde(default)]
        os_sandbox: bool,
        /// The engine is actively producing CPU BGRA `CpuFrame`s (software OSR mode).
        #[serde(default)]
        software_frames: bool,
        /// Negotiated damage-aware shared-memory CPU OSR protocol version (`0` when disabled).
        #[serde(default)]
        cpu_shm_version: u32,
    },
    /// Copy image's result: the image under the menu, as PNG (base64), for the app's clipboard.
    CopiedImage { tab_id: u64, png_b64: String },
    /// Copy image failed after its fallbacks; `reason` is a short machine token (e.g. `"too_large"`).
    CopyImageFailed { tab_id: u64, reason: String },
    /// Selected text copied or cut by the user for the host app's clipboard (#1308).
    CopiedText {
        tab_id: u64,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut_token: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        write_token: Option<u64>,
    },
    /// A tab whose first navigation became the person's download, now placed (or cancelled):
    /// nothing to show (official `chromium.ts:1076-1083`).
    DownloadOnlyTab { tab_id: u64 },
    ProfileCookies {
        request_id: u64,
        cookies: Vec<WireCookie>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ProfileCookiesImported {
        request_id: u64,
        imported: u32,
        failed: u32,
        #[serde(default)]
        skipped_existing: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        aborted_nonempty: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ProfileProbeReady { request_id: u64, written: bool, cache_dir: String },
    ProfileActionDone { request_id: u64, ok: bool },
    /// Requests bytes for a remote workspace or artifact preview from the app host (server
    /// credentials never enter the engine process).
    PreviewFetch {
        req_id: u64,
        tab_id: u64,
        kind: PreviewKindTag,
        path: String,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<String>,
    },
    /// A preview page attempted to load a file outside its grant or a secret/hidden path.
    PreviewDenied { tab_id: u64 },
    Refused { tab_id: u64, reason: String },
    /// A controlled (`agent_driven`) `Default`-profile tab was refused because its origin holds an
    /// inherited grant (`clipboard-read`, `geolocation`, or `notifications`). Carries the refused
    /// URL so the host can show the notice bar and offer "Open in new tab" without altering `t.url`.
    ControlledPermissionRefused {
        tab_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Dialog { tab_id: u64, dialog: PageDialog },
    DialogsReset { tab_id: u64 },
    PermissionRequest { tab_id: u64, request: PermissionPrompt },
    PermissionDismissed { tab_id: u64, id: u64 },
    AuthRequest { tab_id: u64, challenge: AuthChallenge },
    AuthReset { tab_id: u64 },
    AuthAgentRequired { tab_id: u64, origin: String },
    PopupOpen { tab_id: u64, url: String, background: bool },
    PopupBlocked { tab_id: u64, url: String },
    /// A user-activated non-agent page click on an allow-listed app scheme (`slack:`, `vscode:`,
    /// `mailto:`, etc.) was cancelled in CEF and forwarded to the desktop review bar.
    AppLinkBlocked { tab_id: u64, url: String },
    /// A site asked for a passkey or security key (`navigator.credentials.{get,create}` with
    /// `publicKey`) and the tab's passkey gate refused it (`webauthn-gate.ts`).
    PasskeyRefused {
        tab_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        #[serde(default)]
        main_frame: bool,
        kind: String,
    },
    FileChooserBlocked { tab_id: u64 },
    FindResult { tab_id: u64, count: u32, active_match: u32, final_update: bool },
    ContextMenu { tab_id: u64, menu: PageContextMenu },
    PageDiagnostic { tab_id: u64, level: String, event: String, fields: Value },
    TabList { tabs: Vec<TabSnapshot> },
    TabUpdate { tab: TabSnapshot },
    TabClosed { tab_id: u64 },
    InspectState { tab_id: u64, active: bool, picked: Option<PickedElement> },
    CdpResponse { tab_id: u64, request_id: u64, ok: bool, result: Value },
    CdpEvent { tab_id: u64, method: String, params: Value, session_id: Option<String> },
    CpuFrame {
        tab_id: u64,
        frame_id: u64,
        width: u32,
        height: u32,
        bgra_b64: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        downscaled: bool,
    },
    /// Engine requests host-allocated shared-memory slots for a tab's software OSR frames.
    CpuShmRequest {
        tab_id: u64,
        request_id: u64,
        width: u32,
        height: u32,
        #[serde(default)]
        format: CpuPixelFormat,
    },
    /// Small JSON control message announcing a software OSR frame written into a granted SHM slot.
    CpuShmFrame {
        tab_id: u64,
        generation: u64,
        slot: u32,
        seq: u64,
        predecessor: u64,
        width: u32,
        height: u32,
        stride: u32,
        #[serde(default)]
        format: CpuPixelFormat,
        #[serde(default)]
        full: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dirty_rects: Vec<[u32; 4]>,
    },
    /// Engine released its shared-memory mappings for `(tab_id, generation)`.
    CpuShmRelease {
        tab_id: u64,
        generation: u64,
    },
    /// Windows: a finished BGRA frame in the named D3D11 shared texture. The app signals the
    /// named shared fence to `frame_id` once it has read it, and the engine reuses the texture
    /// only after that.
    SharedFrame { tab_id: u64, frame_id: u64, width: u32, height: u32, texture: String, release_fence: String },
    /// A download started, moved on or ended (agent-driven tabs only). An app from before it skips the message.
    Download { tab_id: u64, file: DownloadFile },
    /// A human-initiated download (or right-click "Save image as…") awaiting an OS Save dialog path
    /// outside the engine profile and `opencode-page-downloads`.
    DownloadSaveRequest {
        tab_id: u64,
        id: u64,
        name: String,
        mime: String,
        #[serde(default)]
        executable: bool,
    },
    /// Linux: a tab's new linear ARGB8888 dmabufs, one file descriptor each, sent with this line
    /// (`SCM_RIGHTS`). Frames name them by `pool` and index.
    DmabufPool { tab_id: u64, pool: u64, buffers: u32, width: u32, height: u32, stride: u32, offset: u32, modifier: u64 },
    /// Linux: a finished frame in buffer `slot` of `pool`. The app says when it has read it
    /// (`HostMsg::FrameRead`), and the engine writes that buffer again only after.
    DmabufFrame { tab_id: u64, frame_id: u64, pool: u64, slot: u32 },
    ExtensionsState {
        request_id: Option<u64>,
        extensions: Vec<crate::extensions::ExtensionActionSnapshot>,
    },
    ExtensionAction {
        action: crate::extensions::ExtensionActionSnapshot,
    },
    ExtensionPopupRequested {
        ext_id: String,
        url: String,
    },
    ExtensionPopupResized {
        ext_id: String,
        width: u32,
        height: u32,
    },
    ExtensionOpenTab {
        request_id: u64,
        ext_id: String,
        url: String,
        active: bool,
    },
    ExtensionFocusTab {
        tab_id: u64,
    },
    /// An extension targeted a discarded (hibernated) tab (`chrome.tabs.{update,reload,highlight}`);
    /// asks the app to wake `tab_id` and apply the requested focus/navigation/reload.
    ExtensionWakeTab {
        tab_id: u64,
        #[serde(default)]
        focus: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default)]
        reload: bool,
    },
    ExtensionFiltersReady,
    ExtensionUninstalled {
        ext_id: String,
        ok: bool,
        error: Option<String>,
    },
    ExtensionReloaded {
        ext_id: String,
        ok: bool,
        error: Option<String>,
    },
    ExtensionIntegrityFailed {
        ext_id: String,
    },
    /// Extension called `chrome.notifications.create`/`update`; app posts via OS notification center.
    ExtensionNotificationShow {
        ext_id: String,
        ext_name: String,
        notif_id: String,
        body: String,
    },
    /// Extension cleared or uninstalled a notification; app removes it from OS notification center.
    ExtensionNotificationClear {
        ext_id: String,
        notif_id: String,
    },
    ExtensionMetrics {
        request_id: u64,
        metrics: crate::extensions::ShimMetrics,
    },
    /// Byte-credit replenishment (or immediate cancellation) for an in-flight `PreviewFetch`.
    PreviewCredit {
        req_id: u64,
        bytes: u32,
        #[serde(default)]
        cancel: bool,
    },
    /// Active IME composition/caret bounds from `OnImeCompositionRangeChanged` in view points.
    ImeCursor {
        tab_id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}
