//! CEF runtime extension manifest parsing (from verified hashed bytes), deny-by-default C++
//! permission stripping, and private/extension URL classification.
//!
//! Shared `_locales` loading, raster icon sniffing, RGBA -> PNG encoding, path confinement, and
//! match-pattern evaluation come from `crates/browser-extensions` (`super::shared`).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

pub use super::shared::icon::{
    closest_icon, read_icon_data_url, rgba_to_png_data_url, within_root,
};
pub use super::shared::manifest::{
    DISALLOWED_REQUIRED_PERMS, checked_string_array, extension_label, extension_page_url,
    glob_match, is_valid_ext_id, matches_host,
};
use super::shared::manifest::{load_locale_messages, resolve_locale_message};

const MAX_LIST_ITEMS: usize = 256;

/// Single deny-by-default allow-list of Chromium C++ API permissions permitted to reach
/// Chromium's `Extension::permissions_data()` (`compatibility.ts:14-33` + `policy.ts:93-95`,
/// excluding APIs implemented or stubbed by our own Rust host and excluding `proxy`,
/// `webRequest*` — which observes all `Default` agent-tab traffic/tabIds in CEF 156 unlike
/// Electron 44 MV3 SW — and `declarativeNetRequestFeedback`, whose `onRuleMatchedDebug` leaks
/// agent-tab URLs/tabIds under `Extensions.loadUnpacked`).
///
/// DENY BY DEFAULT: every non-host-pattern permission outside this exact 16-item list is
/// stripped from Chromium's staged manifest (both required and optional), refused at
/// `permissions.request`, and asserted absent in Chromium's `ExtensionPrefs` post-load.
pub const ALLOWED_CHROMIUM_PERMS: &[&str] = &[
    "activeTab",
    "alarms",
    "background",
    "clipboardRead",
    "clipboardWrite",
    "cookies",
    "declarativeNetRequest",
    "declarativeNetRequestWithHostAccess",
    "idle",
    "offscreen",
    "power",
    "scripting",
    "storage",
    "system.display",
    "tabs",
    "unlimitedStorage",
];

/// Permissions implemented safely by our own extension host (stripped from Chromium C++ so child
/// frames / native Chromium APIs can never bypass our host, while still reported as supported).
pub const SHIMMED_SUPPORTED_PERMS: &[&str] = &[
    "contextMenus",
    "notifications",
    "webNavigation",
];

/// Returns `true` iff `perm` is on the deny-by-default Chromium C++ API allow-list.
pub fn is_allowed_chromium_perm(perm: &str) -> bool {
    ALLOWED_CHROMIUM_PERMS.contains(&perm.trim())
}

/// Returns `true` iff `perm` is supported in this browser (either native Chromium allow-listed or
/// implemented by our own extension host shim).
pub fn is_supported_permission(perm: &str) -> bool {
    let p = perm.trim();
    ALLOWED_CHROMIUM_PERMS.contains(&p) || SHIMMED_SUPPORTED_PERMS.contains(&p)
}

/// Disallowed top-level manifest keys stripped from Chromium's staged `manifest.json` so an
/// extension cannot mutate `Default/Preferences` or activate native Chrome features via
/// `manifest_permissions` without declaring an entry in `"permissions"` (READER-7 C-S1).
const STRIPPED_MANIFEST_KEYS: &[&str] = &[
    "chrome_settings_overrides",
    "chrome_url_overrides",
    "tts_engine",
    "devtools_page",
    "side_panel",
    "omnibox",
    "oauth2",
    "file_browser_handlers",
    "file_system_provider_capabilities",
    "input_components",
    "automation",
    "sockets",
    "bluetooth",
    "usb_printers",
    "trial_tokens",
];

