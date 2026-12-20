//! Prompts, context menus, extension actions, and storage-isolation context wire types.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::default_true;

/// Live toolbar button snapshot for one loaded extension (`apps/browser-engine/src/extensions/mod.rs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionActionSnapshot {
    pub ext_id: String,
    pub name: String,
    pub version: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub badge_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge_text_color: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDialog {
    pub id: u64,
    pub kind: DialogKind,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub default_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
    Leave,
}

impl DialogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::Confirm => "confirm",
            Self::Prompt => "prompt",
            Self::Leave => "leave",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionKind {
    Camera,
    Microphone,
    Location,
    Notifications,
    ClipboardRead,
}

impl PermissionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Location => "location",
            Self::Notifications => "notifications",
            Self::ClipboardRead => "clipboard-read",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePermissionEntry {
    pub origin: String,
    pub kind: PermissionKind,
    pub allow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionPrompt {
    pub id: u64,
    pub origin: String,
    pub top_origin: String,
    pub kinds: Vec<PermissionKind>,
    #[serde(default)]
    pub is_media: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthChallenge {
    pub id: u64,
    pub origin: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub realm: String,
    pub scheme: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionMenuItemKind {
    #[default]
    Normal,
    Checkbox,
    Radio,
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMenuItem {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: ExtensionMenuItemKind,
    #[serde(default)]
    pub checked: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMenuGroup {
    pub ext_id: String,
    pub title: String,
    pub items: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageContextMenu {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub page_url: String,
    #[serde(default)]
    pub frame_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_url: Option<String>,
    #[serde(default)]
    pub is_image: bool,
    #[serde(default)]
    pub has_image_contents: bool,
    #[serde(default)]
    pub is_editable: bool,
    #[serde(default)]
    pub selection_text: String,
    #[serde(default)]
    pub can_cut: bool,
    #[serde(default)]
    pub can_copy: bool,
    #[serde(default)]
    pub can_paste: bool,
    #[serde(default)]
    pub can_select_all: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misspelled_word: Option<String>,
    #[serde(default)]
    pub suggestions: Vec<String>,
    /// Current profile spellcheck toggle state (populated when `is_editable && Ready.menu_extras`).
    #[serde(default)]
    pub spellcheck: bool,
    /// Enabled spellcheck BCP-47 dictionary tags (populated when `is_editable && Ready.menu_extras`).
    #[serde(default)]
    pub languages: Vec<String>,
    /// Offerable spellcheck BCP-47 dictionary tags (empty on macOS, as official).
    #[serde(default)]
    pub dictionaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<ExtensionMenuGroup>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProxyConfig {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
}

impl RemoteProxyConfig {
    pub(crate) fn is_valid_endpoint(&self) -> bool {
        crate::policy::validate_proxy_endpoint(
            &self.host,
            self.port,
            self.username.as_deref(),
            self.password.as_deref(),
        )
        .is_ok()
    }
}

impl std::fmt::Debug for RemoteProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteProxyConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username.as_ref().map(|_| "<redacted>"))
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("realm", &self.realm)
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextKind {
    #[default]
    Default,
    /// Workspace preview (`oc-preview://`): distinct per `(workspace, grant)`.
    Preview {
        workspace: String,
        grant: String,
    },
    /// Artifact preview: distinct namespace from workspace previews.
    Artifact {
        artifact_id: String,
    },
    /// Per-tab ephemeral private context (keyed strictly by `tab_id`).
    Private,
    /// Per-remote-server isolated context keyed strictly by canonical server identity.
    RemoteServer {
        #[serde(alias = "partition")]
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy: Option<RemoteProxyConfig>,
    },
}

impl<'de> Deserialize<'de> for ContextKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(variant_identifier, rename_all = "snake_case")]
        enum Tag {
            Default,
            Preview,
            Artifact,
            Private,
            RemoteServer,
        }
        #[derive(Deserialize)]
        struct Raw {
            kind: Tag,
            workspace: Option<String>,
            grant: Option<String>,
            artifact_id: Option<String>,
            #[serde(alias = "partition")]
            server_id: Option<String>,
            proxy: Option<RemoteProxyConfig>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind {
            Tag::Default => Ok(Self::Default),
            Tag::Preview => Ok(Self::Preview {
                workspace: raw.workspace.ok_or_else(|| serde::de::Error::missing_field("workspace"))?,
                grant: raw.grant.ok_or_else(|| serde::de::Error::missing_field("grant"))?,
            }),
            Tag::Artifact => Ok(Self::Artifact {
                artifact_id: raw
                    .artifact_id
                    .ok_or_else(|| serde::de::Error::missing_field("artifact_id"))?,
            }),
            Tag::Private => Ok(Self::Private),
            Tag::RemoteServer => Ok(Self::RemoteServer {
                server_id: raw.server_id.ok_or_else(|| serde::de::Error::missing_field("server_id"))?,
                proxy: raw.proxy,
            }),
        }
    }
}

impl ContextKind {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }

    pub fn is_isolated(&self) -> bool {
        !self.is_default()
    }

    pub fn redacted(&self) -> Self {
        match self {
            Self::RemoteServer { server_id, .. } => Self::RemoteServer {
                server_id: server_id.trim().to_owned(),
                proxy: None,
            },
            Self::Preview { workspace, grant } => Self::Preview {
                workspace: workspace.trim().to_owned(),
                grant: grant.trim().to_owned(),
            },
            Self::Artifact { artifact_id } => Self::Artifact {
                artifact_id: artifact_id.trim().to_owned(),
            },
            other => other.clone(),
        }
    }

    pub fn is_supported(&self, partitions: bool, remote_proxy: bool) -> bool {
        match self {
            Self::Default => true,
            Self::Preview { .. } | Self::Artifact { .. } | Self::Private => partitions,
            // Remote servers ALWAYS require an authenticated loopback tunnel proxy (never direct).
            Self::RemoteServer { .. } => partitions && remote_proxy,
        }
    }

    /// Populates `RemoteServer.proxy` from `proxies` when missing (or unconditionally when
    /// `refresh` is `true`), optionally trimming `server_id` in place. Returns `false` only when
    /// `self` is a `RemoteServer` whose resolved proxy is absent or fails endpoint validation.
    pub(crate) fn resolve_cached_proxy(
        &mut self,
        proxies: &HashMap<String, RemoteProxyConfig>,
        normalize_id: bool,
        refresh: bool,
    ) -> bool {
        let Self::RemoteServer { server_id, proxy } = self else {
            return true;
        };
        let trimmed = server_id.trim();
        if refresh || proxy.is_none() {
            *proxy = proxies.get(trimmed).cloned();
        }
        if normalize_id {
            *server_id = trimmed.to_owned();
        }
        proxy.as_ref().is_some_and(RemoteProxyConfig::is_valid_endpoint)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextMenuCommand {
    Back,
    Forward,
    Reload,
    HardReload,
    Cut,
    Copy,
    /// Cut routed through the host clipboard (`CopiedText` + `frame.del()`, never touching X11).
    CutToHost,
    /// Copy routed through the host clipboard (`CopiedText`, never touching X11).
    CopyToHost,
    Paste,
    PastePlain,
    SelectAll,
    CopyImage,
    SaveImage { url: String },
    ReplaceMisspelling { word: String },
    AddToDictionary { word: String },
    ToggleSpellcheck,
    ToggleLanguage { value: String },
    ExtensionItem { ext_id: String, item_id: String },
}

impl<'de> Deserialize<'de> for ContextMenuCommand {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(variant_identifier, rename_all = "snake_case")]
        enum Tag {
            Back,
            Forward,
            Reload,
            HardReload,
            Cut,
            Copy,
            CutToHost,
            CopyToHost,
            Paste,
            PastePlain,
            SelectAll,
            CopyImage,
            SaveImage,
            ReplaceMisspelling,
            AddToDictionary,
            ToggleSpellcheck,
            ToggleLanguage,
            ExtensionItem,
        }
        #[derive(Deserialize)]
        struct Raw {
            kind: Tag,
            url: Option<String>,
            word: Option<String>,
            value: Option<String>,
            ext_id: Option<String>,
            item_id: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind {
            Tag::Back => Ok(Self::Back),
            Tag::Forward => Ok(Self::Forward),
            Tag::Reload => Ok(Self::Reload),
            Tag::HardReload => Ok(Self::HardReload),
            Tag::Cut => Ok(Self::Cut),
            Tag::Copy => Ok(Self::Copy),
            Tag::CutToHost => Ok(Self::CutToHost),
            Tag::CopyToHost => Ok(Self::CopyToHost),
            Tag::Paste => Ok(Self::Paste),
            Tag::PastePlain => Ok(Self::PastePlain),
            Tag::SelectAll => Ok(Self::SelectAll),
            Tag::CopyImage => Ok(Self::CopyImage),
            Tag::SaveImage => Ok(Self::SaveImage {
                url: raw.url.ok_or_else(|| serde::de::Error::missing_field("url"))?,
            }),
            Tag::ReplaceMisspelling => Ok(Self::ReplaceMisspelling {
                word: raw.word.ok_or_else(|| serde::de::Error::missing_field("word"))?,
            }),
            Tag::AddToDictionary => Ok(Self::AddToDictionary {
                word: raw.word.ok_or_else(|| serde::de::Error::missing_field("word"))?,
            }),
            Tag::ToggleSpellcheck => Ok(Self::ToggleSpellcheck),
            Tag::ToggleLanguage => Ok(Self::ToggleLanguage {
                value: raw.value.ok_or_else(|| serde::de::Error::missing_field("value"))?,
            }),
            Tag::ExtensionItem => Ok(Self::ExtensionItem {
                ext_id: raw.ext_id.ok_or_else(|| serde::de::Error::missing_field("ext_id"))?,
                item_id: raw.item_id.ok_or_else(|| serde::de::Error::missing_field("item_id"))?,
            }),
        }
    }
}
