//! Server plugin inventory and skill descriptors (`packages/schema/src/plugin.ts`,
//! `packages/schema/src/skill.ts`, `packages/app/src/providers/catalog/plugin.ts`).
//!
//! Intentionally never reads the temporary `ready` field removed in `anomalyco/opencode#64524`
//! / `#64527`, and tolerates legacy flat plugin objects from older servers without dropping rows.

mod wire;

use serde_json::Value;

/// Where a server plugin comes from (`Plugin.Source`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginSource {
    Builtin,
    Package {
        target: String,
        version: Option<String>,
        outdated: bool,
        updating: bool,
    },
    Local {
        path: String,
    },
    Sdk,
    Unknown(String),
}

/// Capabilities declared by a server plugin (`Plugin.Features`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginFeatures {
    pub server: bool,
    pub tui: bool,
    pub rpc: bool,
    pub gui: bool,
}

/// Runtime status of a server plugin (`Plugin.State`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PluginState {
    #[default]
    Active,
    Failed {
        error: String,
        r#ref: Option<Box<str>>,
    },
    Unknown(String),
}

/// One server plugin entry returned by `GET /api/plugin` or `POST /api/plugin/check`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    pub id: Option<String>,
    pub source: PluginSource,
    pub features: PluginFeatures,
    pub state: PluginState,
}

impl PluginInfo {
    /// Display label matching `packages/app/src/providers/catalog/plugin.ts` (`pluginLabel`).
    pub fn label(&self) -> String {
        if let Some(id) = self.id.as_deref().filter(|s| !s.is_empty()) {
            return id.to_owned();
        }
        match &self.source {
            PluginSource::Package { target, .. } => target.clone(),
            PluginSource::Local { path } => path.clone(),
            PluginSource::Builtin => "builtin".to_owned(),
            PluginSource::Sdk => "sdk".to_owned(),
            PluginSource::Unknown(kind) => kind.clone(),
        }
    }

    pub fn is_builtin(&self) -> bool {
        matches!(self.source, PluginSource::Builtin)
    }

    /// Package target, outdated flag, and updating flag when this plugin comes from a package.
    pub fn package_source(&self) -> Option<(&str, bool, bool)> {
        match &self.source {
            PluginSource::Package { target, outdated, updating, .. } => Some((target.as_str(), *outdated, *updating)),
            _ => None,
        }
    }

    /// Streams `GET /api/plugin` JSON bytes directly into `Vec<PluginInfo>` without building an
    /// intermediate `serde_json::Value` DOM.
    pub fn parse_plugins_bytes(bytes: &[u8]) -> Result<Vec<PluginInfo>, String> {
        wire::parse_plugins_bytes(bytes)
    }
}

/// Labels for non-builtin plugins (`packages/app/src/providers/catalog/plugin.ts` `pluginLabels`).
pub fn plugin_labels(plugins: &[PluginInfo]) -> Vec<String> {
    plugins.iter().filter(|p| !p.is_builtin()).map(PluginInfo::label).collect()
}

/// A plugin's Psychoscript `./gui-experimental` manifest descriptor returned by
/// `GET /api/plugin/gui` (`packages/schema/src/plugin.ts` `Plugin.GuiBundle`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginGuiDescriptor {
    /// Absolute path to the Psychoscript plugin directory containing `plugin.toml`.
    pub directory: String,
    /// Absolute path to the Psychoscript `plugin.toml` manifest.
    pub manifest: String,
    /// Opaque revision value that changes whenever the plugin, its options, or its manifest change.
    pub revision: String,
    /// Plugin options from `opencode.json`, matching what its server entry receives.
    pub options: Value,
    /// Optional inline UTF-8 plugin folder files returned when requested with `include=files`.
    pub files: Vec<(String, String)>,
    /// Server-reported error when `include=files` exceeded folder file or byte caps.
    pub files_error: Option<String>,
}

/// One skill returned by `GET /api/skill` (`packages/schema/src/skill.ts` `Skill.Info`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillInfo {
    pub id: String,
    pub name: String,
    pub path: String,
}

impl SkillInfo {
    /// Streams `GET /api/skill` JSON bytes directly into `Vec<SkillInfo>`, draining unread fields
    /// (including multi-20 KiB `SKILL.md` `"content"`) without building a `serde_json::Value` DOM.
    pub fn parse_skills_bytes(bytes: &[u8]) -> Result<Vec<SkillInfo>, String> {
        wire::parse_skills_bytes(bytes)
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_owned)
}

fn list(v: &Value) -> &[Value] {
    v["data"].as_array().or_else(|| v.as_array()).map_or(&[], Vec::as_slice)
}

