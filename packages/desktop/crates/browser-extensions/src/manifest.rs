//! Manifest parsing, `__MSG_*__` localization, verified raster icon reading, extension ID
//! derivation, match-pattern algebra, and strict Chrome version comparison.
//!
//! Shared across `browser-extensions` and `opencode-browser-engine`, mirroring upstream
//! `packages/gui-plugins/src/browser/profile/{extensions,extension-api/match-pattern}.ts`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use base64::Engine as _;
#[cfg(feature = "use-rune-sha")]
use rune_sha::Sha256;
use serde_json::Value;
// `apps/browser-engine` includes this file via `#[path]` without `rune-sha`.
#[cfg(not(feature = "use-rune-sha"))]
use sha2::{Digest, Sha256};

#[cfg(not(target_arch = "wasm32"))]
pub use super::icon::{
    closest_icon, extension_icon_data_url, inspect_raster_icon, read_icon_data_url,
    rgba_to_png_data_url, within_root,
};
#[cfg(feature = "install")]
pub use super::review::{
    extension_access, extension_compatibility, is_all_sites_pattern, review_hosts,
};

#[cfg(not(target_arch = "wasm32"))]
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

const MAX_LIST_ITEMS: usize = 256;
const MAX_ITEM_CHARS: usize = 256;

/// Native Chromium permissions still refused at install/load because they bypass the extension
/// host boundary (`debugger` attaches CDP to any tab; `proxy` MITMs all traffic).
/// `nativeMessaging`, `downloads`, and `management` are stripped from Chromium's C++
/// `PermissionsData` at load time (with fail-closed post-load verification) and answered by dead
/// stubs, so extensions declaring them install as `Partial` matching official Electron.
pub const DISALLOWED_REQUIRED_PERMS: &[&str] = &[
    "debugger",
    "proxy",
];

/// Constant-time byte slice equality (used for SHA-256 digests and single-use review tokens).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Whether `id` is a valid 32-character Chromium extension ID (`a..p`).
pub fn is_valid_ext_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Derives the 32-character Chromium extension ID (`a..p`) from an SPKI DER public key
/// (`extensions.ts:219-228`).
pub fn extension_id(spki_der: &[u8]) -> String {
    let digest = Sha256::digest(spki_der);
    encode_id(&digest[..16])
}

/// Encodes a 16-byte CRX3 `crx_id` into Chromium's 32-char `a..p` alphabet.
pub fn encode_id(bytes_16: &[u8]) -> String {
    let mut out = String::with_capacity(bytes_16.len() * 2);
    for &b in bytes_16 {
        out.push((b'a' + (b >> 4)) as char);
        out.push((b'a' + (b & 0x0f)) as char);
    }
    out
}

/// Derives the 32-character Chromium extension ID (`a..p`) from a base64-encoded manifest `key`.
pub fn derive_id_from_key_b64(key_b64: &str) -> Option<String> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(key_b64.trim())
        .ok()?;
    Some(extension_id(&der))
}

/// Parsed fields of an extension's `manifest.json` (`extensions.ts:15-44`).
#[derive(Clone, Debug)]
pub struct Manifest {
    pub manifest_version: u32,
    pub name: String,
    pub version: String,
    pub default_locale: Option<String>,
    pub key: Option<String>,
    pub is_theme: bool,
    pub icons: HashMap<String, String>,
    pub action_default_popup: Option<String>,
    pub action_default_icon: Option<IconSpec>,
    pub options_page: Option<String>,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
    pub optional_permissions: Vec<String>,
    pub optional_host_permissions: Vec<String>,
    pub content_script_matches: Vec<String>,
    pub externally_connectable: Vec<String>,
    pub web_accessible_resources: Vec<String>,
    pub has_background: bool,
    pub has_commands: bool,
    pub has_devtools_page: bool,
    pub has_side_panel: bool,
    pub has_omnibox: bool,
    pub has_oauth2: bool,
    pub has_url_overrides: bool,
    pub has_settings_overrides: bool,
}

#[derive(Clone, Debug)]
pub enum IconSpec {
    Single(String),
    Sized(HashMap<String, String>),
}

