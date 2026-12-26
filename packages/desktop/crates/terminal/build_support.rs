// Shared deterministic cache, file-lock, override, SHA256, child-timeout, and resilient HTTPS download helpers for `build.rs`.

#[path = "build_support/cache.rs"]
mod cache;
#[path = "build_support/command.rs"]
mod command;

pub use cache::{CacheLock, archive_present, ensure_cached_archive, resolve_lib_override, sha256_file, verify_file_sha256};
pub use command::run_command_with_timeout;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const GHOSTTY_COMMIT: &str = "83fb95624b0439ee660c2679b43b38c8b63769cd";
pub const GHOSTTY_VERSION: &str = "1.4.0-main+83fb956";
pub const GHOSTTY_TARBALL_URL: &str =
    "https://tip.files.ghostty.org/83fb95624b0439ee660c2679b43b38c8b63769cd/libghostty-vt-source.tar.gz";
pub const GHOSTTY_TARBALL_SHA256: &str =
    "ed57ae9b95581c88f2614e976c1d3f146c02d443a3c26139200eb9de6e645eb4";
pub const GHOSTTY_TARBALL_MAX_BYTES: u64 = 32 << 20;

pub const ZIG_VERSION: &str = "0.17.0";
pub const ZIG_ARCHIVE_MAX_BYTES: u64 = 128 << 20;

pub struct ZigDist {
    pub url: &'static str,
    pub sha256: &'static str,
    pub folder: &'static str,
}

pub fn zig_dist_for_host(host: &str) -> Result<ZigDist, String> {
    match host {
        "aarch64-apple-darwin" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-aarch64-macos-0.17.0.tar.xz",
            sha256: "b607e9b9234790a008116ae5bdb71c6243b84b9fb42a53a9e70fde41c06c536a",
            folder: "zig-aarch64-macos-0.17.0",
        }),
        "x86_64-apple-darwin" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-x86_64-macos-0.17.0.tar.xz",
            sha256: "4f9a1c5269aa17ebda5e6d3c2b89d6cbf36f7d2b22a0306e9ab98f25f95529c6",
            folder: "zig-x86_64-macos-0.17.0",
        }),
        "x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-x86_64-linux-0.17.0.tar.xz",
            sha256: "1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026",
            folder: "zig-x86_64-linux-0.17.0",
        }),
        "aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-aarch64-linux-0.17.0.tar.xz",
            sha256: "9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8",
            folder: "zig-aarch64-linux-0.17.0",
        }),
        "loongarch64-unknown-linux-gnu" | "loongarch64-unknown-linux-musl" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-loongarch64-linux-0.17.0.tar.xz",
            sha256: "5a6000b866201c3b3820b563fcfd29641185393e7d35039e50235db418d8367c",
            folder: "zig-loongarch64-linux-0.17.0",
        }),
        "x86_64-pc-windows-msvc" | "x86_64-pc-windows-gnu" | "x86_64-pc-windows-gnullvm" => {
            Ok(ZigDist {
                url: "https://ziglang.org/download/0.17.0/zig-x86_64-windows-0.17.0.zip",
                sha256: "b5663f69581dcf391293fbf16c06cb80d81d806545ce618b4d0bab7f0eb8c428",
                folder: "zig-x86_64-windows-0.17.0",
            })
        }
        "aarch64-pc-windows-msvc" | "aarch64-pc-windows-gnullvm" => Ok(ZigDist {
            url: "https://ziglang.org/download/0.17.0/zig-aarch64-windows-0.17.0.zip",
            sha256: "0a59d91fa1cb40cf068e9b0954434ce973500c7a2ea749f1e01af62cdab52d26",
            folder: "zig-aarch64-windows-0.17.0",
        }),
        other => Err(format!(
            "terminal build: no pinned Zig {ZIG_VERSION} archive for host `{other}`; set ZIG or GHOSTTY_VT_LIB"
        )),
    }
}

