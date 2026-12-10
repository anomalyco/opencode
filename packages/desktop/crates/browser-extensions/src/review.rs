//! Permissions review summarizer, registrable-site grouping, strict downgrade detection, and the
//! explicit install/review state machine (`enum InstallState` + `step`).
//!
//! Mirrors `packages/gui-plugins/src/browser/profile/review.ts` and `profile/index.ts:308-414`,
//! with stricter guarantees:
//! - Surfaces `proxy`, `declarativeNetRequest*`, `management`, `externally_connectable`, and
//!   `web_accessible_resources` in grants and update deltas.
//! - Preserves `*.` wildcards on two-label and three-label public/private suffixes (`*.co.uk`,
//!   `*.github.io`, `*.s3.amazonaws.com`), and restricts `sites` to sanitized ASCII hostnames `<= 64`
//!   chars.
//! - `InstallState` prevents preempting `Swapping`, tags `Staging` with a monotonic generation so
//!   late results from cancelled installs cannot hijack a newer review, enforces constant-time
//!   single-use tokens with a 10-minute TTL (`REVIEW_TTL_MS`), and only lets `SwapSucceeded` /
//!   `SwapFailed` transition out of `Swapping`.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::PathBuf;

use crate::manifest::{
    DISALLOWED_REQUIRED_PERMS, Manifest, compare_versions, constant_time_eq, covers_pattern,
};
use crate::{
    CompatibilityLevel, ExtensionAccess, ExtensionCompatibility, ExtensionFeature,
    ExtensionSource, InstallFailure, InstallReview, ReviewedGrants, StoredExtension,
    UnsupportedCause,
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
    list.sort_by(|a, b| host_breadth(a).cmp(&host_breadth(b)).then_with(|| a.cmp(b)));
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
    let all = sites.iter().any(|p| is_all_sites_pattern(p));
    let mut out = Vec::new();
    if all {
        out.push(ExtensionAccess::AllSites);
    } else if !sites.is_empty() || manifest.permissions.iter().any(|p| p == "scripting") {
        out.push(ExtensionAccess::SomeSites);
    }
    if manifest.permissions.iter().any(|p| p == "cookies") {
        out.push(ExtensionAccess::Cookies);
    }
    if manifest.permissions.iter().any(|p| p == "proxy") {
        out.push(ExtensionAccess::Proxy);
    }
    if manifest.permissions.iter().any(|p| {
        matches!(
            p.as_str(),
            "declarativeNetRequest"
                | "declarativeNetRequestWithHostAccess"
                | "declarativeNetRequestFeedback"
                | "webRequest"
                | "webRequestBlocking"
        )
    }) {
        out.push(ExtensionAccess::BlockRequests);
    }
    if manifest
        .permissions
        .iter()
        .any(|p| matches!(p.as_str(), "tabs" | "webNavigation" | "history"))
    {
        out.push(ExtensionAccess::Activity);
    }
    if manifest
        .permissions
        .iter()
        .any(|p| matches!(p.as_str(), "clipboardRead" | "clipboardWrite"))
    {
        out.push(ExtensionAccess::Clipboard);
    }
    if !manifest.externally_connectable.is_empty() {
        out.push(ExtensionAccess::ExternalConnect);
    }
    if !manifest.web_accessible_resources.is_empty() {
        out.push(ExtensionAccess::WebAccessible);
    }
    out
}

/// Default review token lifetime (10 minutes in milliseconds).
pub const REVIEW_TTL_MS: u64 = 10 * 60 * 1000;

const MAX_SITE_CHARS: usize = 64;

/// Result of summarizing an extension's grants for the install review dialog (`review.ts:10-38`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessReview {
    pub grants: ReviewedGrants,
    pub sites: Vec<String>,
    pub added: Option<ReviewedGrants>,
}

