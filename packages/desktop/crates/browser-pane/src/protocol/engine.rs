//! Engine-to-host wire events and responses (`EngineMsg`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AuthChallenge, CpuPixelFormat, DownloadFile, ExtensionActionSnapshot, PageContextMenu,
    PageDialog, PermissionPrompt, PickedElement, PreviewKindTag, TabSnapshot, WireCookie,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineMsg {
    Ready {
        chromium_major: u32,
        pid: u32,
        /// The engine keeps a page's downloads (`Download`); an engine from before it says nothing.
        #[serde(default)]
        downloads: bool,
        /// The engine enforces URL and workspace `file://` policy in its request handlers.
        #[serde(default)]
        policy: bool,
        /// The engine holds JS dialogs, permissions, and HTTP auth challenges for the app.
        #[serde(default)]
        prompts: bool,
        /// The engine manages pop-ups (`PopupOpen` / `PopupBlocked`) via `LifeSpanHandler`.
        #[serde(default)]
        popups: bool,
        /// The engine supports in-page `FindHandler`.
        #[serde(default)]
        find: bool,
        /// The engine routes page right-click context menus to the app.
        #[serde(default)]
        context_menu: bool,
        /// The engine isolates `Preview`, `Artifact`, `Private`, and `RemoteServer` tabs in dedicated `CefRequestContext`s.
        #[serde(default)]
        partitions: bool,
        /// The engine confines proxied `RemoteServer` partitions via `fixed_servers` + `<-loopback>` + WebRTC/DoH hardening.
        #[serde(default)]
        remote_proxy: bool,
        /// The engine supports `TypedCdpCall` and flattened OOPIF `sessionId` CDP events.
        #[serde(default)]
        agent_tools: bool,
        /// The engine serves isolated `oc-preview://` tabs.
        #[serde(default)]
        preview: bool,
        /// The engine resets Chromium's `HostContentSettingsMap` on one-time/revoked permissions
        /// and supports `HostMsg::ResetPermission` + `AnswerPermission.dismiss`.
        #[serde(default)]
        permission_sync: bool,
        /// The engine emits `EngineMsg::PreviewCredit` for end-to-end preview flow control.
        #[serde(default)]
        preview_credit: bool,
        /// The engine hosts verified MV3 extensions over its private in-process CDP pipe.
        #[serde(default)]
        extensions: bool,
        /// The engine owns `Target.setAutoAttach` and frame exclusion authority (`EngineCdpLedger`).
        #[serde(default)]
        frame_authority: bool,
        /// The engine stages agent files for confined `UploadFiles` and `DropFiles`.
        #[serde(default)]
        agent_files: bool,
        /// The engine exposes `CefCookieManager` list/import/delete/probe/clear & two-way remote cookie mirroring.
        #[serde(default)]
        cookies: bool,
        /// The engine enforces the WebAuthn / passkey gate and emits `PasskeyRefused`.
        #[serde(default)]
        passkeys: bool,
        /// The engine enforces committed-main-frame renderer PID trace isolation and a single engine-wide trace lock.
        #[serde(default)]
        trace_isolation: bool,
        /// The engine supports Copy image, spellcheck toggle, and spellcheck languages in page menus.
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
        #[serde(default)]
        aborted_nonempty: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ProfileProbeReady { request_id: u64, written: bool, cache_dir: String },
    ProfileActionDone { request_id: u64, ok: bool },
    /// Requests bytes for a remote workspace or artifact preview from the app host.
    PreviewFetch {
        req_id: u64,
        tab_id: u64,
        kind: PreviewKindTag,
        path: String,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<String>,
    },
    /// Byte-credit replenishment (or immediate cancellation) for an in-flight `PreviewFetch`.
    PreviewCredit {
        req_id: u64,
        bytes: u32,
        #[serde(default)]
        cancel: bool,
    },
    /// A preview page attempted to load a file outside its grant or a secret/hidden path.
    PreviewDenied { tab_id: u64 },
    /// A frame navigation or redirect was refused by URL policy while keeping the current page.
    Refused { tab_id: u64, reason: String },
    /// Controlled `Default`-profile tab refused due to an inherited site permission; carries the
    /// refused URL for the notice bar and "Open in new tab" without overwriting `BrowserTab.url`.
    ControlledPermissionRefused {
        tab_id: u64,
        #[serde(default)]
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
    /// A user-activated non-agent page click on an allow-listed app scheme was cancelled in CEF
    /// and forwarded to the desktop review bar.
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
    /// The person's Copy image: the image under the menu as PNG (base64), for the app's clipboard.
    CopiedImage { tab_id: u64, png_b64: String },
    /// Copy image failed after its fallbacks; `reason` is a short machine token (e.g. `"too_large"`).
    CopyImageFailed {
        tab_id: u64,
        #[serde(default)]
        reason: String,
    },
    /// Selected text copied or cut by the user for the host app's clipboard (#1308).
    CopiedText {
        tab_id: u64,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut_token: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        write_token: Option<u64>,
    },
    /// A tab whose first navigation became the person's download, now placed (or cancelled).
    DownloadOnlyTab { tab_id: u64 },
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
    /// named shared fence to `frame_id` once it has read it (`rune::native_surface::windows`).
    SharedFrame {
        tab_id: u64,
        frame_id: u64,
        width: u32,
        height: u32,
        texture: String,
        release_fence: String,
    },
    /// A download started, moved on or ended (agent-driven tabs only). An engine from before it sends none.
    Download { tab_id: u64, file: DownloadFile },
    /// A human-initiated download (or right-click "Save image as…") awaiting a native OS Save
    /// dialog path outside the engine profile and `opencode-page-downloads`.
    DownloadSaveRequest {
        tab_id: u64,
        id: u64,
        name: String,
        mime: String,
        #[serde(default)]
        executable: bool,
    },
    /// Linux: a tab's new linear ARGB8888 dmabufs, their descriptors sent with the line
    /// (`SCM_RIGHTS`, `fd_lines.rs`), one per buffer.
    DmabufPool {
        tab_id: u64,
        pool: u64,
        buffers: u32,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
        modifier: u64,
    },
    /// Linux: a finished frame in buffer `slot` of `pool` (`dmabuf.rs`).
    DmabufFrame { tab_id: u64, frame_id: u64, pool: u64, slot: u32 },
    ExtensionsState { request_id: Option<u64>, extensions: Vec<ExtensionActionSnapshot> },
    ExtensionAction { action: ExtensionActionSnapshot },
    ExtensionPopupRequested { ext_id: String, url: String },
    ExtensionPopupResized { ext_id: String, width: u32, height: u32 },
    ExtensionOpenTab { request_id: u64, ext_id: String, url: String, active: bool },
    ExtensionFocusTab { tab_id: u64 },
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
    ExtensionUninstalled { ext_id: String, ok: bool, error: Option<String> },
    ExtensionReloaded { ext_id: String, ok: bool, error: Option<String> },
    ExtensionIntegrityFailed { ext_id: String },
    ExtensionNotificationShow { ext_id: String, ext_name: String, notif_id: String, body: String },
    ExtensionNotificationClear { ext_id: String, notif_id: String },
    /// Active IME composition/caret bounds from `OnImeCompositionRangeChanged` in view points.
    ImeCursor { tab_id: u64, x: i32, y: i32, width: u32, height: u32 },
}