// Zig's community mirrors, copied from https://ziglang.org/download/community-mirrors.txt on 22 Nov 2026.
// A mirror serves `<mirror>/<archive name>`. Every byte is checked against the pinned SHA-256 above,
// so a mirror can slow a build down but cannot change what it builds with.
pub const ZIG_COMMUNITY_MIRRORS: &[&str] = &[
    "https://pkg.hexops.org/zig",
    "https://zigmirror.hryx.net/zig",
    "https://zig.linus.dev/zig",
    "https://zig.squirl.dev",
    "https://zig.mirror.mschae23.de/zig",
    "https://ziglang.freetls.fastly.net",
    "https://zig.tilok.dev",
    "https://zig-mirror.tsimnet.eu/zig",
    "https://zig.karearl.com/zig",
    "https://pkg.earth/zig",
    "https://fs.liujiacai.net/zigbuilds",
    "https://zigmirror.com",
    "https://zig.chainsafe.dev",
    "https://zig.savalione.com",
    "https://zig.bcr.ist",
    "https://zig.vortan.dev/zig",
    "https://pkg.alexrp.com/zig",
];

/// Every community mirror in a random order (matching the Zig Software Foundation CI mirror policy
/// and `setup-linux-zig-cc.sh`), with the official URL as the final fallback.
pub fn zig_sources(dist: &ZigDist) -> Vec<String> {
    use std::hash::{BuildHasher, Hasher};
    let name = dist.url.rsplit('/').next().unwrap_or_default();
    let mut mirrors: Vec<String> = ZIG_COMMUNITY_MIRRORS
        .iter()
        .map(|m| format!("{m}/{name}"))
        .collect();
    let mut state = std::collections::hash_map::RandomState::new().build_hasher().finish() | 1;
    for i in (1..mirrors.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        mirrors.swap(i, (state % (i as u64 + 1)) as usize);
    }
    mirrors.push(dist.url.to_owned());
    mirrors
}

/// Wall-clock budget reserved for the final fallback source (`ziglang.org`) during multi-source
/// rotation (`2 * per_attempt_timeout`), so stalled community mirrors cannot starve it.
const OFFICIAL_RESERVE: Duration = Duration::from_secs(300);

pub struct FetchPolicy {
    pub max_attempts: usize,
    pub total_budget: Duration,
    pub connect_timeout: Duration,
    pub per_read_timeout: Duration,
    pub per_attempt_timeout: Duration,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    pub max_bytes: u64,
}

impl FetchPolicy {
    pub fn for_archive(max_bytes: u64) -> Self {
        Self {
            max_attempts: 5,
            total_budget: Duration::from_secs(480),
            connect_timeout: Duration::from_secs(10),
            per_read_timeout: Duration::from_secs(20),
            per_attempt_timeout: Duration::from_secs(150),
            base_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(8),
            max_bytes,
        }
    }

    /// The Zig toolchain (about 50 MB for macOS and Linux, 100 MB for Windows): each attempt moves to the next
    /// source and resumes the same partial file, so a slow mirror costs one attempt, every community mirror can
    /// be tried before reaching the official `ziglang.org` fallback, and the official source keeps 2 attempts
    /// (so a clean byte-0 retry still runs after discarding any mirror partial file).
    pub fn for_zig(max_bytes: u64) -> Self {
        Self {
            max_attempts: ZIG_COMMUNITY_MIRRORS.len() + 2,
            total_budget: Duration::from_secs(900),
            ..Self::for_archive(max_bytes)
        }
    }
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 429 | 500..=599)
}

#[derive(Clone, Copy)]
enum IpFamily {
    Any,
    Ipv4Only,
}

#[derive(Clone, Copy)]
enum SourceKind {
    Single,
    Mirror,
    OfficialFallback,
}

struct AttemptContext {
    remaining: Duration,
    ip_family: IpFamily,
    source: SourceKind,
}

