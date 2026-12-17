//! Session exports saved to the Downloads folder.

use std::borrow::Cow;

use serde_json::Value;

/// `sessionExportFilename`: the title (or slug, or id) lowercased, runs of anything but
/// letters, digits, `_` and `-` as one `-`, trimmed of `-`, plus `.json`.
pub fn export_filename(info: &Value, id: &str) -> String {
    let name = ["title", "slug"].iter().filter_map(|k| info[*k].as_str()).find(|s| !s.is_empty()).unwrap_or(id);
    // ASCII titles skip the Unicode lowercase copy: `to_ascii_lowercase` per char is identical for
    // them, and a no-op on `to_lowercase`'s output otherwise.
    let lower = if name.is_ascii() { Cow::Borrowed(name) } else { Cow::Owned(name.to_lowercase()) };
    let mut clean = String::with_capacity(lower.len().min(250));
    let mut replacing = false;
    for c in lower.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            clean.push(c);
            replacing = false;
        } else if !replacing {
            clean.push('-');
            replacing = true;
        }
        if clean.len() == 250 { break; }
    }
    let clean = clean.trim_matches('-');
    [if clean.is_empty() { id } else { clean }, ".json"].concat()
}

static DOWNLOADS: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Where ordinary file downloads go, set once at startup. Session export uses a save dialog.
pub fn set_download_dir(dir: Option<std::path::PathBuf>) {
    DOWNLOADS.set(dir).ok();
}

/// Validates that `name` is a single safe filename with no directory separators, traversal,
/// drive letters, controls/bidi, or Windows reserved device stems.
fn safe_download_filename(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '\0', '<', '>', '"', '|', '?', '*'])
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| {
            let n = c as u32;
            c.is_control()
                || matches!(
                    n,
                    0x7f..=0x9f
                        | 0x061c
                        | 0x200b..=0x200f
                        | 0x202a..=0x202e
                        | 0x2060
                        | 0x2066..=0x2069
                        | 0xfeff
                )
        })
    {
        return Err("Refusing unsafe download filename".to_owned());
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM0" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "COM\u{00b9}" | "COM\u{00b2}" | "COM\u{00b3}"
            | "LPT0" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
            | "LPT\u{00b9}" | "LPT\u{00b2}" | "LPT\u{00b3}"
    ) {
        return Err("Refusing reserved device filename".to_owned());
    }
    Ok(name)
}

/// Writes `json` as `name` in the Downloads folder [`set_download_dir`] named; returns its path.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_download(name: &str, json: &str) -> Result<String, String> {
    let safe_name = safe_download_filename(name)?;
    let dir = DOWNLOADS.get().and_then(Option::as_deref).ok_or("No Downloads folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut comps = std::path::Path::new(safe_name).components();
    if !matches!((comps.next(), comps.next()), (Some(std::path::Component::Normal(_)), None)) {
        return Err("Refusing unsafe download filename".to_owned());
    }
    let path = dir.join(safe_name);
    std::fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

#[cfg(target_arch = "wasm32")]
mod web_revoke {
    use wasm_bindgen::prelude::wasm_bindgen;

    // Defer revocation so Safari/WebKit finishes initiating the download before the blob URL dies
    // (matches `crates/session-view/src/images/menu.rs`).
    #[wasm_bindgen(inline_js = "export function revokeObjectUrlLater(url) {\n  setTimeout(() => URL.revokeObjectURL(url), 60000);\n}\n")]
    extern "C" {
        #[wasm_bindgen(js_name = revokeObjectUrlLater)]
        pub fn revoke_object_url_later(url: &str);
    }
}

/// [`save_download`] in a browser: the page downloads it, where the browser puts downloads.
#[cfg(target_arch = "wasm32")]
pub fn save_download(name: &str, json: &str) -> Result<String, String> {
    let safe_name = safe_download_filename(name)?;
    use wasm_bindgen::JsCast;
    let failed = |_| "The browser refused the download".to_owned();
    let parts = js_sys::Array::of1(&json.into());
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("application/json");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options).map_err(failed)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(failed)?;
    let link_res = web_sys::window()
        .and_then(|w| w.document())
        .ok_or_else(|| "No page".to_owned())
        .and_then(|doc| doc.create_element("a").map_err(failed));
    let link: web_sys::HtmlAnchorElement = match link_res {
        Ok(el) => el.unchecked_into(),
        Err(e) => {
            web_sys::Url::revoke_object_url(&url).ok();
            return Err(e);
        }
    };
    link.set_href(&url);
    link.set_download(safe_name);
    link.click();
    web_revoke::revoke_object_url_later(&url);
    Ok(safe_name.to_owned())
}
