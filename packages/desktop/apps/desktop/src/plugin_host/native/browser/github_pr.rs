//! Public GitHub PR status and title cache for browser New tab session links
//! (`packages/gui-plugins/src/browser/github-pr.ts`, `opencode#67580`): strict URL validation,
//! 5-minute TTL cache with in-flight deduplication and negative caching for private repos, using
//! `net_trust::agent_config()` off the UI thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune::time::Instant;
use serde_json::Value;
use url::Url;

const TTL: Duration = Duration::from_secs(5 * 60);
const MAX_ENTRIES: usize = 256;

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
/// holds positive or negative (private repo / error) results for `TTL`, bounded to `MAX_ENTRIES`
/// in LRU order via `last_used`.
enum PrEntry {
    Fetching,
    Cached { fetched_at: Instant, last_used: u64, info: Option<PullRequestInfo> },
}

#[derive(Default)]
struct PrCache {
    entries: HashMap<String, PrEntry>,
    tick: u64,
}

impl PrCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn evict_excess(&mut self, now: Instant) {
        let mut cached_count = self
            .entries
            .values()
            .filter(|e| matches!(e, PrEntry::Cached { .. }))
            .count();
        if cached_count <= MAX_ENTRIES {
            return;
        }
        self.entries.retain(|_, entry| match entry {
            PrEntry::Fetching => true,
            PrEntry::Cached { fetched_at, .. } => now.saturating_duration_since(*fetched_at) < TTL,
        });
        cached_count = self
            .entries
            .values()
            .filter(|e| matches!(e, PrEntry::Cached { .. }))
            .count();
        while cached_count > MAX_ENTRIES {
            let victim = self
                .entries
                .iter()
                .filter_map(|(k, e)| match *e {
                    PrEntry::Cached { last_used, .. } => Some((k, last_used)),
                    PrEntry::Fetching => None,
                })
                .min_by_key(|&(_, last_used)| last_used)
                .map(|(k, _)| k.clone());
            let Some(k) = victim else { break };
            self.entries.remove(&k);
            cached_count -= 1;
        }
        if self.entries.capacity() > self.entries.len().max(MAX_ENTRIES).saturating_mul(2) {
            let len = self.entries.len();
            self.entries.shrink_to(len);
        }
    }
}

enum CacheEvent {
    Load { key: String, now: Instant },
    Finished { key: String, now: Instant, info: Option<PullRequestInfo> },
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    Seed { key: String, now: Instant, info: PullRequestInfo },
    Prune { now: Instant },
}

enum CacheEffect {
    None,
    SpawnFetch,
    Updated,
}

fn step(store: &mut PrCache, event: CacheEvent) -> CacheEffect {
    match event {
        CacheEvent::Load { key, now } => match store.entries.get(&key) {
            Some(PrEntry::Fetching) => CacheEffect::None,
            Some(PrEntry::Cached { fetched_at, .. }) if now.saturating_duration_since(*fetched_at) < TTL => {
                let t = store.next_tick();
                if let Some(PrEntry::Cached { last_used, .. }) = store.entries.get_mut(&key) {
                    *last_used = t;
                }
                CacheEffect::None
            }
            _ => {
                store.entries.insert(key, PrEntry::Fetching);
                CacheEffect::SpawnFetch
            }
        },
        CacheEvent::Finished { key, now, info } => {
            let last_used = store.next_tick();
            store.entries.insert(key, PrEntry::Cached { fetched_at: now, last_used, info });
            store.evict_excess(now);
            CacheEffect::Updated
        }
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        CacheEvent::Seed { key, now, info } => {
            let last_used = store.next_tick();
            store.entries.insert(key, PrEntry::Cached { fetched_at: now, last_used, info: Some(info) });
            store.evict_excess(now);
            CacheEffect::Updated
        }
        CacheEvent::Prune { now } => {
            store.entries.retain(|_, entry| match entry {
                PrEntry::Fetching => true,
                PrEntry::Cached { fetched_at, .. } => now.saturating_duration_since(*fetched_at) < TTL,
            });
            if store.entries.is_empty() {
                if store.entries.capacity() > 0 {
                    store.entries.shrink_to_fit();
                }
            } else if store.entries.capacity() > store.entries.len().max(16).saturating_mul(2) {
                let len = store.entries.len();
                store.entries.shrink_to(len);
            }
            CacheEffect::None
        }
    }
}

fn cache() -> &'static Mutex<PrCache> {
    static CACHE: OnceLock<Mutex<PrCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PrCache::default()))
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

/// Reads cached GitHub PR metadata for `url`, if loaded, refreshing its LRU recency.
pub fn read(url: &str) -> Option<PullRequestInfo> {
    let pr = parse_github_pr(url)?;
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    let tick = guard.next_tick();
    match guard.entries.get_mut(&pr.key) {
        Some(PrEntry::Cached { last_used, info, .. }) => {
            *last_used = tick;
            info.clone()
        }
        _ => None,
    }
}

/// Drops expired cached entries and shrinks oversized bucket capacity on maintenance sweeps.
pub(crate) fn prune_expired() {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    let _ = step(&mut guard, CacheEvent::Prune { now: Instant::now() });
}

/// Approximate heap bytes retained by the process-wide GitHub PR metadata cache.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let Ok(guard) = cache().try_lock() else {
        return 0;
    };
    let mut total = guard
        .entries
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<PrEntry>() + 1);
    for (k, entry) in &guard.entries {
        total = total.saturating_add(k.capacity());
        if let PrEntry::Cached { info: Some(info), .. } = entry
            && let Some(title) = &info.title
        {
            total = total.saturating_add(title.capacity());
        }
    }
    total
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
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        let agent = AGENT.get_or_init(|| {
            net_trust::build_agent(
                net_trust::agent_config()
                    .max_idle_connections(1)
                    .max_idle_connections_per_host(1)
                    .max_idle_age(Duration::from_secs(30))
                    .timeout_global(Some(Duration::from_secs(8)))
                    .build(),
            )
        });
        let info = agent
            .get(&endpoint)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "OpenCode")
            .call()
            .ok()
            .and_then(|mut resp| net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).ok())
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
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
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