/// Parses raw `manifest.json` text (stripping UTF-8 BOM if present).
/// Enforces valid Chrome dotted-integer `version` and sanitizes/bounds permission & host lists.
pub fn parse_manifest(raw: &str) -> Option<Manifest> {
    let val: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let obj = val.as_object()?;
    let manifest_version = u32::try_from(obj.get("manifest_version")?.as_u64()?).ok()?;
    let name = obj.get("name")?.as_str()?.to_owned();
    let version = obj.get("version")?.as_str()?.trim().to_owned();
    parse_version(&version)?;
    let default_locale = obj.get("default_locale").and_then(Value::as_str).map(str::to_owned);
    let key = obj.get("key").and_then(Value::as_str).map(str::to_owned);
    let is_theme = obj.get("theme").is_some_and(|v| !v.is_null());

    let icons = string_map(obj.get("icons"));
    let action_obj = obj
        .get("action")
        .or_else(|| obj.get("browser_action"))
        .or_else(|| obj.get("page_action"))
        .and_then(Value::as_object);
    let action_default_popup = action_obj
        .and_then(|a| a.get("default_popup"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let action_default_icon = action_obj.and_then(|a| parse_icon_spec(a.get("default_icon")?));

    let options_page = obj
        .get("options_ui")
        .and_then(|v| v.get("page"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("options_page").and_then(Value::as_str))
        .map(str::to_owned);

    let permissions = checked_string_array(obj.get("permissions"))?;
    let host_permissions = checked_string_array(obj.get("host_permissions"))?;
    let optional_permissions = checked_string_array(obj.get("optional_permissions"))?;
    let optional_host_permissions = checked_string_array(obj.get("optional_host_permissions"))?;

    let mut content_script_matches = Vec::new();
    if let Some(cs_val) = obj.get("content_scripts")
        && !cs_val.is_null()
    {
        let scripts = cs_val.as_array()?;
        if scripts.len() > MAX_LIST_ITEMS {
            return None;
        }
        for script in scripts {
            let script_obj = script.as_object()?;
            let matches = checked_string_array(script_obj.get("matches"))?;
            if content_script_matches.len().checked_add(matches.len())? > MAX_LIST_ITEMS {
                return None;
            }
            content_script_matches.extend(matches);
        }
    }

    let externally_connectable = parse_externally_connectable(obj.get("externally_connectable"))?;
    let web_accessible_resources = parse_web_accessible_resources(obj.get("web_accessible_resources"))?;

    Some(Manifest {
        manifest_version,
        name,
        version,
        default_locale,
        key,
        is_theme,
        icons,
        action_default_popup,
        action_default_icon,
        options_page,
        permissions,
        host_permissions,
        optional_permissions,
        optional_host_permissions,
        content_script_matches,
        externally_connectable,
        web_accessible_resources,
        has_background: obj.get("background").is_some_and(|v| !v.is_null()),
        has_commands: obj.get("commands").is_some_and(|v| !v.is_null()),
        has_devtools_page: obj.get("devtools_page").is_some_and(|v| !v.is_null()),
        has_side_panel: obj.get("side_panel").is_some_and(|v| !v.is_null()),
        has_omnibox: obj.get("omnibox").is_some_and(|v| !v.is_null()),
        has_oauth2: obj.get("oauth2").is_some_and(|v| !v.is_null()),
        has_url_overrides: obj.get("chrome_url_overrides").is_some_and(|v| !v.is_null()),
        has_settings_overrides: obj.get("chrome_settings_overrides").is_some_and(|v| !v.is_null()),
    })
}

/// Reads and parses `dir/manifest.json` using a bounded non-symlink handle (`<= 1 MiB`).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_manifest(dir: &Path) -> Option<Manifest> {
    let bytes = super::integrity::read_regular_file_bounded(&dir.join("manifest.json"), MAX_MANIFEST_BYTES)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_manifest(text)
}

/// Loads `_locales/<default_locale>/messages.json` once into a lowercase-keyed message map
/// (bounded `<= 1 MiB`, symlink-free).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_locale_messages(
    dir: &Path,
    default_locale: Option<&str>,
) -> Option<HashMap<String, String>> {
    let locale = default_locale?;
    if locale.is_empty()
        || locale.len() > 16
        || !locale.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let msg_path = within_root(dir, &format!("_locales/{locale}/messages.json"))?;
    let bytes = super::integrity::read_regular_file_bounded(&msg_path, MAX_MANIFEST_BYTES)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let Value::Object(map) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()? else {
        return None;
    };
    let mut out = HashMap::with_capacity(map.len().min(256));
    for (k, v) in map {
        if let Some(msg) = v.get("message").and_then(Value::as_str) {
            out.entry(k.to_ascii_lowercase()).or_insert_with(|| extension_label(msg));
        }
    }
    Some(out)
}

/// Resolves an optional `__MSG_<key>__` token against `messages`, sanitizing via [`extension_label`].
pub fn resolve_locale_message(raw: &str, messages: Option<&HashMap<String, String>>) -> String {
    if let Some(key) = raw.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__"))
        && let Some(msg) = messages.and_then(|m| m.get(&key.to_ascii_lowercase()))
    {
        return msg.clone();
    }
    extension_label(raw)
}

/// Resolves a `__MSG_key__` display name from `_locales/<default_locale>/messages.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn display_name(dir: &Path, manifest: &Manifest) -> String {
    if !manifest.name.starts_with("__MSG_") || !manifest.name.ends_with("__") {
        return extension_label(&manifest.name);
    }
    let messages = load_locale_messages(dir, manifest.default_locale.as_deref());
    resolve_locale_message(&manifest.name, messages.as_ref())
}