/// Summarizes an extension's manifest permissions and host patterns for user review, plus any
/// newly requested grants when updating an existing installation (`review.ts:10-38`).
pub fn review_access(manifest: &Manifest, previous: Option<&ReviewedGrants>) -> AccessReview {
    let hosts = review_hosts(manifest);
    let host_set: HashSet<&str> = hosts.iter().map(String::as_str).collect();
    let permissions: Vec<String> = manifest
        .permissions
        .iter()
        .filter(|p| !host_set.contains(p.as_str()))
        .cloned()
        .collect();
    let access = extension_access(manifest);
    let externally_connectable = manifest.externally_connectable.clone();
    let web_accessible_resources = manifest.web_accessible_resources.clone();
    let grants = ReviewedGrants {
        access: access.clone(),
        hosts: hosts.clone(),
        permissions: permissions.clone(),
        externally_connectable: externally_connectable.clone(),
        web_accessible_resources: web_accessible_resources.clone(),
    };

    let mut site_set = HashSet::new();
    for pattern in &hosts {
        if let Some(site) = summarize_pattern_site(pattern) {
            site_set.insert(site);
        }
    }
    let mut sites: Vec<String> = site_set.into_iter().collect();
    sites.sort();

    let added = previous.and_then(|prev| {
        let added_access: Vec<ExtensionAccess> = access
            .iter()
            .copied()
            .filter(|&item| {
                !prev.access.contains(&item)
                    && !(item == ExtensionAccess::SomeSites && prev.access.contains(&ExtensionAccess::AllSites))
            })
            .collect();
        let added_hosts: Vec<String> = hosts
            .iter()
            .filter(|item| !prev.hosts.iter().any(|g| g == *item || covers_pattern(g, item)))
            .cloned()
            .collect();
        let added_perms: Vec<String> = permissions
            .iter()
            .filter(|item| !prev.permissions.contains(item))
            .cloned()
            .collect();
        let added_ext_conn: Vec<String> = externally_connectable
            .iter()
            .filter(|item| !prev.externally_connectable.contains(item))
            .cloned()
            .collect();
        let added_war: Vec<String> = web_accessible_resources
            .iter()
            .filter(|item| !prev.web_accessible_resources.contains(item))
            .cloned()
            .collect();
        if added_access.is_empty()
            && added_hosts.is_empty()
            && added_perms.is_empty()
            && added_ext_conn.is_empty()
            && added_war.is_empty()
        {
            None
        } else {
            Some(ReviewedGrants {
                access: added_access,
                hosts: added_hosts,
                permissions: added_perms,
                externally_connectable: added_ext_conn,
                web_accessible_resources: added_war,
            })
        }
    });

    AccessReview { grants, sites, added }
}

/// Whether `new_version` is strictly older than `previous_version` (or either version is invalid,
/// failing closed on malformed version strings).
pub fn is_downgrade(previous_version: &str, new_version: &str) -> bool {
    matches!(compare_versions(new_version, previous_version), Some(Ordering::Less) | None)
}

/// Extracts a concise, sanitized (`<= 64` chars) site label from a Chrome host match pattern
/// (`review.ts:17-29`). Preserves `*.` wildcards on public and private suffixes, preserves IPv6
/// literals (`[::1]`) and loopback/IPv4 addresses, and sanitizes non-ASCII hosts instead of
/// silently hiding them from the install review dialog.
fn summarize_pattern_site(pattern: &str) -> Option<String> {
    let (_, rest) = pattern.split_once("://")?;
    let authority = rest.split('/').next()?;
    let (wildcard, raw_host) = match authority.strip_prefix("*.") {
        Some(h) => (true, h),
        None => (false, authority),
    };
    if let Some(after_open) = raw_host.strip_prefix('[') {
        let (inner, trailing) = after_open.split_once(']')?;
        if !trailing.is_empty() {
            let port = trailing.strip_prefix(':')?;
            if port != "*" && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit())) {
                return None;
            }
        }
        let ip = inner.parse::<std::net::Ipv6Addr>().ok()?;
        let label = format!("[{ip}]");
        return Some(cap_site_label(&label));
    }
    let host_only = match raw_host.split_once(':') {
        Some((h, port)) if port == "*" || (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())) => h,
        Some(_) => return None,
        None => raw_host,
    };
    let trimmed = host_only.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "*" || trimmed.contains('*') {
        return None;
    }
    let ascii = trimmed.to_ascii_lowercase();
    if is_safe_ascii_host(&ascii) {
        let domain = registrable_domain(&ascii);
        let label = if let Some(d) = domain {
            d
        } else if wildcard {
            format!("*.{ascii}")
        } else {
            ascii
        };
        return Some(cap_site_label(&label));
    }
    // Non-ASCII / IDN or non-standard host pattern: strip control, bidi, and whitespace chars so
    // it is still disclosed to the user rather than silently dropped.
    let sanitized: String = trimmed
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !c.is_whitespace()
                && !matches!(
                    c,
                    '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{061C}'
                )
        })
        .collect::<String>()
        .to_lowercase();
    if sanitized.is_empty() || sanitized == "*" || sanitized.contains('*') {
        return None;
    }
    let label = if wildcard { format!("*.{sanitized}") } else { sanitized };
    Some(cap_site_label(&label))
}

