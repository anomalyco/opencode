//! Line-delimited JSON wire protocol between `crates/browser-pane` and `opencode-browser-engine`.

use std::borrow::Cow;

use rune::{Cursor, KeyPlatform, Mods, PointerButton};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct TypeTag<'a> {
    #[serde(rename = "type", borrow)]
    ty: Cow<'a, str>,
}

/// Defines a `"type"`-tagged `snake_case` IPC enum that keeps Serde's `Serialize` layout
/// while decoding from `&[u8]` via a borrowed tag peek, avoiding `ContentDeserializer`.
macro_rules! define_type_tagged_enum {
    (
        $(#[$enum_meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $tag:literal => $var:ident $({
                    $(
                        $(#[$field_meta:meta])*
                        $field:ident : $ty:ty
                    ),* $(,)?
                })?
            ),* $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        #[serde(tag = "type", rename_all = "snake_case")]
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
            pub fn from_json_slice(bytes: &[u8]) -> Result<Self, serde_json::Error> {
                const VARIANTS: &[&str] = &[$($tag),*];
                let text = core::str::from_utf8(bytes)
                    .map_err(<serde_json::Error as serde::de::Error>::custom)?;
                let peek: super::TypeTag<'_> = serde_json::from_str(text)?;
                match peek.ty.as_ref() {
                    $(
                        $tag => define_type_tagged_enum!(
                            @decode $name, $var, text,
                            $({ $($(#[$field_meta])* $field: $ty),* })?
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

mod engine;
mod host;
mod types;

pub use engine::EngineMsg;
pub use host::HostMsg;
pub use types::{
    AuthChallenge, ContextKind, ContextMenuCommand, DialogKind, ExtensionActionSnapshot,
    ExtensionMenuGroup, ExtensionMenuItem, ExtensionMenuItemKind, PageContextMenu, PageDialog,
    PermissionKind, PermissionPrompt, RemoteProxyConfig, SitePermissionEntry,
};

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

pub(super) fn default_true() -> bool {
    true
}

/// The keys held, for the engine: Control, Alt, Shift and Meta (⌘, or the Windows key). `cmd` is
/// the primary key reported beside its own flag (`ctrl` off macOS, `logo` on it), so it adds
/// nothing unless an event names it alone (a script), where it stands for the primary key.
pub fn pack_mods(m: Mods) -> u8 {
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    let scripted = m.cmd && !m.ctrl && !m.logo;
    let mut bits = 0;
    if m.shift {
        bits |= MOD_SHIFT;
    }
    if m.ctrl || (scripted && !mac) {
        bits |= MOD_CTRL;
    }
    if m.alt {
        bits |= MOD_ALT;
    }
    if m.logo || (scripted && mac) {
        bits |= MOD_CMD;
    }
    bits
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerBtn {
    #[default]
    Primary,
    Secondary,
    Middle,
}

impl From<PointerButton> for PointerBtn {
    fn from(b: PointerButton) -> Self {
        match b {
            PointerButton::Secondary => Self::Secondary,
            PointerButton::Middle => Self::Middle,
            _ => Self::Primary,
        }
    }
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

impl CursorKind {
    pub fn to_rune(self) -> Cursor {
        match self {
            Self::Default => Cursor::Default,
            Self::Pointer => Cursor::Pointer,
            Self::Text => Cursor::Text,
            Self::Crosshair => Cursor::Crosshair,
            Self::ResizeColumn => Cursor::ResizeColumn,
            Self::ResizeRow => Cursor::ResizeRow,
            Self::Grab => Cursor::Grab,
            Self::Grabbing => Cursor::Grabbing,
            Self::NotAllowed => Cursor::NotAllowed,
            Self::Move => Cursor::Move,
        }
    }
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
    /// `page_crashed` when its renderer went away. An engine from before it sends none.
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
    /// Whether this tab is agent-driven (preserved across reconnects).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_driven: bool,
    /// Counts main-frame document loads (`on_load_start`); unchanged by same-document URL changes.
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

/// The host authorizes every server-backed read, including requests for page resources.
/// The engine has no disk access for either scope and uses the same remote wire format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteScope {
    #[default]
    Document,
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewSpec {
    Local { root: String, document: String },
    Remote {
        root: String,
        session_prefix: String,
        document: String,
        #[serde(skip)]
        scope: RemoteScope,
    },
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
                scope: RemoteScope::default(),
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

/// An element chosen with the visual element picker (`Overlay.setInspectMode`), ready to insert
/// as an `@eN` reference in the session composer.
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

/// A human download awaiting an OS Save dialog choice in the host app (`EngineMsg::DownloadSaveRequest`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSaveRequest {
    pub tab_id: u64,
    pub id: u64,
    pub name: String,
    pub mime: String,
    pub executable: bool,
}

/// A file a page downloaded, kept in the engine's private downloads folder for the agent's tools
/// (Desktop's browser keeps them the same way: `gui-plugins/src/browser/files.ts`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadFile {
    /// `file_<n>`, unique in the engine's run.
    pub id: String,
    /// The name the page gave it.
    pub name: String,
    pub mime: String,
    /// Bytes received so far.
    pub bytes: u64,
    pub state: DownloadState,
    /// Where it is on this computer.
    pub path: String,
    /// Why it failed: `too_large` (over 5 MiB, Desktop's limit), `canceled`, or Chromium's
    /// interrupt reason (`network_failed`, `file_no_space`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Source URL captured by the engine in `on_before_download` before any post-download redirect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Pending,
    Completed,
    Failed,
}

fn default_cookie_path() -> String {
    "/".to_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookieSameSite {
    #[default]
    Unspecified,
    NoRestriction,
    Lax,
    Strict,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireCookie {
    /// Leading dot for domain cookies (`.github.com`), bare host for host-only (`github.com`).
    pub host: String,
    pub name: String,
    pub value: String,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    /// Unix timestamp in seconds; `None` for session cookies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<f64>,
    #[serde(default)]
    pub same_site: CookieSameSite,
}
