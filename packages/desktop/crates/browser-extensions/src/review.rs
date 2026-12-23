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

mod compatibility;

pub use compatibility::{extension_access, extension_compatibility, is_all_sites_pattern, review_hosts};

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::PathBuf;

use crate::manifest::{Manifest, compare_versions, constant_time_eq, covers_pattern};
use crate::{
    ExtensionAccess, ExtensionSource, InstallFailure, InstallReview, ReviewedGrants, StoredExtension,
};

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
    sites.sort_unstable();

    let added = previous.and_then(|prev| {
        let delta = ReviewedGrants {
            access: diff_vec(&access, |&item| {
                !prev.access.contains(&item)
                    && !(item == ExtensionAccess::SomeSites && prev.access.contains(&ExtensionAccess::AllSites))
            }),
            hosts: diff_vec(&hosts, |item| !prev.hosts.iter().any(|g| g == item || covers_pattern(g, item))),
            permissions: diff_vec(&permissions, |item| !prev.permissions.contains(item)),
            externally_connectable: diff_vec(&externally_connectable, |item| {
                !prev.externally_connectable.contains(item)
            }),
            web_accessible_resources: diff_vec(&web_accessible_resources, |item| {
                !prev.web_accessible_resources.contains(item)
            }),
        };
        let empty = delta.access.is_empty()
            && delta.hosts.is_empty()
            && delta.permissions.is_empty()
            && delta.externally_connectable.is_empty()
            && delta.web_accessible_resources.is_empty();
        (!empty).then_some(delta)
    });

    AccessReview { grants, sites, added }
}

fn diff_vec<T: Clone>(items: &[T], keep: impl Fn(&T) -> bool) -> Vec<T> {
    items.iter().filter(|x| keep(x)).cloned().collect()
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
    // Byte length bounds char count, so short ASCII hosts skip the char scan.
    if site.len() <= MAX_SITE_CHARS || site.chars().count() <= MAX_SITE_CHARS {
        return site.to_owned();
    }
    // Preserve the right-most registrable end on char boundaries, matching `host-display.ts`.
    let tail_len = MAX_SITE_CHARS.saturating_sub(1);
    let start = tail_len
        .checked_sub(1)
        .and_then(|back| site.char_indices().rev().nth(back))
        .map_or(site.len(), |(i, _)| i);
    let tail = &site[start..];
    let mut out = String::with_capacity('…'.len_utf8() + tail.len());
    out.push('…');
    out.push_str(tail);
    out
}

const SUFFIX_COUNT: usize = 85;
const MAX_SUFFIX_LEN: usize = 17;
const SUFFIX_BUF_LEN: usize = 32;

/// Common two- and three-label public and private hosting suffixes so `*.co.uk`, `*.github.io`,
/// `*.s3.amazonaws.com`, `a.github.io`, and `foo.co.uk` summarize accurately without a 200 KB PSL
/// bundle (`review.ts:23-28`). Kept sorted in strict ascending ASCII byte order and packed at
/// compile time into [`SUFFIX_BLOB`] and [`SUFFIX_SPANS`].
const RAW_SUFFIXES: [&str; SUFFIX_COUNT] = [
    "ac.jp", "ac.uk", "amazonaws.com", "appspot.com", "azurewebsites.net", "blogspot.com",
    "cloudfront.net", "co.id", "co.il", "co.in", "co.jp", "co.kr", "co.nz", "co.uk", "co.za",
    "com.ar", "com.au", "com.br", "com.cn", "com.de", "com.es", "com.fr", "com.hk", "com.mx",
    "com.my", "com.ph", "com.pl", "com.sg", "com.tr", "com.tw", "com.ua", "com.vn", "deno.dev",
    "edu.au", "firebaseapp.com", "fly.dev", "github.io", "gitlab.io", "go.jp", "go.kr", "gov.au",
    "gov.br", "gov.cn", "gov.in", "gov.uk", "gov.za", "govt.nz", "herokuapp.com", "me.uk",
    "myshopify.com", "ne.jp", "net.au", "net.br", "net.cn", "net.in", "net.nz", "net.uk",
    "netlify.app", "ngrok-free.app", "ngrok.io", "onrender.com", "or.id", "or.jp", "or.kr",
    "org.au", "org.br", "org.cn", "org.hk", "org.il", "org.in", "org.mx", "org.nz", "org.sg",
    "org.tw", "org.uk", "org.za", "pages.dev", "r2.dev", "s3.amazonaws.com", "trycloudflare.com",
    "tumblr.com", "vercel.app", "web.app", "wordpress.com", "workers.dev",
];