/// Sanitizes extension-supplied labels for browser-owned surfaces (single line, no bidi/control, <= 128 chars).
pub fn extension_label(text: &str) -> String {
    sanitize_label_capped(text, 128)
}

pub(crate) fn sanitize_label_capped(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in text.chars().take(max_chars.saturating_mul(2)) {
        if is_disallowed_ui_char(ch) {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.trim().chars().take(max_chars).collect()
}

pub(crate) fn is_disallowed_ui_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

pub fn extension_page_url(id: &str, file: &str) -> Option<String> {
    if !is_valid_ext_id(id) {
        return None;
    }
    let clean = file.trim_start_matches(['/', '\\']);
    if clean.is_empty()
        || clean.len() > 512
        || clean.contains("..")
        || clean.contains('\\')
        || clean.chars().any(|c| is_disallowed_ui_char(c) || c.is_whitespace())
    {
        return None;
    }
    Some(format!("chrome-extension://{id}/{clean}"))
}

/// Strictly parses a Chrome dotted-integer extension version (1–4 segments, ASCII digits only,
/// each `<= 9` digits, total length `<= 32`). Returns `None` on non-numeric or malformed input.
pub fn parse_version(s: &str) -> Option<[u32; 4]> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    let mut out = [0u32; 4];
    let mut count = 0usize;
    for part in trimmed.split('.') {
        if count >= 4 || part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out[count] = part.parse::<u32>().ok()?;
        count += 1;
    }
    (count >= 1).then_some(out)
}

/// Compares strict Chrome dotted numeric versions (`a.b.c.d`); returns `None` if either version
/// string is invalid (never silently coerces invalid segments to `0`).
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_version(a)?;
    let pb = parse_version(b)?;
    Some(pa.cmp(&pb))
}

/// Whether match pattern `granted` covers every URL covered by `requested` (`match-pattern.ts:43-54`).
/// Bounded on pattern length (`<= 256` bytes) to guarantee zero worst-case CPU DoS.
pub fn covers_pattern(granted: &str, requested: &str) -> bool {
    if granted.len() > MAX_ITEM_CHARS || requested.len() > MAX_ITEM_CHARS {
        return false;
    }
    let (Some(outer), Some(inner)) = (parse_pattern(granted), parse_pattern(requested)) else {
        return false;
    };
    inner.schemes.iter().all(|s| outer.schemes.contains(s))
        && host_covers(&outer.host, &inner.host)
        && port_covers(outer.port.as_deref(), inner.port.as_deref())
        && glob_match(&outer.path, &inner.path)
}

