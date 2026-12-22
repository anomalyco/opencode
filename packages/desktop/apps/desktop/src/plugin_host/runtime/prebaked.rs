//! Hash-verified pre-baked English dormant contribution records for native embedded built-in
//! plugins (mirroring `psbc_web::seed_prebaked` on `wasm32`).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;

use opencode_plugin_runtime::dormant::{Record, parse_records};
use opencode_plugin_spec::Channel;
use serde_json::Value;

/// Pre-baked English `dormant::Record`s (`dormant::VERSION == 4`) for all 18 bundled desktop
/// plugins (including `browser`, whose cross-platform `local`/`dev` engine-enabled base record is
/// patched in [`apply_browser_patches`] and `apply_platform_binds`). Entries are accepted only
/// when `locale == "en"` and `record.hash` matches `sources::embedded_hash(id)`; stale entries
/// fall back to recording once in deferred boot automatically.
#[cfg(debug_assertions)]
const PREBAKED_EN: &str = include_str!("prebaked_en.json");

#[cfg(not(debug_assertions))]
opencode_kit::pack_raw_deflate!(packed, include_str!("prebaked_en.json").as_bytes());

#[cfg(debug_assertions)]
fn load_records() -> BTreeMap<String, Record> {
    parse_records(PREBAKED_EN)
}

#[cfg(not(debug_assertions))]
#[cold]
#[inline(never)]
fn load_records() -> BTreeMap<String, Record> {
    opencode_kit::json::decompress_raw_utf8_exact(&packed::DATA, packed::RAW_LEN)
        .map_or_else(BTreeMap::new, |raw| parse_records(&raw))
}

/// Seeds missing or stale bundled plugin entries from `prebaked_en.json` when the active UI locale
/// is English, the built-in resolves to `Origin::Embedded` (skipping repo-folder built-ins in debug
/// builds so their SHA-256 records stay intact, and skipping `microsoft-office` without the
/// `office` feature), and each entry's hash matches the compiled build's `HASHES` table. Returns
/// `found` without inflating or parsing `prebaked_en.json` when every eligible embedded built-in
/// already matches. Leaves `found` `None` if no stored records existed and nothing matched.
pub(super) fn seed(mut found: Option<BTreeMap<String, Record>>) -> Option<BTreeMap<String, Record>> {
    if opencode_i18n::locale().id() != "en" || found.as_ref().is_some_and(all_current) {
        return found;
    }
    let prebaked = load_records();
    if prebaked.is_empty() {
        return found;
    }
    #[cfg(debug_assertions)]
    let repo_ids = super::sources::repo_builtin_ids();
    for (id, mut rec) in prebaked {
        #[cfg(not(feature = "office"))]
        if id == "microsoft-office" {
            continue;
        }
        #[cfg(debug_assertions)]
        if repo_ids.contains(id.as_str()) {
            continue;
        }
        let Some(embedded) = super::sources::embedded_hash(&id) else {
            continue;
        };
        if rec.locale != "en" || embedded != rec.hash.as_str() {
            continue;
        }
        let is_browser = id == "browser";
        let engine_configured =
            !is_browser || (super::sources_host::env().browser_engine_configured)();
        // Mirror `sources::files_hash`, which appends `:no-engine` for `browser` when no engine
        // source, trust rule, or dev override is configured for this build.
        let expected_hash: Cow<'static, str> = if engine_configured {
            Cow::Borrowed(embedded)
        } else {
            Cow::Owned(format!("{embedded}:no-engine"))
        };
        let needs_seed = found
            .as_ref()
            .and_then(|map| map.get(&id))
            .is_none_or(|cur| cur.hash.as_str() != expected_hash.as_ref() || cur.locale != "en");
        if needs_seed {
            if is_browser {
                let Some(patched) = apply_browser_patches(rec, engine_configured) else {
                    continue;
                };
                rec = patched;
            }
            if let Cow::Owned(hash) = expected_hash {
                rec.hash = hash;
            }
            #[cfg(target_os = "macos")]
            let rec = apply_platform_binds(&id, rec);
            found.get_or_insert_default().insert(id, rec);
        }
    }
    found
}

/// Returns `true` when `map` already holds a matching English record for every eligible embedded
/// built-in, letting warm launches skip parsing `prebaked_en.json` with zero heap allocations.
fn all_current(map: &BTreeMap<String, Record>) -> bool {
    super::sources::builtin_ids().all(|id| {
        #[cfg(not(feature = "office"))]
        if id == "microsoft-office" {
            return true;
        }
        let Some(embedded) = super::sources::embedded_hash(id) else {
            return true;
        };
        let Some(cur) = map.get(id) else {
            return false;
        };
        if cur.locale != "en" {
            return false;
        }
        let engine_configured =
            id != "browser" || (super::sources_host::env().browser_engine_configured)();
        if engine_configured {
            cur.hash.as_str() == embedded
        } else {
            cur.hash.strip_suffix(":no-engine") == Some(embedded)
        }
    })
}