enum AttemptOutcome {
    Done,
    Retry(String),
    Fail(String),
}

/// Windows 10 1803+ ships `System32\curl.exe` (Schannel, native cert store and drive-letter paths).
/// Prefer it over a Git-for-Windows/MSYS `curl` earlier on `PATH`.
fn curl_program() -> PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot").filter(|s| !s.is_empty())
    {
        let curl = PathBuf::from(root).join("System32").join("curl.exe");
        if curl.is_file() {
            return curl;
        }
    }
    PathBuf::from("curl")
}

fn run_single_attempt(
    label: &str,
    url: &str,
    part_path: &Path,
    expected_sha256: Option<&str>,
    policy: &FetchPolicy,
    ctx: AttemptContext,
) -> AttemptOutcome {
    if !url.starts_with("https://") {
        return AttemptOutcome::Fail(format!("refused non-HTTPS URL ({url})"));
    }
    let mut have = fs::metadata(part_path).map_or(0, |m| m.len());
    if have > policy.max_bytes {
        fs::remove_file(part_path).ok();
        have = 0;
    }

    let attempt_timeout = policy.per_attempt_timeout.min(ctx.remaining);
    let connect_secs = policy.connect_timeout.min(attempt_timeout).as_secs().max(1);
    // Match `setup-linux-zig-cc.sh`: apply aggressive failover (256 KiB/s for 10s) only on non-final
    // community mirrors when alternatives remain; keep a wider window (64 KiB/s for 15s) on the final
    // official fallback and preserve the relaxed threshold on single-source archives.
    let (speed_limit, read_timeout) = match ctx.source {
        SourceKind::Mirror => ("262144", Duration::from_secs(10)),
        SourceKind::OfficialFallback => ("65536", Duration::from_secs(15)),
        SourceKind::Single => ("1", policy.per_read_timeout),
    };
    let speed_secs = read_timeout.min(attempt_timeout).as_secs().max(1);
    let max_secs = attempt_timeout.as_secs().max(1);

    let mut cmd = Command::new(curl_program());
    cmd.args([
        "-q",
        "--globoff",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "-fLsS",
    ])
    .args(["--connect-timeout", &connect_secs.to_string()])
    .args(["--speed-limit", speed_limit, "--speed-time", &speed_secs.to_string()])
    .args(["--max-time", &max_secs.to_string()])
    .args(["--max-filesize", &policy.max_bytes.to_string()])
    .args(["-w", "%{http_code}"]);
    if matches!(ctx.ip_family, IpFamily::Ipv4Only) {
        cmd.arg("-4");
    }
    cmd.args(["-C", "-"])
        .arg("-o")
        .arg(part_path)
        .arg("--")
        .arg(url);

    let cmd_label = format!("`curl` for {label}");
    let output = match run_command_with_timeout(
        &mut cmd,
        attempt_timeout.saturating_add(Duration::from_secs(5)),
        &cmd_label,
    ) {
        Ok(out) => out,
        Err(e) => {
            if e.contains("failed to spawn") {
                return AttemptOutcome::Fail(format!(
                    "{e}; install `curl` or set GHOSTTY_VT_LIB for offline builds"
                ));
            }
            return AttemptOutcome::Retry(e);
        }
    };

    if !output.status.success() {
        let exit_code = output.status.code();
        let http_code = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&c| c > 0);
        let stderr_line = String::from_utf8_lossy(&output.stderr)
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_owned();

        // CURLE_UNSUPPORTED_PROTOCOL (1): non-HTTPS URL or redirect blocked by --proto/--proto-redir.
        if exit_code == Some(1) {
            return AttemptOutcome::Fail(format!(
                "refused non-HTTPS URL or redirect ({stderr_line})"
            ));
        }
        // CURLE_FILESIZE_EXCEEDED (63): Content-Length exceeded max_bytes.
        if exit_code == Some(63) {
            fs::remove_file(part_path).ok();
            return AttemptOutcome::Fail(format!("body exceeded {} byte limit", policy.max_bytes));
        }
        // CURLE_RANGE_ERROR (33): server refused Range resume.
        if exit_code == Some(33) && have > 0 {
            fs::remove_file(part_path).ok();
            return AttemptOutcome::Retry(
                "server rejected Range resume; restarting from byte 0".to_owned(),
            );
        }
        // CURLE_HTTP_RETURNED_ERROR (22): HTTP >= 400 with -f.
        if exit_code == Some(22)
            && let Some(code) = http_code
        {
            if code == 416 && have > 0 {
                fs::remove_file(part_path).ok();
                return AttemptOutcome::Retry(
                    "HTTP 416 on Range resume; restarting from byte 0".to_owned(),
                );
            }
            if !is_retryable_status(code) {
                return AttemptOutcome::Fail(format!("HTTP {code}"));
            }
            return AttemptOutcome::Retry(format!("HTTP {code}"));
        }

        let detail = if !stderr_line.is_empty() {
            stderr_line
        } else if let Some(code) = http_code {
            format!("HTTP {code}")
        } else {
            format!("curl exited with {}", output.status)
        };
        return AttemptOutcome::Retry(detail);
    }

    let total_written = fs::metadata(part_path).map_or(0, |m| m.len());
    if total_written == 0 {
        fs::remove_file(part_path).ok();
        return AttemptOutcome::Retry("empty response body".to_owned());
    }
    if total_written > policy.max_bytes {
        fs::remove_file(part_path).ok();
        return AttemptOutcome::Fail(format!("body exceeded {} byte limit", policy.max_bytes));
    }

    if let Some(expected) = expected_sha256
        && let Err(err) = verify_file_sha256(label, url, expected, part_path)
    {
        fs::remove_file(part_path).ok();
        if have > 0 {
            return AttemptOutcome::Retry(format!(
                "{err} after Range resume; restarting from byte 0"
            ));
        }
        return AttemptOutcome::Fail(err);
    }
    AttemptOutcome::Done
}