fn is_safe_ascii_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host == "*" || host.contains('*') {
        return false;
    }
    if host.bytes().any(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')) {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn cap_site_label(site: &str) -> String {
    let chars: Vec<char> = site.chars().collect();
    if chars.len() <= MAX_SITE_CHARS {
        return site.to_owned();
    }
    // Preserve the right-most registrable end on char boundaries, matching `host-display.ts`.
    let tail_len = MAX_SITE_CHARS.saturating_sub(1);
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    format!("…{tail}")
}

/// Common two- and three-label public and private hosting suffixes so `*.co.uk`, `*.github.io`,
/// `*.s3.amazonaws.com`, `a.github.io`, and `foo.co.uk` summarize accurately without a 200 KB PSL
/// bundle (`review.ts:23-28`).
const MULTI_LABEL_SUFFIXES: &[&str] = &[
    // Public suffixes (2-label)
    "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk",
    "com.au", "net.au", "org.au", "edu.au", "gov.au",
    "co.jp", "ne.jp", "or.jp", "ac.jp", "go.jp",
    "co.nz", "org.nz", "net.nz", "govt.nz",
    "co.kr", "or.kr", "go.kr",
    "co.in", "org.in", "net.in", "gov.in",
    "co.za", "org.za", "gov.za",
    "co.il", "org.il", "co.id", "or.id",
    "com.br", "org.br", "net.br", "gov.br",
    "com.cn", "org.cn", "net.cn", "gov.cn",
    "com.hk", "org.hk", "com.tw", "org.tw", "com.sg", "org.sg",
    "com.mx", "org.mx", "com.ar", "com.tr", "com.pl", "com.ua",
    "com.es", "com.fr", "com.de", "com.my", "com.ph", "com.vn",
    // Private multi-tenant hosting suffixes (2- and 3-label)
    "github.io", "gitlab.io", "pages.dev", "workers.dev", "r2.dev", "deno.dev",
    "vercel.app", "netlify.app", "herokuapp.com", "appspot.com", "web.app",
    "firebaseapp.com", "cloudfront.net", "amazonaws.com", "s3.amazonaws.com",
    "azurewebsites.net", "fly.dev", "onrender.com", "blogspot.com", "wordpress.com",
    "tumblr.com", "myshopify.com", "ngrok.io", "ngrok-free.app", "trycloudflare.com",
];

fn registrable_domain(host: &str) -> Option<String> {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty()
        || trimmed == "localhost"
        || trimmed.starts_with('[')
        || trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    // If the host itself is a known multi-label public or private suffix (e.g. `co.uk`,
    // `github.io`, `s3.amazonaws.com`), it is NOT a registrable single site — return `None`
    // so wildcards (`*.co.uk`, `*.github.io`) stay visible as broad wildcards!
    if MULTI_LABEL_SUFFIXES.contains(&trimmed) {
        return None;
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    if labels.len() >= 4 {
        let last_three = format!(
            "{}.{}.{}",
            labels[labels.len() - 3],
            labels[labels.len() - 2],
            labels[labels.len() - 1]
        );
        if MULTI_LABEL_SUFFIXES.contains(&last_three.as_str()) {
            return Some(format!("{}.{last_three}", labels[labels.len() - 4]));
        }
    }
    if labels.len() >= 3 {
        let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if MULTI_LABEL_SUFFIXES.contains(&last_two.as_str()) {
            return Some(format!("{}.{last_two}", labels[labels.len() - 3]));
        }
    }
    Some(format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]))
}