/// Applies deterministic setup-time host patches (`App.Channel` and initial browser engine /
/// extension availability) over `browser`'s `local`/`dev` engine-enabled base record in
/// `prebaked_en.json`. Returns `None` when `plugin.browser/preferences` enables `remoteSignIns` (or
/// is unreadable) or when extensions are available and `plugin.browser/extensions` is non-empty
/// (or unreadable), so deferred setup still runs `Browser.SetShareSignIns(true)` /
/// `Browser.ExtSync(..., false)` before the browser engine connects or opens a remote tab.
fn apply_browser_patches(mut rec: Record, engine_configured: bool) -> Option<Record> {
    if has_remote_sign_ins_enabled() {
        return None;
    }
    // Mirrors `App::browser_unsupported` (`surfaces/browser/mod.rs`) before `fetch_in_background`
    // runs: an engine-less build still uses the mock browser in headless runs unless live testing
    // is requested (`BrowserHost::socket_override` is always `None` at launch).
    let mock_browser = crate::headless()
        && std::env::var_os("OPENCODE_BROWSER_LIVE_TEST").as_deref() != Some(OsStr::new("1"));
    let available = engine_configured || mock_browser;
    // Mirrors `Browser.ExtAvailable` -> `extensions::manager()` without creating directories or
    // touching disk during startup seeding.
    let extensions_available = available
        && (crate::attended() || crate::dirs::rooted())
        && crate::dirs::data().is_some();
    if extensions_available && has_stored_browser_extensions() {
        return None;
    }
    let device_enabled = matches!(
        super::super::services::app::channel(),
        Channel::Local | Channel::Dev
    );
    if !device_enabled
        && let Some(commands) = rec.window.get_mut("commands")
    {
        commands.retain(|entry| entry.key != "browser.toggleToolbar");
    }
    if !available {
        rec.window.remove("mcp_tools");
    }
    if !extensions_available
        && let Some(pages) = rec.window.get_mut("settings_pages")
    {
        for entry in pages {
            if entry.key == "browser.browser"
                && let Some(entries) = entry.spec.get_mut("entries").and_then(Value::as_array_mut)
            {
                entries.retain(|item| match item.get("id").and_then(Value::as_str) {
                    Some("settings-browser-import" | "settings-browser-remote") => available,
                    Some("settings-browser-extensions") => extensions_available,
                    _ => true,
                });
            }
        }
    }
    Some(rec)
}

/// Whether the already-loaded `plugin.browser` boot namespace holds a non-empty (or unreadable)
/// `extensions` list, matching `storedExtensions()` in `plugins/browser/init.js` with zero disk
/// or SQLite I/O (`plugin.browser` is carried whole in `opencode_storage::BOOT_NAMESPACES`).
fn has_stored_browser_extensions() -> bool {
    let Some(raw) = crate::storage::text("plugin.browser", "extensions") else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed == "[]" {
        return false;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(items)) => !items.is_empty(),
        Ok(_) => false,
        Err(_) => true,
    }
}

/// Whether the already-loaded `plugin.browser` boot namespace enables `remoteSignIns` (or holds
/// an unreadable `preferences` payload), matching `normalizePreferences` (`raw.remoteSignIns
/// === true`, default `false`) in `plugins/browser/init.js` with zero disk or SQLite I/O.
fn has_remote_sign_ins_enabled() -> bool {
    let Some(raw) = crate::storage::text("plugin.browser", "preferences") else {
        return false;
    };
    match serde_json::from_str::<Value>(raw.trim()) {
        Ok(val) => val.get("remoteSignIns").and_then(Value::as_bool) == Some(true),
        Err(_) => true,
    }
}

/// Applies macOS-specific default keybinds (`App.Platform === "macos"` in
/// `plugins/browser/init.js`, `plugins/file/init.js`, and `plugins/review/init.js`) over the
/// cross-platform base entries in `prebaked_en.json`.
#[cfg(target_os = "macos")]
fn apply_platform_binds(id: &str, mut rec: Record) -> Record {
    let overrides: &[(&str, &str)] = match id {
        "browser" => &[
            ("browser.open", "ctrl+mod+b"),
            ("browser.hardReload", "mod+alt+r"),
            ("browser.find.next", "mod+g"),
            ("browser.find.previous", "mod+shift+g"),
        ],
        "file" => &[("file.browse", "ctrl+mod+p")],
        "review" => &[("review.open", "ctrl+mod+r")],
        _ => return rec,
    };
    if let Some(commands) = rec.window.get_mut("commands") {
        for entry in commands {
            if let Some(&(_, bind)) = overrides.iter().find(|&&(key, _)| entry.key == key)
                && let Some(obj) = entry.spec.as_object_mut()
            {
                obj.insert("bind".to_owned(), Value::String(bind.to_owned()));
            }
        }
    }
    rec
}