/// Downloads one archive over HTTPS-only with per-stage timeouts, retries with exponential backoff,
/// Range resume on truncated/dropped transfers, whole-file SHA-256 verification before
/// atomic rename into `dest_path`, and a strict total wall-clock budget. Each attempt uses the next
/// of `urls` (all serve the same bytes); a source that fails for good is dropped from the rotation.
pub fn fetch_verified_archive(
    label: &str,
    urls: &[String],
    expected_sha256: &str,
    dest_path: &Path,
    policy: &FetchPolicy,
) -> Result<(), String> {
    fetch_archive_inner(label, urls, Some(expected_sha256), dest_path, policy)
}

/// Downloads an archive over HTTPS-only using `curl` when the caller performs its own
/// cryptographic hash verification (for example, Zig's pinned build.zig.zon multihash check).
pub fn fetch_https_archive(
    label: &str,
    url: &str,
    dest_path: &Path,
    policy: &FetchPolicy,
) -> Result<(), String> {
    fetch_archive_inner(label, &[url.to_owned()], None, dest_path, policy)
}

fn fetch_archive_inner(
    label: &str,
    urls: &[String],
    expected_sha256: Option<&str>,
    dest_path: &Path,
    policy: &FetchPolicy,
) -> Result<(), String> {
    let started = Instant::now();
    let deadline = started + policy.total_budget;
    let part_name = format!(
        "{}.part",
        dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("archive")
    );
    let part_path = dest_path.with_file_name(part_name);
    fs::remove_file(&part_path).ok();

    let mut failures: Vec<String> = Vec::new();
    let mut budget_exhausted = false;
    let max_attempts = policy.max_attempts.max(1);
    let official = if urls.len() > 1 {
        urls.last().map(String::as_str)
    } else {
        None
    };
    let reserve = OFFICIAL_RESERVE.min(policy.total_budget / 2);
    let mut live: Vec<&str> = urls.iter().map(String::as_str).collect();
    let mut next = 0usize;
    let mut entered_official = false;

    for attempt in 1..=max_attempts {
        if live.is_empty() {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            budget_exhausted = true;
            break;
        }
        // Jump straight to the final official source once only the reserved budget or final 2
        // attempts remain, so stalled community mirrors cannot starve it or its clean retry.
        if !entered_official
            && let Some(last) = official
            && live.len() > 1
            && live.last().copied() == Some(last)
            && (remaining <= reserve || attempt.saturating_add(1) >= max_attempts)
        {
            live.retain(|&u| u == last);
            next = 0;
        }
        let mut index = next % live.len();
        let url = live[index];
        if !entered_official && official == Some(url) {
            entered_official = true;
            if attempt > 1 {
                // Discard any partial bytes written by an earlier mirror so the official fallback
                // starts cleanly from byte 0 rather than inheriting a mismatched resume.
                fs::remove_file(&part_path).ok();
            }
            if live.len() > 1 {
                live.retain(|&u| u == url);
                index = 0;
            }
        }
        next = index + 1;
        let ip_family = if attempt == 1 {
            IpFamily::Any
        } else {
            IpFamily::Ipv4Only
        };
        let source = if entered_official {
            SourceKind::OfficialFallback
        } else if official.is_some() {
            SourceKind::Mirror
        } else {
            SourceKind::Single
        };
        let attempt_remaining = if matches!(source, SourceKind::Mirror) {
            remaining.saturating_sub(reserve)
        } else {
            remaining
        };
        match run_single_attempt(
            label,
            url,
            &part_path,
            expected_sha256,
            policy,
            AttemptContext {
                remaining: attempt_remaining,
                ip_family,
                source,
            },
        ) {
            AttemptOutcome::Done => {
                if dest_path.exists() {
                    fs::remove_file(dest_path).ok();
                }
                fs::rename(&part_path, dest_path).map_err(|e| {
                    fs::remove_file(&part_path).ok();
                    format!(
                        "terminal build: failed to move verified {label} into `{}` ({e})",
                        dest_path.display()
                    )
                })?;
                return Ok(());
            }
            AttemptOutcome::Fail(reason) => {
                failures.push(format!("- {url} (attempt {attempt}/{max_attempts}): {reason}"));
                live.remove(index);
                next = index;
            }
            AttemptOutcome::Retry(reason) => {
                failures.push(format!("- {url} (attempt {attempt}/{max_attempts}): {reason}"));
                if attempt < max_attempts {
                    let backoff = policy
                        .base_backoff
                        .saturating_mul(1u32 << (attempt - 1).min(4))
                        .min(policy.max_backoff);
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        budget_exhausted = true;
                        break;
                    }
                    let sleep_budget = if matches!(source, SourceKind::Mirror) {
                        rem.saturating_sub(reserve)
                    } else {
                        rem
                    };
                    let sleep_for = backoff.min(sleep_budget);
                    if !sleep_for.is_zero() {
                        std::thread::sleep(sleep_for);
                    }
                }
            }
        }
    }

    fs::remove_file(&part_path).ok();
    let elapsed = started.elapsed().as_secs_f64();
    let budget_s = policy.total_budget.as_secs();
    let budget_note = if budget_exhausted {
        "; total fetch budget exhausted"
    } else {
        ""
    };
    let sha_note = expected_sha256
        .map(|s| format!("expected sha256: {s}; "))
        .unwrap_or_default();
    Err(format!(
        "terminal build: failed to download {label} ({sha_note}elapsed {elapsed:.1}s, budget <= {budget_s}s{budget_note}) after {} attempt(s):\n{}",
        failures.len(),
        failures.join("\n")
    ))
}
