//! Global-context extension file-access lockdown, path-ID hashing, native messaging lockdown,
//! and `DefaultRequestContextHandler`.

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Frame, ImplDictionaryValue, ImplListValue, ImplPreferenceManager,
    ImplRequestContextHandler, ImplValue, Request, RequestContext, RequestContextHandler,
    ResourceRequestHandler, Value as CefValue, WrapRequestContextHandler, sys,
    wrap_request_context_handler,
};

use super::isolated::UrlFilterResourceHandler;
use super::prefs::set_optional_bool_pref;

fn is_blocked_file_url(url: &str) -> bool {
    let mut cur = url.trim();
    loop {
        if cur.len() >= 5 && cur.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
            cur = cur[5..].trim();
        } else if cur.len() >= 11 && cur.as_bytes()[..11].eq_ignore_ascii_case(b"filesystem:") {
            cur = cur[11..].trim();
        } else {
            break;
        }
    }
    browser_policy::is_file_scheme(cur)
}

fn allow_non_file_url(url: &str) -> bool {
    !is_blocked_file_url(url)
}

fn write_global_pref(ctx: &RequestContext, name: &str, fill: impl FnOnce(&mut CefValue) -> bool) -> bool {
    let key = CefString::from(name);
    if ctx.has_preference(Some(&key)) == 0 || ctx.can_set_preference(Some(&key)) == 0 {
        return false;
    }
    let Some(mut val) = cef::value_create() else { return false };
    if !fill(&mut val) {
        return false;
    }
    let mut err = CefString::from(" ");
    ctx.set_preference(Some(&key), Some(&mut val), Some(&mut err)) != 0
}

/// Returns the normalized absolute path matching Chromium's `base::MakeAbsoluteFilePath`
/// (`\\?\` stripped and uppercase drive letter on Windows, canonical UTF-8 on Unix) so both
/// `Extensions.loadUnpacked` and `generate_id_for_path` see the exact same path.
pub fn canonical_extension_load_path(dir: &std::path::Path) -> Option<String> {
    let canon = std::fs::canonicalize(dir).ok()?;
    #[cfg(windows)]
    {
        let mut s = canon.to_string_lossy().into_owned();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            s = format!(r"\\{rest}");
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_owned();
        }
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_lowercase() {
            let mut chars: Vec<char> = s.chars().collect();
            chars[0] = chars[0].to_ascii_uppercase();
            s = chars.into_iter().collect();
        }
        Some(s)
    }
    #[cfg(not(windows))]
    {
        let mut s = canon.to_str()?.to_owned();
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        Some(s)
    }
}

/// Computes Chromium's `crx_file::id_util::GenerateIdForPath(path)` directly from a normalized
/// path string produced by [`canonical_extension_load_path`] (SHA-256 of UTF-16LE `wchar_t` code
/// units on Windows or UTF-8 bytes on POSIX, first 16 bytes nibble-encoded as `'a'..='p'`).
pub fn generate_id_for_normalized_path(norm: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let bytes: Vec<u8> = {
        #[cfg(windows)]
        {
            norm.encode_utf16().flat_map(u16::to_le_bytes).collect()
        }
        #[cfg(not(windows))]
        {
            norm.as_bytes().to_vec()
        }
    };
    let digest = Sha256::digest(&bytes);
    let mut id = String::with_capacity(32);
    for &b in &digest[..16] {
        id.push((b'a' + (b >> 4)) as char);
        id.push((b'a' + (b & 0x0f)) as char);
    }
    id
}

/// Disables `file://` scheme access in Chromium's `ExtensionPrefs`
/// (`extensions.settings.<id>.newAllowFileAccess = false`) under BOTH the path-derived ID
/// (`GenerateIdForPath` computed directly from the single `normalized_path` string passed to
/// `Extensions.loadUnpacked`, eliminating double-canonicalization races) AND the key-derived
/// `ext_id`. Returns `true` only when the preference write succeeds (`review-rd274.md` Round-3 §1).
pub fn disallow_extension_file_access(ext_id: &str, normalized_path: &str) -> bool {
    if normalized_path.is_empty() {
        return false;
    }
    let path_id = generate_id_for_normalized_path(normalized_path);
    let Some(ctx) = cef::request_context_get_global_context() else { return false };
    let key = CefString::from("extensions.settings");
    if ctx.has_preference(Some(&key)) == 0 || ctx.can_set_preference(Some(&key)) == 0 {
        return false;
    }
    // Keep the preference value bound while reading it: a dictionary got from `Value::dictionary`
    // points into its parent, and on CEF 158 it reads as empty once that parent is dropped.
    // An unreadable existing dictionary fails closed rather than being replaced by an empty one.
    let settings = ctx.preference(Some(&key));
    let root_dict = match settings.as_ref().and_then(|v| v.dictionary()) {
        Some(existing) => existing.copy(0),
        None => cef::dictionary_value_create(),
    };
    let Some(mut root_dict) = root_dict else { return false };
    let mut target_ids = vec![path_id];
    if !target_ids.iter().any(|id| id == ext_id) {
        target_ids.push(ext_id.to_owned());
    }
    for tid in &target_ids {
        let ext_key = CefString::from(tid.as_str());
        let Some(mut ext_dict) = root_dict
            .dictionary(Some(&ext_key))
            .and_then(|d| d.copy(0))
            .or_else(cef::dictionary_value_create)
        else {
            return false;
        };
        ext_dict.set_bool(Some(&CefString::from("newAllowFileAccess")), 0);
        root_dict.set_dictionary(Some(&ext_key), Some(&mut ext_dict));
    }
    write_global_pref(&ctx, "extensions.settings", |val| {
        val.set_dictionary(Some(&mut root_dict));
        true
    })
}