/// Deny-by-default manifest sanitizer for Chromium:
/// - In `"permissions"`: retains ONLY entries in [`ALLOWED_CHROMIUM_PERMS`] after `.trim()`.
/// - In `"optional_permissions"` and `"optional_host_permissions"`: strips ALL entries.
/// - Removes disallowed top-level manifest keys ([`STRIPPED_MANIFEST_KEYS`]).
/// - Strips `_favicon*` entries from `web_accessible_resources[*].resources`.
pub fn strip_disallowed_perms_from_manifest(bytes: &[u8]) -> Option<(bool, Vec<u8>)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut val: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let obj = val.as_object_mut()?;
    let mut changed = false;
    if let Some(arr) = obj.get_mut("permissions").and_then(Value::as_array_mut) {
        let before = arr.len();
        arr.retain(|v| v.as_str().is_some_and(is_allowed_chromium_perm));
        changed |= arr.len() != before;
    }
    for opt_field in ["optional_permissions", "optional_host_permissions"] {
        if let Some(arr) = obj.get_mut(opt_field).and_then(Value::as_array_mut)
            && !arr.is_empty()
        {
            arr.clear();
            changed = true;
        }
    }
    for key in STRIPPED_MANIFEST_KEYS {
        changed |= obj.remove(*key).is_some();
    }
    if let Some(war) = obj.get_mut("web_accessible_resources").and_then(Value::as_array_mut) {
        for entry in war.iter_mut() {
            if let Some(res) = entry.get_mut("resources").and_then(Value::as_array_mut) {
                let before = res.len();
                res.retain(|v| !v.as_str().is_some_and(|s| s.trim().starts_with("_favicon")));
                changed |= res.len() != before;
            }
        }
    }
    if !changed {
        return Some((false, Vec::new()));
    }
    serde_json::to_vec(&val).ok().map(|b| (true, b))
}

#[derive(Clone, Debug)]
pub struct ActionDefaults {
    pub default_title: Option<String>,
    pub default_popup: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct ExtensionManifest {
    pub name: String,
    pub version: String,
    pub permissions: Vec<String>,
    pub hosts: Vec<String>,
    pub action: Option<ActionDefaults>,
    pub options_page: Option<String>,
    pub icon_data_url: Option<String>,
    pub commands: Vec<CommandInfo>,
}

impl ExtensionManifest {
    /// Parses `ExtensionManifest` strictly from already-hashed `manifest.json` bytes (zero
    /// re-read TOCTOU). Refuses non-MV3 manifests, themes, and disallowed required permissions.
    pub fn from_verified_bytes(dir: &Path, bytes: &[u8]) -> Option<Self> {
        let raw = std::str::from_utf8(bytes).ok()?;
        let val: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
        let obj = val.as_object()?;
        if obj.get("manifest_version")?.as_u64()? != 3 || obj.get("theme").is_some_and(|v| !v.is_null()) {
            return None;
        }
        let raw_name = obj.get("name")?.as_str()?;
        let version = extension_label(obj.get("version")?.as_str()?);
        if version.is_empty() {
            return None;
        }
        let default_locale = obj.get("default_locale").and_then(Value::as_str);

        let permissions = checked_string_array(obj.get("permissions"))?;
        if permissions.iter().any(|p| DISALLOWED_REQUIRED_PERMS.contains(&p.as_str())) {
            return None;
        }
        let hosts = checked_string_array(obj.get("host_permissions"))?;

        let locale_messages = load_locale_messages(dir, default_locale);
        let name = resolve_locale_message(raw_name, locale_messages.as_ref());

        let action_obj = obj
            .get("action")
            .or_else(|| obj.get("browser_action"))
            .or_else(|| obj.get("page_action"))
            .and_then(Value::as_object);
        let action = action_obj.map(|a| ActionDefaults {
            default_title: a
                .get("default_title")
                .and_then(Value::as_str)
                .map(|s| resolve_locale_message(s, locale_messages.as_ref())),
            default_popup: a.get("default_popup").and_then(Value::as_str).map(str::to_owned),
        });

        let options_page = obj
            .get("options_ui")
            .and_then(|v| v.get("page"))
            .and_then(Value::as_str)
            .or_else(|| obj.get("options_page").and_then(Value::as_str))
            .map(str::to_owned);

        let icon_map = |m: &serde_json::Map<String, Value>| -> HashMap<String, String> {
            m.iter()
                .take(32)
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        };
        let icons = obj.get("icons").and_then(Value::as_object).map(icon_map).unwrap_or_default();
        let icon_file = closest_icon(&icons).or_else(|| {
            action_obj.and_then(|a| match a.get("default_icon") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Object(m)) => closest_icon(&icon_map(m)),
                _ => None,
            })
        });
        let icon_data_url = icon_file.as_deref().and_then(|f| read_icon_data_url(dir, f));

