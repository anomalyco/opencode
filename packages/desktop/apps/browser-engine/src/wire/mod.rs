//! Wire message definitions matching `crates/browser-pane/src/protocol.rs` without pulling `rune`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[path = "../../../../crates/browser-pane/src/device.rs"]
pub mod device;
mod host;
mod types;
pub use host::HostMsg;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewSpec {
    Local { root: String, document: String },
    Remote { root: String, session_prefix: String, document: String },
    Artifact { artifact_id: String, path: String },
}

impl<'de> Deserialize<'de> for PreviewSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(variant_identifier, rename_all = "snake_case")]
        enum Tag {
            Local,
            Remote,
            Artifact,
        }
        #[derive(Deserialize)]
        struct Raw {
            kind: Tag,
            root: Option<String>,
            session_prefix: Option<String>,
            document: Option<String>,
            artifact_id: Option<String>,
            path: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind {
            Tag::Local => Ok(Self::Local {
                root: raw.root.ok_or_else(|| serde::de::Error::missing_field("root"))?,
                document: raw.document.ok_or_else(|| serde::de::Error::missing_field("document"))?,
            }),
            Tag::Remote => Ok(Self::Remote {
                root: raw.root.ok_or_else(|| serde::de::Error::missing_field("root"))?,
                session_prefix: raw
                    .session_prefix
                    .ok_or_else(|| serde::de::Error::missing_field("session_prefix"))?,
                document: raw.document.ok_or_else(|| serde::de::Error::missing_field("document"))?,
            }),
            Tag::Artifact => Ok(Self::Artifact {
                artifact_id: raw
                    .artifact_id
                    .ok_or_else(|| serde::de::Error::missing_field("artifact_id"))?,
                path: raw.path.ok_or_else(|| serde::de::Error::missing_field("path"))?,
            }),
        }
    }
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

#[derive(Clone, Debug, Serialize)]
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
    #[cfg_attr(not(windows), allow(dead_code))]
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
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    DmabufPool { tab_id: u64, pool: u64, buffers: u32, width: u32, height: u32, stride: u32, offset: u32, modifier: u64 },
    /// Linux: a finished frame in buffer `slot` of `pool`. The app says when it has read it
    /// (`HostMsg::FrameRead`), and the engine writes that buffer again only after.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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