/// Parses one `Plugin.Info` entry leniently, preserving unknown source/state kinds and legacy
/// older-server objects (`{ name, version }`) that omit `source`.
pub fn parse_plugin(v: &Value) -> Option<PluginInfo> {
    if !v.is_object() {
        return None;
    }
    let id = str_field(v, "id")
        .or_else(|| str_field(v, "name"))
        .filter(|s| !s.is_empty());
    let source = if v["source"].is_object() {
        match v["source"]["type"].as_str() {
            Some("builtin") => PluginSource::Builtin,
            Some("package") => PluginSource::Package {
                target: str_field(&v["source"], "target").unwrap_or_default(),
                version: str_field(&v["source"], "version").filter(|s| !s.is_empty()),
                outdated: v["source"]["outdated"].as_bool() == Some(true),
                updating: v["source"]["updating"].as_bool() == Some(true),
            },
            Some("local") => PluginSource::Local {
                path: str_field(&v["source"], "path").unwrap_or_default(),
            },
            Some("sdk") => PluginSource::Sdk,
            Some(other) => PluginSource::Unknown(other.to_owned()),
            None => PluginSource::Unknown("unknown".to_owned()),
        }
    } else if id.is_some() {
        // Legacy older-server entry without structured `source`.
        PluginSource::Unknown("legacy".to_owned())
    } else {
        return None;
    };
    let f = &v["features"];
    let features = PluginFeatures {
        server: f["server"].as_bool() == Some(true),
        tui: f["tui"].as_bool() == Some(true),
        rpc: f["rpc"].as_bool() == Some(true),
        gui: f["gui"].as_bool() == Some(true),
    };
    let state = match v["state"]["status"].as_str() {
        Some("active") | None => PluginState::Active,
        Some("failed") => PluginState::Failed {
            error: str_field(&v["state"], "error").unwrap_or_default(),
            r#ref: v["state"]["ref"].as_str().filter(|s| !s.is_empty()).map(Box::<str>::from),
        },
        Some(other) => PluginState::Unknown(other.to_owned()),
    };
    Some(PluginInfo { id, source, features, state })
}

/// Parses a `GET /api/plugin` or `POST /api/plugin/check` response (`{ data: [...] }` or `[...]`).
pub fn parse_plugins(v: &Value) -> Vec<PluginInfo> {
    list(v).iter().filter_map(parse_plugin).collect()
}

/// Parses a `GET /api/plugin/gui` response (`{ location, data: { directory, manifest, revision, options } }`
/// or flat `{ directory, manifest, revision, options }`).
pub fn parse_plugin_gui(v: &Value) -> Option<PluginGuiDescriptor> {
    let obj = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    if !obj.is_object() {
        return None;
    }
    let directory = str_field(obj, "directory").filter(|s| !s.is_empty())?;
    let manifest = str_field(obj, "manifest").filter(|s| !s.is_empty())?;
    let revision = str_field(obj, "revision").filter(|s| !s.is_empty())?;
    let options = match obj.get("options") {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => Value::Object(Default::default()),
    };
    const MAX_FILES: usize = 512;
    const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
    const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
    let mut files = Vec::new();
    let mut total_bytes = 0usize;
    if let Some(arr) = obj.get("files").and_then(Value::as_array) {
        if arr.len() > MAX_FILES {
            return None;
        }
        for item in arr {
            let path = item.get("path").and_then(Value::as_str)?;
            let content = item.get("content").and_then(Value::as_str)?;
            if path.is_empty()
                || path.starts_with(['/', '\\'])
                || path.contains(['\\', '\0'])
                || path.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
                || content.len() > MAX_FILE_BYTES
            {
                return None;
            }
            total_bytes = total_bytes.checked_add(content.len())?;
            if total_bytes > MAX_TOTAL_BYTES {
                return None;
            }
            files.push((path.to_owned(), content.to_owned()));
        }
    }
    let files_error = str_field(obj, "filesError").filter(|s| !s.is_empty());
    Some(PluginGuiDescriptor { directory, manifest, revision, options, files, files_error })
}

/// Parses one `Skill.Info` entry (`id`, `name`, `path` or legacy `location`).
pub fn parse_skill(v: &Value) -> Option<SkillInfo> {
    let name = str_field(v, "name").filter(|s| !s.is_empty())?;
    let id = str_field(v, "id").unwrap_or_default();
    let path = str_field(v, "path").or_else(|| str_field(v, "location")).unwrap_or_default();
    Some(SkillInfo { id, name, path })
}

/// Parses a `GET /api/skill` response (`{ data: [...] }` or `[...]`).
pub fn parse_skills(v: &Value) -> Vec<SkillInfo> {
    list(v).iter().filter_map(parse_skill).collect()
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<PluginFeatures>() == 4);
    assert!(std::mem::size_of::<PluginState>() <= 48);
    assert!(std::mem::size_of::<PluginSource>() <= 64);
    assert!(std::mem::size_of::<PluginInfo>() <= 144);
};