        let commands = obj
            .get("commands")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .take(MAX_LIST_ITEMS)
                    .map(|(k, v)| CommandInfo {
                        name: extension_label(k),
                        description: extension_label(
                            v.get("description").and_then(Value::as_str).unwrap_or(""),
                        ),
                    })
                    .collect()
            })
            .unwrap_or_default();

        Some(Self { name, version, permissions, hosts, action, options_page, icon_data_url, commands })
    }

    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.iter().any(|p| p == perm)
    }

    pub fn is_filter_extension(&self) -> bool {
        self.has_permission("declarativeNetRequest")
            || self.has_permission("declarativeNetRequestWithHostAccess")
    }

    pub fn reveals_tab(&self, url: &str) -> bool {
        !is_private_url(url)
            && !is_extension_scheme(url)
            && (self.has_permission("tabs") || matches_host(&self.hosts, url))
    }
}

/// Whether `url` uses any extension scheme (`chrome-extension:`, `blob:chrome-extension:`, etc.).
pub fn is_extension_scheme(url: &str) -> bool {
    browser_policy::extension_origin(url)
}

/// Internal preview, artifact, and local file URLs that extensions must never observe.
pub fn is_private_url(url: &str) -> bool {
    let mut cur = url.trim();
    while cur.len() >= 5 && cur.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        cur = cur[5..].trim();
    }
    let lower = cur.to_ascii_lowercase();
    lower.starts_with("file:")
        || lower.starts_with("oc-preview:")
        || lower.starts_with("artifact:")
        || lower.starts_with("workspace:")
}

/// Chromium's built-in PDF viewer component extension ID (`review-rd274.md` N4).
pub const PDF_EXTENSION_ID: &str = "mhjfbmdgcfjbbpaeojofohoefgiehjai";

/// Returns `true` when `url` targets Chromium's built-in PDF viewer component extension
/// (directly or wrapped in `blob:`/`filesystem:`, case-insensitive).
pub fn is_pdf_extension_url(url: &str) -> bool {
    let mut s = url.trim();
    loop {
        if s.len() >= 5 && s.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
            s = s[5..].trim_start();
        } else if s.len() >= 11 && s.as_bytes()[..11].eq_ignore_ascii_case(b"filesystem:") {
            s = s[11..].trim_start();
        } else {
            break;
        }
    }
    if s.len() < 19 || !s.as_bytes()[..19].eq_ignore_ascii_case(b"chrome-extension://") {
        return false;
    }
    let host = s[19..].split(['/', '\\', '?', '#']).next().unwrap_or("");
    host.eq_ignore_ascii_case(PDF_EXTENSION_ID)
}

pub fn extension_id_from_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.len() < 19 || !trimmed.as_bytes()[..19].eq_ignore_ascii_case(b"chrome-extension://") {
        return None;
    }
    let rest = &trimmed[19..];
    if rest.contains('\\') {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?;
    is_valid_ext_id(host).then_some(host)
}

/// Extracts the 32-char extension ID from a `chrome-extension://<id>/...` OR wrapped
/// `blob:chrome-extension://<id>/...` CDP target URL (`review-rd274.md` Round-2 §1a).
pub fn extension_id_from_target_url(url: &str) -> Option<&str> {
    let mut cur = url.trim();
    while cur.len() >= 5 && cur.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        cur = cur[5..].trim();
    }
    extension_id_from_url(cur)
}