const BLOB_LEN: usize = total_len(RAW_SUFFIXES);
static SUFFIX_BLOB: [u8; BLOB_LEN] = pack_blob::<SUFFIX_COUNT, BLOB_LEN>(RAW_SUFFIXES);
static SUFFIX_SPANS: [(u16, u8); SUFFIX_COUNT] = pack_spans(RAW_SUFFIXES);

const fn total_len<const N: usize>(items: [&str; N]) -> usize {
    let mut total = 0usize;
    let mut i = 0usize;
    while i < N {
        total += items[i].len();
        i += 1;
    }
    total
}

const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let min_len = if a.len() < b.len() { a.len() } else { b.len() };
    let mut i = 0usize;
    while i < min_len {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    a.len() < b.len()
}

const fn pack_blob<const N: usize, const B: usize>(items: [&str; N]) -> [u8; B] {
    let mut out = [0u8; B];
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < N {
        let bytes = items[i].as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            out[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos == B, "packed suffix blob length mismatch");
    out
}

const fn pack_spans<const N: usize>(items: [&str; N]) -> [(u16, u8); N] {
    let mut spans = [(0u16, 0u8); N];
    let mut off = 0usize;
    let mut i = 0usize;
    while i < N {
        let bytes = items[i].as_bytes();
        let len = bytes.len();
        assert!(len > 0, "multi-label suffix must be non-empty");
        assert!(len <= MAX_SUFFIX_LEN, "multi-label suffix exceeds MAX_SUFFIX_LEN");
        assert!(len <= SUFFIX_BUF_LEN, "multi-label suffix exceeds stack probe buffer");
        assert!(off <= u16::MAX as usize, "packed suffix offset overflows u16");
        if i > 0 {
            assert!(
                bytes_lt(items[i - 1].as_bytes(), bytes),
                "RAW_SUFFIXES must be strictly ascending"
            );
        }
        spans[i] = (off as u16, len as u8);
        off += len;
        i += 1;
    }
    spans
}

fn contains_suffix(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_SUFFIX_LEN
        && SUFFIX_SPANS
            .binary_search_by(|&(off, len)| {
                SUFFIX_BLOB[off as usize..off as usize + len as usize].cmp(bytes)
            })
            .is_ok()
}

fn is_multi_label_suffix(labels: &[&str]) -> bool {
    let mut total = labels.len().saturating_sub(1);
    for label in labels {
        let Some(next) = total.checked_add(label.len()) else {
            return false;
        };
        if next > MAX_SUFFIX_LEN {
            return false;
        }
        total = next;
    }
    if total == 0 {
        return false;
    }
    let mut buf = [0u8; SUFFIX_BUF_LEN];
    let mut pos = 0usize;
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            buf[pos] = b'.';
            pos += 1;
        }
        let bytes = label.as_bytes();
        buf[pos..pos + bytes.len()].copy_from_slice(bytes);
        pos += bytes.len();
    }
    contains_suffix(&buf[..pos])
}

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
    if contains_suffix(trimmed.as_bytes()) {
        return None;
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for n in [3usize, 2] {
        if labels.len() > n && is_multi_label_suffix(&labels[labels.len() - n..]) {
            return Some(labels[labels.len() - n - 1..].join("."));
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
        step(self, event, now_ms)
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

fn discard_reviewing(state: &mut InstallState, effects: &mut Vec<InstallEffect>) {
    if let InstallState::Reviewing { staged_dir, .. } = std::mem::take(state) {
        effects.push(InstallEffect::RemoveStagingDir(staged_dir));
    }
}

/// Pure state transition function for the extension install/review flow.
/// Guarantees illegal states (double-approval, expired/clock-rolled-back/stale-token swap,
/// non-monotonic generation reuse, preempting an in-flight swap, stale staging hijack, leaked
/// staging dir) are impossible.
pub fn step(machine: &mut InstallMachine, event: InstallEvent, now_ms: u64) -> Vec<InstallEffect> {
    let mut effects = Vec::new();
    let is_current_stage = |st: &InstallState, g: u64| {
        matches!(st, InstallState::Staging { generation, .. } if *generation == g)
    };
    match event {
        InstallEvent::BeginStage { generation, source } => {
            if matches!(machine.state, InstallState::Swapping { .. })
                || generation == 0
                || generation <= machine.last_generation
            {
                return effects;
            }
            machine.last_generation = generation;
            discard_reviewing(&mut machine.state, &mut effects);
            machine.state = InstallState::Staging { generation, source };
        }
        InstallEvent::Staged { generation, token, staged_dir, record, review } => {
            if !is_current_stage(&machine.state, generation) {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
            } else if let Some(expires_at_ms) = now_ms.checked_add(REVIEW_TTL_MS) {
                machine.state = InstallState::Reviewing { token, created_at_ms: now_ms, expires_at_ms, staged_dir, record, review };
            } else {
                effects.push(InstallEffect::RemoveStagingDir(staged_dir));
                machine.state = InstallState::Failed { reason: InstallFailure::Expired, message: None };
            }
        }
        InstallEvent::StageFailed { generation, reason, message } => {
            if is_current_stage(&machine.state, generation) {
                machine.state = InstallState::Failed { reason, message };
            }
        }
        InstallEvent::Approve { token } => match std::mem::take(&mut machine.state) {
            InstallState::Reviewing { token: expected, created_at_ms, expires_at_ms, staged_dir, record, review } => {
                let mut reject = |dir: PathBuf, reason: InstallFailure, message: Option<String>| {
                    effects.push(InstallEffect::RemoveStagingDir(dir));
                    effects.push(InstallEffect::RejectApproval(reason));
                    machine.state = InstallState::Failed { reason, message };
                };
                match review.compatibility.cause {
                    Some(crate::UnsupportedCause::ManifestV2) => reject(
                        staged_dir,
                        InstallFailure::Load,
                        Some("Manifest V2 extensions are not supported in Chromium 156.".into()),
                    ),
                    Some(crate::UnsupportedCause::DisallowedPermission) => reject(
                        staged_dir,
                        InstallFailure::Load,
                        Some("This extension requires a disallowed browser permission.".into()),
                    ),
                    _ if now_ms < created_at_ms
                        || now_ms >= expires_at_ms
                        || !constant_time_eq(expected.as_bytes(), token.as_bytes()) =>
                    {
                        reject(staged_dir, InstallFailure::Expired, None);
                    }
                    _ => {
                        effects.push(InstallEffect::VerifyAndSwap {
                            token: expected,
                            staged_dir: staged_dir.clone(),
                            record: record.clone(),
                            review,
                        });
                        machine.state = InstallState::Swapping { staged_dir, record };
                    }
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
            if !matches!(machine.state, InstallState::Swapping { .. }) {
                discard_reviewing(&mut machine.state, &mut effects);
                machine.state = InstallState::Idle;
            }
        }
        InstallEvent::ExtensionRemoved { id } => {
            if matches!(&machine.state, InstallState::Reviewing { record, .. } if record.id == id) {
                discard_reviewing(&mut machine.state, &mut effects);
            }
        }
    }
    effects
}
