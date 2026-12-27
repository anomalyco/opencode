use std::collections::HashSet;

use crate::manifest::{DISALLOWED_REQUIRED_PERMS, Manifest};
use crate::{
    CompatibilityLevel, ExtensionAccess, ExtensionCompatibility, ExtensionFeature, UnsupportedCause,
};

/// Permissions supported natively in CEF 156 or via our extension host shim (`compatibility.ts:14-33`
/// minus `management`, `proxy`, `declarativeNetRequestFeedback`, and MV3 `webRequest*`, which are
/// stripped in C++ so extensions can never observe `Default` agent tabs or bypass Rune guards).
const SUPPORTED_PERMS: &[&str] = &[
    "activeTab",
    "alarms",
    "background",
    "clipboardRead",
    "clipboardWrite",
    "contextMenus",
    "cookies",
    "declarativeNetRequest",
    "declarativeNetRequestWithHostAccess",
    "idle",
    "notifications",
    "offscreen",
    "power",
    "scripting",
    "storage",
    "system.display",
    "tabs",
    "unlimitedStorage",
    "webNavigation",
];

const STARTUP_FATAL_PERMS: &[&str] = &[
    "readingList",
    "tabGroups",
    "gcm",
    "declarativeContent",
    "debugger",
    "ttsEngine",
];

const FEATURE_ORDER: &[ExtensionFeature] = &[
    ExtensionFeature::Native,
    ExtensionFeature::PageSync,
    ExtensionFeature::Shortcuts,
    ExtensionFeature::SidePanel,
    ExtensionFeature::Devtools,
    ExtensionFeature::Signin,
    ExtensionFeature::Network,
    ExtensionFeature::BrowserData,
    ExtensionFeature::Management,
    ExtensionFeature::Settings,
    ExtensionFeature::AddressBar,
    ExtensionFeature::NewTab,
    ExtensionFeature::Access,
    ExtensionFeature::UserScripts,
    ExtensionFeature::Other,
];

/// Classifies extension compatibility for Rune Desktop's Chromium 156 engine (`compatibility.ts:93-120`).
pub fn extension_compatibility(manifest: &Manifest) -> ExtensionCompatibility {
    let mut declared = HashSet::new();
    for perm in manifest.permissions.iter().chain(manifest.optional_permissions.iter()) {
        if let Some(feat) = permission_feature(perm) {
            declared.insert(feat);
        }
    }
    if manifest.has_commands { declared.insert(ExtensionFeature::Shortcuts); }
    if manifest.has_devtools_page { declared.insert(ExtensionFeature::Devtools); }
    if manifest.has_side_panel { declared.insert(ExtensionFeature::SidePanel); }
    if manifest.has_omnibox { declared.insert(ExtensionFeature::AddressBar); }
    if manifest.has_oauth2 { declared.insert(ExtensionFeature::Signin); }
    if manifest.has_url_overrides { declared.insert(ExtensionFeature::NewTab); }
    if manifest.has_settings_overrides { declared.insert(ExtensionFeature::Settings); }
    if !manifest.optional_permissions.is_empty() || !manifest.optional_host_permissions.is_empty() {
        declared.insert(ExtensionFeature::Access);
    }

    let missing: Vec<ExtensionFeature> = FEATURE_ORDER
        .iter()
        .copied()
        .filter(|f| declared.contains(f))
        .collect();

    if manifest.manifest_version != 3 {
        return ExtensionCompatibility {
            level: CompatibilityLevel::Unsupported,
            cause: Some(UnsupportedCause::ManifestV2),
            missing,
        };
    }
    if manifest
        .permissions
        .iter()
        .any(|p| DISALLOWED_REQUIRED_PERMS.contains(&p.as_str()))
    {
        return ExtensionCompatibility {
            level: CompatibilityLevel::Unsupported,
            cause: Some(UnsupportedCause::DisallowedPermission),
            missing,
        };
    }
    if manifest.has_background && manifest.permissions.iter().any(|p| STARTUP_FATAL_PERMS.contains(&p.as_str())) {
        return ExtensionCompatibility {
            level: CompatibilityLevel::Unsupported,
            cause: Some(UnsupportedCause::Startup),
            missing,
        };
    }
    let level = if missing.is_empty() {
        CompatibilityLevel::Supported
    } else {
        CompatibilityLevel::Partial
    };
    ExtensionCompatibility { level, cause: None, missing }
}