/// Explicit state machine governing the one-at-a-time extension staging and permission review
/// lifecycle (`AGENTS.md`: explicit `enum State` + `step(&mut InstallMachine, Event, now_ms) -> Effects`).
#[derive(Clone, Debug, Default)]
pub struct InstallMachine {
    pub state: InstallState,
    last_generation: u64,
}

impl InstallMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_generation(&self) -> u64 {
        self.last_generation
    }

    pub fn step(&mut self, event: InstallEvent, now_ms: u64) -> Vec<InstallEffect> {
        step_machine(self, event, now_ms)
    }
}

#[derive(Clone, Debug, Default)]
pub enum InstallState {
    #[default]
    Idle,
    /// Download / unpack / local copy is running on a worker thread with monotonic `generation`.
    Staging {
        generation: u64,
        source: ExtensionSource,
    },
    /// Staged copy verified and awaiting user confirmation via its single-use `token` within
    /// `[created_at_ms, expires_at_ms)` (fails closed on clock rollback or overflow).
    Reviewing {
        token: String,
        created_at_ms: u64,
        expires_at_ms: u64,
        staged_dir: PathBuf,
        record: Box<StoredExtension>,
        review: Box<InstallReview>,
    },
    /// User approved the review token; atomic swap into managed directory is in flight (cannot be
    /// preempted by `BeginStage` or `Cancel`).
    Swapping {
        staged_dir: PathBuf,
        record: Box<StoredExtension>,
    },
    /// Last install attempt failed; carries reason for UI display until dismissed or retried.
    Failed {
        reason: InstallFailure,
        message: Option<String>,
    },
}

/// Input events driving [`InstallMachine`] / [`InstallState`].
#[derive(Clone, Debug)]
pub enum InstallEvent {
    BeginStage {
        generation: u64,
        source: ExtensionSource,
    },
    Staged {
        generation: u64,
        token: String,
        staged_dir: PathBuf,
        record: Box<StoredExtension>,
        review: Box<InstallReview>,
    },
    StageFailed {
        generation: u64,
        reason: InstallFailure,
        message: Option<String>,
    },
    Approve {
        token: String,
    },
    SwapSucceeded,
    SwapFailed {
        reason: InstallFailure,
        message: Option<String>,
    },
    Cancel,
    ExtensionRemoved {
        id: String,
    },
}

/// Side effects returned by [`step`] for the caller to execute off the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallEffect {
    RemoveStagingDir(PathBuf),
    VerifyAndSwap {
        token: String,
        staged_dir: PathBuf,
        record: Box<StoredExtension>,
        review: Box<InstallReview>,
    },
    RejectApproval(InstallFailure),
}

/// Pure state transition function for the extension install/review flow.
/// Guarantees illegal states (double-approval, expired/clock-rolled-back/stale-token swap,
/// non-monotonic generation reuse, preempting an in-flight swap, stale staging hijack, leaked
/// staging dir) are impossible.
pub fn step(machine: &mut InstallMachine, event: InstallEvent, now_ms: u64) -> Vec<InstallEffect> {
    step_machine(machine, event, now_ms)
}