/// Defense-in-depth browser-process lockdown of Chromium native messaging preferences on the
/// global `CefRequestContext` (`native_messaging.blocklist = ["*"]`, empty allowlist, user-level
/// hosts disabled). Runs alongside C++ `PermissionsData` stripping of `nativeMessaging`.
pub fn lockdown_global_native_messaging() {
    let Some(ctx) = cef::request_context_get_global_context() else { return };
    for (name, items) in [("native_messaging.blocklist", &["*"][..]), ("native_messaging.allowlist", &[][..])] {
        let _ = write_global_pref(&ctx, name, |val| {
            let Some(mut list) = cef::list_value_create() else { return false };
            for (i, item) in items.iter().enumerate() {
                list.set_string(i, Some(&CefString::from(*item)));
            }
            val.set_list(Some(&mut list));
            true
        });
    }
    let _ = set_optional_bool_pref(&ctx, "native_messaging.user_level_hosts", false);
}

/// Post-load fail-closed verification (`review-rd274.md` Round-3 §1a + deny-by-default lockdown):
/// reads back Chromium's persisted `extensions.settings.<loaded_id>` after `Extensions.loadUnpacked`
/// succeeds and requires ALL THREE:
/// 1. `creation_flags` is present AND bit `1 << 2` (`0x4`, `Extension::ALLOW_FILE_ACCESS`) is `0`,
/// 2. `newAllowFileAccess` is present AND `false`,
/// 3. DENY BY DEFAULT: every entry in BOTH `active_permissions.api` and `granted_permissions.api`
///    is strictly on [`crate::extensions::manifest::ALLOWED_CHROMIUM_PERMS`].
///
/// Catches any path-normalization drift or manifest-stripping failure immediately so the caller
/// uninstalls the extension before a single line of SW JS runs.
pub fn verify_extension_file_access_disabled(loaded_id: &str) -> bool {
    const EXTENSION_ALLOW_FILE_ACCESS: i32 = 1 << 2;
    let Some(ctx) = cef::request_context_get_global_context() else { return false };
    let key = CefString::from("extensions.settings");
    // Each parent stays bound while its children are read (see `disallow_extension_file_access`).
    let Some(settings) = ctx.preference(Some(&key)) else { return false };
    let Some(root_dict) = settings.dictionary() else { return false };
    let Some(ext_dict) = root_dict.dictionary(Some(&CefString::from(loaded_id))) else { return false };
    let flags_key = CefString::from("creation_flags");
    if ext_dict.has_key(Some(&flags_key)) == 0
        || *ext_dict.get_type(Some(&flags_key)).as_ref() != sys::cef_value_type_t::VTYPE_INT
        || (ext_dict.int(Some(&flags_key)) & EXTENSION_ALLOW_FILE_ACCESS) != 0
    {
        return false;
    }
    let allow_key = CefString::from("newAllowFileAccess");
    if ext_dict.has_key(Some(&allow_key)) == 0
        || *ext_dict.get_type(Some(&allow_key)).as_ref() != sys::cef_value_type_t::VTYPE_BOOL
        || ext_dict.bool(Some(&allow_key)) != 0
    {
        return false;
    }
    // Fail closed (deny-by-default) if Chromium's own C++ ExtensionPrefs granted ANY native API
    // permission outside our exact `ALLOWED_CHROMIUM_PERMS` allow-list OR any `manifest_permissions`
    // (READER-7 C-S1: e.g. `chrome_settings_overrides`, `automation`, `sockets`).
    for perm_bucket in ["active_permissions", "granted_permissions"] {
        let Some(bucket) = ext_dict.dictionary(Some(&CefString::from(perm_bucket))) else { continue };
        if let Some(api_list) = bucket.list(Some(&CefString::from("api"))) {
            for i in 0..api_list.size() {
                let api_name = CefString::from(&api_list.string(i)).to_string();
                if !crate::extensions::manifest::is_allowed_chromium_perm(&api_name) {
                    return false;
                }
            }
        }
        if bucket.list(Some(&CefString::from("manifest_permissions"))).is_some_and(|l| l.size() > 0) {
            return false;
        }
    }
    true
}

wrap_request_context_handler! {
    // Attached to CEF's default/global `CefRequestContext` via
    // `BrowserProcessHandler::default_request_context_handler`: cancels every `file://` fetch
    // and redirect from extension service workers, offscreen documents, and extension-origin
    // initiators (`review-rd274.md` §2).
    pub struct DefaultRequestContextHandler;

    impl RequestContextHandler {
        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let initiator = request_initiator.map(CefString::to_string).unwrap_or_default();
            if browser.is_none() || browser_policy::extension_origin(&initiator) {
                return Some(UrlFilterResourceHandler::new(allow_non_file_url, allow_non_file_url));
            }
            None
        }
    }
}
