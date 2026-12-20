//! In-memory plugin source construction and server-scoped storage keys for web and remote
//! `Tier::Package` plugins (no `std::fs` dependency; compiled on both native and `wasm32`).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use super::{
    Found, MAX_PLUGIN_FILES, MAX_PLUGIN_FILE_BYTES, MAX_PLUGIN_TOTAL_BYTES, Origin, Tier, kept,
    parse, placeholder,
};

/// Storage key for a plugin's persisted trust and disable record. Local plugins keep their bare
/// `id` for backwards compatibility; remote server plugins are isolated per server key
/// (`srv:<key>/<id>`, which cannot collide with manifest IDs since those only allow `[a-z0-9-]`).
pub fn record_key<'a>(id: &'a str, server: Option<&str>) -> Cow<'a, str> {
    match server.filter(|s| !s.is_empty()) {
        Some(srv) => Cow::Owned(format!("srv:{srv}/{id}")),
        None => Cow::Borrowed(id),
    }
}

/// Colon- and keyring-safe plugin owner for `Secrets`, `Store`/`MemoryStore`, and data dirs (`[A-Za-z0-9._-]`, <= 128 bytes).
/// Local plugins keep bare `id`; remote plugins get `srv_<32-hex-sha256>_<id>`, which cannot
/// collide with manifest IDs since those exclude `_` and are <= 64 bytes.
pub fn secret_owner<'a>(id: &'a str, server: Option<&str>) -> Cow<'a, str> {
    match server.filter(|s| !s.is_empty()) {
        Some(srv) => {
            let mut h = rune_sha::Sha256::new();
            h.update(srv.as_bytes());
            let mut out = String::with_capacity(5 + 32 + id.len());
            out.push_str("srv_");
            for b in &h.finalize()[..16] {
                use std::fmt::Write as _;
                let _ = write!(out, "{b:02x}");
            }
            out.push('_');
            out.push_str(id);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(id),
    }
}

/// Builds a [`Found`] descriptor from pre-fetched UTF-8 `files` (for web and remote servers),
/// applying the same `kept` filter, path safety checks, and size caps as [`super::read`].
pub fn from_files(
    tier: Tier,
    dir: PathBuf,
    files: Vec<(String, String)>,
    fallback_id: &str,
) -> Found {
    let mut kept_files = Vec::new();
    let mut total_bytes = 0u64;
    for (rel, text) in files {
        let bad_path = rel.is_empty()
            || rel.starts_with(['/', '\\'])
            || rel.contains(['\\', '\0'])
            || rel.split('/').any(|s| s.is_empty() || s == "." || s == "..");
        if bad_path {
            return invalid(fallback_id, dir, tier, format!("invalid plugin file path: {rel:?}"));
        }
        if !kept(&rel) {
            continue;
        }
        if kept_files.len() >= MAX_PLUGIN_FILES {
            return invalid(fallback_id, dir, tier, format!("plugin folder exceeds {MAX_PLUGIN_FILES} file limit"));
        }
        let len = text.len() as u64;
        if len > MAX_PLUGIN_FILE_BYTES {
            return invalid(fallback_id, dir, tier, format!("plugin file exceeds {} MiB limit", MAX_PLUGIN_FILE_BYTES / (1024 * 1024)));
        }
        total_bytes = total_bytes.saturating_add(len);
        if total_bytes > MAX_PLUGIN_TOTAL_BYTES {
            return invalid(fallback_id, dir, tier, format!("plugin folder exceeds {} MiB total size limit", MAX_PLUGIN_TOTAL_BYTES / (1024 * 1024)));
        }
        kept_files.push((rel, text));
    }
    kept_files.sort_unstable();
    let src = kept_files.iter().find(|(p, _)| p == "plugin.toml").map(|(_, t)| t.clone());
    let origin = Origin::Dir { dir, files: kept_files.into() };
    let Some(src) = src else {
        return Found { manifest: placeholder(fallback_id), origin, tier, error: Some("plugin.toml is missing in ./gui-experimental directory".to_owned()), hash: None, options: None, provenance: None, server: None };
    };
    match parse(&src) {
        Ok(manifest) => Found { manifest, origin, tier, error: None, hash: None, options: None, provenance: None, server: None },
        Err(e) => Found { manifest: placeholder(fallback_id), origin, tier, error: Some(format!("plugin.toml: {e}")), hash: None, options: None, provenance: None, server: None },
    }
}

fn invalid(fallback_id: &str, dir: PathBuf, tier: Tier, error: String) -> Found {
    Found { manifest: placeholder(fallback_id), origin: Origin::Dir { dir, files: Arc::from([]) }, tier, error: Some(error), hash: None, options: None, provenance: None, server: None }
}