fn permission_feature(perm: &str) -> Option<ExtensionFeature> {
    if SUPPORTED_PERMS.contains(&perm) || perm == "<all_urls>" || perm.contains("://") {
        return None;
    }
    Some(match perm {
        "webRequest" | "webRequestBlocking" | "webRequestAuthProvider" | "proxy" => ExtensionFeature::Network,
        "nativeMessaging" => ExtensionFeature::Native,
        "identity" | "identity.email" => ExtensionFeature::Signin,
        "sidePanel" => ExtensionFeature::SidePanel,
        "history"
        | "bookmarks"
        | "sessions"
        | "topSites"
        | "readingList"
        | "tabGroups"
        | "favicon"
        | "downloads"
        | "downloads.open"
        | "downloads.ui"
        | "downloads.shelf" => ExtensionFeature::BrowserData,
        "management" => ExtensionFeature::Management,
        "privacy" | "fontSettings" | "contentSettings" | "browsingData" => ExtensionFeature::Settings,
        "userScripts" => ExtensionFeature::UserScripts,
        _ => ExtensionFeature::Other,
    })
}

/// Deduplicated, breadth-sorted host patterns from `host_permissions`, `permissions`, and
/// `content_scripts[].matches` (`compatibility.ts:130-142`).
pub fn review_hosts(manifest: &Manifest) -> Vec<String> {
    let mut set = HashSet::new();
    for item in manifest
        .host_permissions
        .iter()
        .chain(manifest.permissions.iter())
        .chain(manifest.content_script_matches.iter())
    {
        if item == "<all_urls>" || item.contains("://") {
            set.insert(item.clone());
        }
    }
    let mut list: Vec<String> = set.into_iter().collect();
    list.sort_unstable_by(|a, b| host_breadth(a).cmp(&host_breadth(b)).then_with(|| a.cmp(b)));
    list
}

fn host_breadth(pattern: &str) -> u8 {
    if is_all_sites_pattern(pattern) {
        0
    } else if pattern.contains("://*.") {
        1
    } else {
        2
    }
}

/// Matches `<all_urls>`, `*://*/*`, `https://*/*`, AND port-wildcard equivalents like
/// `https://*:*/*` and `*://*:443/*`.
pub fn is_all_sites_pattern(pattern: &str) -> bool {
    if pattern == "<all_urls>" {
        return true;
    }
    let Some((_, rest)) = pattern.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = match authority.split_once(':') {
        Some((h, port)) if port == "*" || (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())) => h,
        Some(_) => return false,
        None => authority,
    };
    host == "*"
}

/// High-level access badges for the extension list & review dialog (`compatibility.ts:144-161`).
pub fn extension_access(manifest: &Manifest) -> Vec<ExtensionAccess> {
    let sites = review_hosts(manifest);
    let has_perm = |names: &[&str]| manifest.permissions.iter().any(|p| names.contains(&p.as_str()));
    let mut out = Vec::new();
    if sites.iter().any(|p| is_all_sites_pattern(p)) {
        out.push(ExtensionAccess::AllSites);
    } else if !sites.is_empty() || has_perm(&["scripting"]) {
        out.push(ExtensionAccess::SomeSites);
    }
    for (perms, badge) in [
        (&["cookies"][..], ExtensionAccess::Cookies),
        (&["proxy"], ExtensionAccess::Proxy),
        (
            &["declarativeNetRequest", "declarativeNetRequestWithHostAccess", "declarativeNetRequestFeedback", "webRequest", "webRequestBlocking"],
            ExtensionAccess::BlockRequests,
        ),
        (&["tabs", "webNavigation", "history"], ExtensionAccess::Activity),
        (&["clipboardRead", "clipboardWrite"], ExtensionAccess::Clipboard),
    ] {
        if has_perm(perms) {
            out.push(badge);
        }
    }
    if !manifest.externally_connectable.is_empty() {
        out.push(ExtensionAccess::ExternalConnect);
    }
    if !manifest.web_accessible_resources.is_empty() {
        out.push(ExtensionAccess::WebAccessible);
    }
    out
}