/// Chrome match-pattern matching restricted strictly to web (`http`/`https`) targets
/// (never matches `chrome-extension://` or `file://` URLs; `review-rd274.md` §6).
pub fn matches_host(patterns: &[String], input: &str) -> bool {
    let Some((scheme, rest)) = input.split_once("://") else {
        return false;
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https") {
        return false;
    }
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let (target_host, target_port) = if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((inner, trailing)) = after_open.split_once(']') else {
            return false;
        };
        let Ok(ip) = inner.parse::<std::net::Ipv6Addr>() else {
            return false;
        };
        let port = if trailing.is_empty() {
            None
        } else {
            let Some(p) = trailing.strip_prefix(':') else {
                return false;
            };
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            Some(p)
        };
        (format!("[{ip}]"), port)
    } else {
        if host_port.contains('[') || host_port.contains(']') {
            return false;
        }
        let (host, port) = match host_port.split_once(':') {
            Some((h, p)) => {
                if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
                (h, Some(p))
            }
            None => (host_port, None),
        };
        if host.is_empty() {
            return false;
        }
        (host.to_ascii_lowercase(), port)
    };
    let before_hash = tail.split('#').next().unwrap_or("");
    let path_no_hash = if before_hash.is_empty() {
        Cow::Borrowed("/")
    } else if before_hash.starts_with('/') {
        Cow::Borrowed(before_hash)
    } else {
        Cow::Owned(format!("/{before_hash}"))
    };

    patterns.iter().any(|pat| {
        if pat.len() > MAX_ITEM_CHARS {
            return false;
        }
        if pat == "<all_urls>" {
            return true;
        }
        let Some((p_scheme, p_rest)) = pat.split_once("://") else {
            return false;
        };
        if p_scheme != "*" && !p_scheme.eq_ignore_ascii_case(&scheme_lower) {
            return false;
        }
        let Some(slash) = p_rest.find('/') else {
            return false;
        };
        let Some((pat_host, pat_port)) = parse_pattern_authority(&p_rest[..slash]) else {
            return false;
        };
        host_covers(&pat_host, &target_host)
            && port_covers(pat_port.as_deref(), target_port)
            && glob_match(&p_rest[slash..], &path_no_hash)
    })
}

struct ParsedPattern {
    schemes: Vec<String>,
    host: String,
    port: Option<String>,
    path: String,
}

fn parse_pattern_authority(authority: &str) -> Option<(String, Option<String>)> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let (inner, trailing) = after_open.split_once(']')?;
        let ip = inner.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if trailing.is_empty() {
            None
        } else {
            let p = trailing.strip_prefix(':')?;
            if p != "*" && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
                return None;
            }
            Some(p.to_owned())
        };
        Some((format!("[{ip}]"), port))
    } else {
        match authority.split_once(':') {
            Some((h, p)) if p == "*" || (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) => {
                Some((h.to_ascii_lowercase(), Some(p.to_owned())))
            }
            Some(_) => None,
            None => Some((authority.to_ascii_lowercase(), None)),
        }
    }
}

fn parse_pattern(pattern: &str) -> Option<ParsedPattern> {
    if pattern == "<all_urls>" {
        return Some(ParsedPattern {
            schemes: ["http", "https", "ws", "wss", "file", "ftp"].iter().map(|s| (*s).to_owned()).collect(),
            host: "*".into(),
            port: None,
            path: "/*".into(),
        });
    }
    let (scheme, rest) = pattern.split_once("://")?;
    let schemes = if scheme == "*" {
        ["http", "https", "ws", "wss"].iter().map(|s| (*s).to_owned()).collect()
    } else if matches!(scheme, "http" | "https" | "ws" | "wss" | "file" | "ftp") {
        vec![scheme.to_owned()]
    } else {
        return None;
    };
    let slash = rest.find('/')?;
    let (host, port) = parse_pattern_authority(&rest[..slash])?;
    let path = rest[slash..].to_owned();
    Some(ParsedPattern { schemes, host, port, path })
}

