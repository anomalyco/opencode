//! Public GitHub PR status and title cache for browser New tab session links
//! (`packages/gui-plugins/src/browser/github-pr.ts`, `opencode#67580`): strict URL validation,
//! 5-minute TTL cache with in-flight deduplication and negative caching for private repos, using
//! `net_trust::agent_config()` off the UI thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune::time::Instant;
use rustc_hash::FxHashMap;
use serde_json::Value;
use url::Url;

const TTL: Duration = Duration::from_secs(5 * 60);

const RESERVED_OWNERS: &[&str] = &[
    "about",
    "codespaces",
    "collections",
    "customer-stories",
    "discussions",
    "enterprise",
    "events",
    "explore",
    "features",
    "issues",
    "login",
    "marketplace",
    "new",
    "notifications",
    "orgs",
    "organizations",
    "pricing",
    "pulls",
    "readme",
    "search",
    "security",
    "settings",
    "signup",
    "site",
    "sponsors",
    "team",
    "topics",
    "trending",
    "users",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestStatus {
    Open,
    Draft,
    Merged,
    Closed,
}

impl PullRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Draft => "draft",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestInfo {
    pub status: PullRequestStatus,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub key: String,
}

/// Explicit per-PR cache state machine: `Fetching` deduplicates concurrent lookups while `Cached`
/// holds positive or negative (private repo / error) results for `TTL`.
enum PrEntry {
    Fetching,
    Cached { fetched_at: Instant, info: Option<PullRequestInfo> },
}

enum CacheEvent {
    Load { key: String, now: Instant },
    Finished { key: String, now: Instant, info: Option<PullRequestInfo> },
    Seed { key: String, now: Instant, info: PullRequestInfo },
}

enum CacheEffect {
    None,
    SpawnFetch,
    Updated,
}

fn step(entries: &mut FxHashMap<String, PrEntry>, event: CacheEvent) -> CacheEffect {
    match event {
        CacheEvent::Load { key, now } => match entries.get(&key) {
            Some(PrEntry::Fetching) => CacheEffect::None,
            Some(PrEntry::Cached { fetched_at, .. }) if now.saturating_duration_since(*fetched_at) < TTL => {
                CacheEffect::None
            }
            _ => {
                entries.insert(key, PrEntry::Fetching);
                CacheEffect::SpawnFetch
            }
        },
        CacheEvent::Finished { key, now, info } => {
            entries.insert(key, PrEntry::Cached { fetched_at: now, info });
            CacheEffect::Updated
        }
        CacheEvent::Seed { key, now, info } => {
            entries.insert(key, PrEntry::Cached { fetched_at: now, info: Some(info) });
            CacheEffect::Updated
        }
    }
}

fn cache() -> &'static Mutex<FxHashMap<String, PrEntry>> {
    static CACHE: OnceLock<Mutex<FxHashMap<String, PrEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(FxHashMap::default()))
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Monotonic generation bumped whenever a GitHub PR cache entry resolves or is seeded.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn valid_owner(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 39 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn valid_repo(s: &str) -> bool {
    if s.is_empty() || s.len() > 100 || s == "." || s == ".." {
        return false;
    }
    s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_number(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 10 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Strictly parses a GitHub PR URL into owner, repo, and number; never forwards query strings or
/// credentials (`parseGitHubPR`, `github-pr.ts:67-104`).
pub fn parse_github_pr(url: &str) -> Option<PullRequestRef> {
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com") {
        return None;
    }
    let mut segments = parsed.path().split('/').filter(|s| !s.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?;
    if segments.next()? != "pull" {
        return None;
    }
    let num_seg = segments.next()?;
    if !valid_owner(owner)
        || RESERVED_OWNERS.iter().any(|r| r.eq_ignore_ascii_case(owner))
        || !valid_repo(repo)
    {
        return None;
    }
    let number = valid_number(num_seg)?;
    let mut key = String::with_capacity(owner.len() + 1 + repo.len() + 1 + num_seg.len());
    key.push_str(owner);
    key.push('/');
    key.push_str(repo);
    key.make_ascii_lowercase();
    key.push('#');
    key.push_str(num_seg);
    Some(PullRequestRef {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        number,
        key,
    })
}

/// Decodes GitHub's `/repos/{owner}/{repo}/pulls/{number}` JSON response body into status and title
/// (`decodeGitHubPR`, `github-pr.ts:107-125`).
pub fn decode_github_pr(body: &str) -> Option<PullRequestInfo> {
    let v: Value = serde_json::from_str(body).ok()?;
    let state = v.get("state").and_then(Value::as_str);
    let merged = v.get("merged").and_then(Value::as_bool).unwrap_or(false);
    let draft = v.get("draft").and_then(Value::as_bool).unwrap_or(false);
    let status = if merged {
        PullRequestStatus::Merged
    } else if state == Some("closed") {
        PullRequestStatus::Closed
    } else if draft {
        PullRequestStatus::Draft
    } else if state == Some("open") {
        PullRequestStatus::Open
    } else {
        return None;
    };
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    Some(PullRequestInfo { status, title })
}

/// Reads cached GitHub PR metadata for `url`, if loaded.
pub fn read(url: &str) -> Option<PullRequestInfo> {
    let pr = parse_github_pr(url)?;
    let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    match guard.get(&pr.key) {
        Some(PrEntry::Cached { info, .. }) => info.clone(),
        _ => None,
    }
}

/// Triggers a non-blocking background fetch for `url` when stale or missing, waking `waker` on
/// completion.
pub fn load(url: &str, waker: Option<rune::Waker>) {
    let Some(pr) = parse_github_pr(url) else { return };
    let now = Instant::now();
    let spawn = {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        matches!(step(&mut guard, CacheEvent::Load { key: pr.key.clone(), now }), CacheEffect::SpawnFetch)
    };
    if !spawn {
        return;
    }
    let _ = rune::task::spawn("browser-github-pr", move || {
        let endpoint = format!("https://api.github.com/repos/{}/{}/pulls/{}", pr.owner, pr.repo, pr.number);
        let agent = net_trust::build_agent(
            net_trust::agent_config()
                .timeout_global(Some(Duration::from_secs(8)))
                .build(),
        );
        let info = agent
            .get(&endpoint)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "OpenCode")
            .call()
            .ok()
            .and_then(|mut resp| resp.body_mut().read_to_string().ok())
            .and_then(|body| decode_github_pr(&body));
        {
            let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                step(&mut guard, CacheEvent::Finished { key: pr.key, now: Instant::now(), info }),
                CacheEffect::Updated
            ) {
                GENERATION.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(w) = waker {
            w();
        }
    });
}

/// Seeds deterministic PR metadata for offline fixture scenes.
pub(crate) fn seed_fixture(url: &str, info: PullRequestInfo) {
    let Some(pr) = parse_github_pr(url) else { return };
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if matches!(
        step(&mut guard, CacheEvent::Seed { key: pr.key, now: Instant::now(), info }),
        CacheEffect::Updated
    ) {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}