fn step_machine(machine: &mut InstallMachine, event: InstallEvent, now_ms: u64) -> Vec<InstallEffect> {
    let mut effects = Vec::new();
    match event {
        InstallEvent::BeginStage { generation, source } => {
            if matches!(machine.state, InstallState::Swapping { .. }) {
                return effects;
            }
            if generation == 0 || generation <= machine.last_generation {
                return effects;
            }
            machine.last_generation = generation;
            if let InstallState::Reviewing { staged_dir, .. } = std::mem::take(&mut machine.state) {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
            }
            machine.state = InstallState::Staging { generation, source };
        }
        InstallEvent::Staged { generation, token, staged_dir, record, review } => {
            if matches!(machine.state, InstallState::Staging { generation: g, .. } if g == generation) {
                match now_ms.checked_add(REVIEW_TTL_MS) {
                    Some(expires_at_ms) => {
                        machine.state = InstallState::Reviewing {
                            token,
                            created_at_ms: now_ms,
                            expires_at_ms,
                            staged_dir,
                            record,
                            review,
                        };
                    }
                    None => {
                        effects.push(InstallEffect::RemoveStagingDir(staged_dir));
                        machine.state = InstallState::Failed {
                            reason: InstallFailure::Expired,
                            message: None,
                        };
                    }
                }
            } else {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
            }
        }
        InstallEvent::StageFailed { generation, reason, message } => {
            if matches!(machine.state, InstallState::Staging { generation: g, .. } if g == generation) {
                machine.state = InstallState::Failed { reason, message };
            }
        }
        InstallEvent::Approve { token } => match std::mem::take(&mut machine.state) {
            InstallState::Reviewing {
                token: expected,
                created_at_ms,
                expires_at_ms,
                staged_dir,
                record,
                review,
            } => {
                if matches!(
                    review.compatibility.cause,
                    Some(
                        crate::UnsupportedCause::ManifestV2
                            | crate::UnsupportedCause::DisallowedPermission
                    )
                ) {
                    effects.push(InstallEffect::RemoveStagingDir(staged_dir));
                    effects.push(InstallEffect::RejectApproval(InstallFailure::Load));
                    machine.state = InstallState::Failed {
                        reason: InstallFailure::Load,
                        message: Some(if review.compatibility.cause == Some(crate::UnsupportedCause::ManifestV2) {
                            "Manifest V2 extensions are not supported in Chromium 156.".into()
                        } else {
                            "This extension requires a disallowed browser permission.".into()
                        }),
                    };
                } else if now_ms < created_at_ms
                    || now_ms >= expires_at_ms
                    || !constant_time_eq(expected.as_bytes(), token.as_bytes())
                {
                    effects.push(InstallEffect::RemoveStagingDir(staged_dir));
                    effects.push(InstallEffect::RejectApproval(InstallFailure::Expired));
                    machine.state = InstallState::Failed {
                        reason: InstallFailure::Expired,
                        message: None,
                    };
                } else {
                    effects.push(InstallEffect::VerifyAndSwap {
                        token: expected,
                        staged_dir: staged_dir.clone(),
                        record: record.clone(),
                        review,
                    });
                    machine.state = InstallState::Swapping { staged_dir, record };
                }
            }
            other => {
                machine.state = other;
                effects.push(InstallEffect::RejectApproval(InstallFailure::Expired));
            }
        },
        InstallEvent::SwapSucceeded => {
            if matches!(machine.state, InstallState::Swapping { .. }) {
                machine.state = InstallState::Idle;
            }
        }
        InstallEvent::SwapFailed { reason, message } => {
            if let InstallState::Swapping { staged_dir, .. } = &machine.state {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir.clone()));
                machine.state = InstallState::Failed { reason, message };
            }
        }
        InstallEvent::Cancel => {
            if matches!(machine.state, InstallState::Swapping { .. }) {
                return effects;
            }
            if let InstallState::Reviewing { staged_dir, .. } = std::mem::take(&mut machine.state) {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
            }
            machine.state = InstallState::Idle;
        }
        InstallEvent::ExtensionRemoved { id } => {
            if let InstallState::Reviewing { record, .. } = &machine.state
                && record.id == id
                && let InstallState::Reviewing { staged_dir, .. } = std::mem::take(&mut machine.state)
            {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
                machine.state = InstallState::Idle;
            }
        }
    }
    effects
}