fn port_covers(outer: Option<&str>, inner: Option<&str>) -> bool {
    match outer {
        None | Some("*") => true,
        Some(p) => inner == Some(p),
    }
}

fn host_covers(outer: &str, inner: &str) -> bool {
    if outer == "*" {
        return true;
    }
    if inner == "*" {
        return false;
    }
    if let Some(suffix) = outer.strip_prefix("*.") {
        let target = inner.strip_prefix("*.").unwrap_or(inner);
        return target == suffix || target.ends_with(&format!(".{suffix}"));
    }
    outer == inner
}

/// Linear-backtracking glob match (`*` matches any substring), bounded on length (`pattern <= 256`,
/// `text <= 4096`) with zero heap allocation.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.len() > MAX_ITEM_CHARS || text.len() > 4096 {
        return false;
    }
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn parse_externally_connectable(v: Option<&Value>) -> Option<Vec<String>> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Some(Vec::new());
    };
    let obj = v.as_object()?;
    let mut out = Vec::new();
    for m in checked_string_array(obj.get("matches"))? {
        if out.len() >= MAX_LIST_ITEMS {
            return None;
        }
        out.push(format!("match:{m}"));
    }
    for id in checked_string_array(obj.get("ids"))? {
        if out.len() >= MAX_LIST_ITEMS {
            return None;
        }
        out.push(format!("id:{id}"));
    }
    if obj.get("accepts_tls_channel_id").and_then(Value::as_bool) == Some(true) {
        if out.len() >= MAX_LIST_ITEMS {
            return None;
        }
        out.push("accepts_tls_channel_id".to_owned());
    }
    out.sort();
    out.dedup();
    Some(out)
}

fn parse_web_accessible_resources(v: Option<&Value>) -> Option<Vec<String>> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Some(Vec::new());
    };
    let arr = v.as_array()?;
    if arr.len() > MAX_LIST_ITEMS {
        return None;
    }
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            let clean = checked_item_str(s)?;
            if out.len() >= MAX_LIST_ITEMS {
                return None;
            }
            out.push(clean);
        } else {
            let obj = item.as_object()?;
            let resources = checked_string_array(obj.get("resources"))?;
            let matches = checked_string_array(obj.get("matches"))?;
            let ext_ids = checked_string_array(obj.get("extension_ids"))?;
            for r in resources {
                if matches.is_empty() && ext_ids.is_empty() {
                    if out.len() >= MAX_LIST_ITEMS {
                        return None;
                    }
                    out.push(r);
                } else {
                    for m in &matches {
                        if out.len() >= MAX_LIST_ITEMS {
                            return None;
                        }
                        out.push(format!("{r} @ {m}"));
                    }
                    for id in &ext_ids {
                        if out.len() >= MAX_LIST_ITEMS {
                            return None;
                        }
                        out.push(format!("{r} @ ext:{id}"));
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    Some(out)
}

/// Strictly validates a security-relevant manifest string array: NEVER silently truncates.
/// Returns `None` (refusing the package) if the field is not an array, exceeds `MAX_LIST_ITEMS`,
/// or contains any non-string, overlong (`> MAX_ITEM_CHARS`), empty, or control/bidi element.
pub fn checked_string_array(v: Option<&Value>) -> Option<Vec<String>> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Some(Vec::new());
    };
    let arr = v.as_array()?;
    if arr.len() > MAX_LIST_ITEMS {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?;
        out.push(checked_item_str(s)?);
    }
    Some(out)
}

fn checked_item_str(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ITEM_CHARS
        || trimmed.chars().any(is_disallowed_ui_char)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn string_map(v: Option<&Value>) -> HashMap<String, String> {
    let Some(obj) = v.and_then(Value::as_object) else {
        return HashMap::new();
    };
    obj.iter()
        .take(32)
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect()
}

fn parse_icon_spec(v: &Value) -> Option<IconSpec> {
    if let Some(s) = v.as_str() {
        return Some(IconSpec::Single(s.to_owned()));
    }
    let map = string_map(Some(v));
    (!map.is_empty()).then_some(IconSpec::Sized(map))
}
