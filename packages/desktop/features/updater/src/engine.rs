//! The part of checking and downloading every platform shares: read the channel's manifest,
//! decide (`protocol::decide`), and stream the chosen archive or delta patch while hashing and
//! reporting progress. Runs on the updater's worker thread.
//!
//! Every request names itself `User-Agent: opencode/<channel>/<version>/desktop` with no install
//! id (legacy `anoma.ly/release` requests carry no query string per `release:docs/protocol.md`,
//! "URLs"; unified `opencode.ai/update` manifest and direct download URLs append
//! `?current=<version>` so the live Worker honors `minimum` stepping without altering the desktop
//! `User-Agent`), and the manifest is revalidated with `If-None-Match` and the last `ETag`.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sha2::{Digest as _, Sha256};

use super::feed;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use super::platform::{Report, StagePhase};
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use super::protocol::{ArchiveFormat, Patch};
use super::protocol::{self, Decision, Target};

/// The facts a check needs.
#[derive(Clone, Debug)]
pub struct Facts {
    /// The running build's version.
    pub version: String,
    /// The feed channel.
    pub channel: String,
    /// The feed's base URL.
    pub service: String,
    /// The folder downloads and the staged release live in.
    pub updates: PathBuf,
}

/// What the last check chose to install.
#[derive(Clone, Debug)]
pub struct Found {
    pub version: String,
    pub target: Target,
    pub fallback: Option<Target>,
}

impl Found {
    /// Whether `sha256` matches either the primary target or its fallback archive.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn matches_sha256(&self, sha256: &str) -> bool {
        self.target.sha256 == sha256 || self.fallback.as_ref().is_some_and(|fb| fb.sha256 == sha256)
    }
}

/// A verified already-staged bundle that can serve as a delta patch base ahead of the running
/// install (chaining sequential dev releases without re-patching from an older base).
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, Debug)]
pub struct DeltaBase<'a> {
    pub sha256: &'a str,
    pub version: &'a str,
    pub root: &'a Path,
}

/// Streaming HTTP body reader that enforces an exact byte bound, hashes every byte with SHA-256,
/// and reports download progress directly into a downstream patcher or archive unpacker with zero
/// temporary archive file on disk.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
struct VerifiedBodyReader<'a, R> {
    inner: R,
    expected_size: u64,
    expected_sha256: &'a str,
    label: &'static str,
    read_bytes: u64,
    hasher: Sha256,
    progress: &'a dyn Fn(u64, u64),
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl<'a, R: std::io::Read> VerifiedBodyReader<'a, R> {
    fn new(inner: R, expected_size: u64, expected_sha256: &'a str, label: &'static str, progress: &'a dyn Fn(u64, u64)) -> Self {
        progress(0, expected_size);
        Self { inner, expected_size, expected_sha256, label, read_bytes: 0, hasher: Sha256::new(), progress }
    }

    /// Confirms true EOF, exact byte length, and exact SHA-256 digest after the consumer finishes.
    fn finish(mut self) -> Result<(), String> {
        let mut extra = [0u8; 1];
        loop {
            match self.read(&mut extra) {
                Ok(0) => break,
                Ok(_) => return Err(format!("downloaded {} had unexpected trailing bytes", self.label)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("{} download interrupted: {e}", self.label)),
            }
        }
        if self.read_bytes != self.expected_size {
            return Err(format!("downloaded {} bytes, expected {}", self.read_bytes, self.expected_size));
        }
        let digest = hex(&self.hasher.finalize());
        if digest != self.expected_sha256 {
            return Err(format!("update {} SHA-256 mismatch", self.label));
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl<R: std::io::Read> std::io::Read for VerifiedBodyReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        self.read_bytes = self.read_bytes.saturating_add(n as u64);
        if self.read_bytes > self.expected_size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("downloaded {} exceeded manifest size", self.label),
            ));
        }
        self.hasher.update(&buf[..n]);
        (self.progress)(self.read_bytes, self.expected_size);
        Ok(n)
    }
}

pub struct Engine {
    pub facts: Facts,
    rollout_bucket: u8,
    found: Mutex<Option<Found>>,
    cache: Mutex<ManifestCache>,
    /// Warm HTTP keep-alive agent trusting OS + compiled-in roots (`https_only(true)`), initialized
    /// lazily on first HTTPS request and capped at 1 idle socket (1/host) so back-to-back
    /// `fetch_manifest` -> `open_stream`/`fetch_blob` pairs reuse a warm TCP/TLS 1.3 connection.
    agent: OnceLock<ureq::Agent>,
    /// Lazy fallback agent trusting compiled-in roots alone (`https_only(true)`, capped at 1 idle
    /// socket), initialized only when the system certificate store refuses the update server.
    builtin_agent: OnceLock<ureq::Agent>,
    /// Debug-only warm keep-alive agent for loopback `http://` test feeds (`https_only(false)`,
    /// `max_redirects(0)`, `proxy(None)`, capped at 1 idle socket so loopback requests never
    /// redirect or proxy off-host).
    #[cfg(debug_assertions)]
    loopback_agent: OnceLock<ureq::Agent>,
}

/// The last manifest the service sent and its `ETag`, sent back as `If-None-Match` so an
/// unchanged manifest comes back as `304 Not Modified`.
#[derive(Default)]
struct ManifestCache {
    url: String,
    etag: Option<String>,
    body: Option<String>,
}

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3600);

fn manifest_timeout() -> Duration {
    #[cfg(debug_assertions)]
    if super::build_channel() == "local"
        && let Some(ms) = feed::env("OPENCODE_RUNE_MANIFEST_TIMEOUT_MS").and_then(|s| s.parse::<u64>().ok())
    {
        return Duration::from_millis(ms.max(50));
    }
    MANIFEST_TIMEOUT
}

impl Engine {
    pub fn new(facts: Facts) -> Self {
        let rollout_bucket = load_or_create_rollout_bucket();
        Engine {
            facts,
            rollout_bucket,
            found: Mutex::new(None),
            cache: Mutex::new(ManifestCache::default()),
            agent: OnceLock::new(),
            builtin_agent: OnceLock::new(),
            #[cfg(debug_assertions)]
            loopback_agent: OnceLock::new(),
        }
    }

    /// `<app>/<channel>/<version>/desktop`: the app, the wire channel (`latest` for stable on
    /// `opencode.ai/update`, otherwise `self.facts.channel`), its version, and the desktop client
    /// tag (e.g. `opencode/dev/0.0.0-dev-171/desktop` or `opencode/latest/1.2.3/desktop`), kept
    /// verbatim for Electron/release-analytics compatibility while unified `opencode.ai/update`
    /// requests also pass `?current=<version>` for `minimum`-version stepping.
    fn user_agent(&self) -> String {
        let channel = protocol::wire_channel(&self.facts.service, &self.facts.channel);
        format!("{}/{}/{}/{}", protocol::APP_NAME, channel, self.facts.version, protocol::UPDATE_NAME)
    }

    /// The manifest's text: fresh, or the cached one when the service answers 304.
    fn fetch_manifest(&self, url: &str) -> Result<String, String> {
        let (etag_header, retired_cache) = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache.url != url {
                let prev = std::mem::replace(
                    &mut *cache,
                    ManifestCache { url: url.to_owned(), ..ManifestCache::default() },
                );
                (None, Some(prev))
            } else {
                let etag = cache.body.as_ref().and(cache.etag.as_ref()).cloned();
                (etag, None)
            }
        };
        drop(retired_cache);
        let timeout = manifest_timeout();
        let user_agent = self.user_agent();
        let mut resp = self.call(feed::requires_https(url), |agent| {
            let mut request = agent.get(url).header("User-Agent", &user_agent).header("Accept", "application/json");
            if let Some(etag) = etag_header.as_deref() {
                request = request.header("If-None-Match", etag);
            }
            request.config().timeout_global(Some(timeout)).build().call()
        })
        .map_err(|e| e.to_string())?;
        match resp.status().as_u16() {
            304 => {
                let body = {
                    let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                    if cache.url == url { cache.body.clone() } else { None }
                };
                body.ok_or_else(|| "HTTP 304 for a manifest never received".to_owned())
            }
            200..300 => {
                let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty() && !v.chars().any(char::is_control));
                let text = resp.body_mut().with_config().limit(MAX_MANIFEST_BYTES).read_to_string().map_err(|e| format!("could not read manifest: {e}"))?;
                let prev = {
                    let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                    std::mem::replace(
                        &mut *cache,
                        ManifestCache { url: url.to_owned(), etag, body: Some(text.clone()) },
                    )
                };
                drop(prev);
                Ok(text)
            }
            status => Err(format!("HTTP {status}")),
        }
    }

    /// `send` through an agent with the operating system's certificate check; when that check
    /// refuses the server (or the handshake fails), once more with the root list compiled into the
    /// app, the one every build before `net_trust` checked with alone. An update check must never
    /// fail where the build before it passed: a build that can't verify its feed could never fetch
    /// the build that repairs it.
    fn call<T>(&self, https_only: bool, send: impl Fn(&ureq::Agent) -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
        match send(self.agent(https_only, false)) {
            Err(e) if net_trust::is_certificate_refusal(&e) => {
                eprintln!("updater: the system's certificate check refused the update server ({e}); trying the built-in root list");
                send(self.agent(https_only, true))
            }
            other => other,
        }
    }

    fn agent(&self, https_only: bool, builtin: bool) -> &ureq::Agent {
        #[cfg(debug_assertions)]
        if !https_only {
            return self.loopback_agent.get_or_init(|| {
                let cfg = net_trust::with_external_buffers(net_trust::agent_config())
                    .http_status_as_error(false)
                    .https_only(false)
                    .max_redirects(0)
                    .proxy(None);
                #[cfg(not(target_arch = "wasm32"))]
                let cfg = cfg.max_idle_connections(1).max_idle_connections_per_host(1);
                net_trust::build_agent(cfg.build())
            });
        }
        #[cfg(not(debug_assertions))]
        let _ = https_only;
        if builtin {
            self.builtin_agent.get_or_init(|| {
                let cfg = net_trust::with_external_buffers(net_trust::builtin_agent_config())
                    .http_status_as_error(false)
                    .https_only(true);
                #[cfg(not(target_arch = "wasm32"))]
                let cfg = cfg.max_idle_connections(1).max_idle_connections_per_host(1);
                net_trust::build_agent(cfg.build())
            })
        } else {
            self.agent.get_or_init(|| {
                let cfg = net_trust::with_external_buffers(net_trust::agent_config())
                    .http_status_as_error(false)
                    .https_only(true);
                #[cfg(not(target_arch = "wasm32"))]
                let cfg = cfg.max_idle_connections(1).max_idle_connections_per_host(1);
                net_trust::build_agent(cfg.build())
            })
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    fn open_stream(&self, url: &str, label: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
        if !feed::allowed_update_url(url) {
            return Err("refusing insecure download URL".into());
        }
        let user_agent = self.user_agent();
        let resp = self.call(feed::requires_https(url), |agent| {
            agent
                .get(url)
                .header("User-Agent", &user_agent)
                .config()
                .timeout_global(Some(DOWNLOAD_TIMEOUT))
                .build()
                .call()
        })
        .map_err(|e| format!("{label} download failed: {e}"))?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            return Err(format!("{label} download returned HTTP {code}"));
        }
        Ok(resp)
    }

    /// The release to install, or `None` when a valid manifest for this platform names no newer
    /// build to install. Prefers the `<target>-zst` (`.tar.zst`) entry when published and falls
    /// back to `<target>` (`.zip`). Any missing, unreachable or malformed manifest, or one without
    /// a matching target, fails the check instead of claiming the install is up to date.
    pub fn check(&self) -> Result<Option<String>, String> {
        Ok(self.check_targets(feed::preferred_targets())?.map(|f| f.version))
    }

    /// [`Engine::check`] for a single exact release target `target_name`.
    pub fn check_target(&self, target_name: &str) -> Result<Option<Found>, String> {
        self.check_targets(&[target_name])
    }

    /// [`Engine::check`] selecting the first present target in `target_names`.
    pub fn check_targets(&self, target_names: &[&str]) -> Result<Option<Found>, String> {
        let url = protocol::manifest_url(&self.facts.service, &self.facts.channel, Some(&self.facts.version));
        let fail = |why: &str| -> String {
            eprintln!("updater: check failed ({url}): {why}");
            opencode_i18n::t!("rune.updater.checkFailed").into()
        };
        if !feed::allowed_update_url(&url) {
            return Err(fail("refusing insecure manifest URL"));
        }
        let text = self.fetch_manifest(&url).map_err(|e| fail(&e))?;
        let manifest = protocol::parse_manifest_targets(&text, &url, target_names).map_err(|e| fail(&e))?;
        let installed = read_installed_sha(&self.facts.version);
        let decision = protocol::decide(&manifest, &self.facts.channel, &self.facts.version, installed.as_deref(), self.rollout_bucket).map_err(|e| fail(&e))?;
        let found = match decision {
            Decision::Install { version, target, fallback } => Some(Found { version, target, fallback }),
            Decision::NoTarget => {
                let wanted = target_names.join(" or ");
                return Err(fail(&format!("manifest for {} has no target {wanted}", manifest.release.version)));
            }
            Decision::UpToDate | Decision::RolloutDeferred { .. } => None,
        };
        let next = found.clone();
        let prev = {
            let lock = self.found.lock();
            if let Ok(mut slot) = lock {
                std::mem::replace(&mut *slot, next)
            } else {
                None
            }
        };
        drop(prev);
        Ok(found)
    }

    pub fn found(&self) -> Option<Found> {
        self.found.lock().ok()?.clone()
    }

    /// Downloads `target` to `archive`, checking its size and SHA-256 against the manifest's;
    /// `progress` hears the bytes so far and the total. Used for legacy `.zip` fallback.
    pub fn download_target(&self, target: &Target, archive: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
        self.fetch_blob(&target.url, target.size, &target.sha256, "archive", archive, progress)
    }

    /// Streams `target` through [`VerifiedBodyReader`] directly into an already-opened file handle,
    /// invoking `on_chunk(file, chunk_offset, chunk_len)` after each write (e.g. Linux
    /// `sync_file_range` writeback) and finalizing with exact size + SHA-256 + `sync_data`,
    /// avoiding temp copies and path-based TOCTOU races.
    #[cfg(target_os = "linux")]
    pub(crate) fn download_target_streaming(
        &self,
        target: &Target,
        dest: &mut std::fs::File,
        progress: &dyn Fn(u64, u64),
        on_chunk: &mut dyn FnMut(&std::fs::File, u64, u64),
    ) -> Result<(), String> {
        let mut resp = self.open_stream(&target.url, "archive")?;
        let mut verified = VerifiedBodyReader::new(
            resp.body_mut().as_reader(),
            target.size,
            &target.sha256,
            "archive",
            progress,
        );
        let mut buf = vec![0u8; 64 * 1024];
        let mut offset: u64 = 0;
        loop {
            let n = match verified.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("archive download interrupted: {e}")),
            };
            dest.write_all(&buf[..n]).map_err(|e| format!("disk write failed: {e}"))?;
            on_chunk(dest, offset, n as u64);
            offset = offset.saturating_add(n as u64);
        }
        verified.finish()?;
        dest.sync_data().map_err(|e| format!("sync failed: {e}"))?;
        Ok(())
    }

    /// Downloads the last check's primary archive to `archive`, checking its size and SHA-256
    /// against the manifest's; `progress` hears the bytes so far and the total.
    pub fn download(&self, archive: &Path, progress: &dyn Fn(u64, u64)) -> Result<Found, String> {
        let found = self.found().ok_or_else(|| "No update to download".to_owned())?;
        self.download_target(&found.target, archive, progress)?;
        Ok(found)
    }

    /// Selects a matching binary delta patch for `target` against the currently running install.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn matching_patch(&self, target: &Target) -> Option<Patch> {
        let installed = read_installed_sha(&self.facts.version);
        target.select_patch(installed.as_deref(), &self.facts.version).cloned()
    }

    /// Direct download URL for `target_slug` on this engine's feed and channel.
    ///
    /// On unified `opencode.ai/update` feeds, includes `?current=<version>` so external browser
    /// downloads (which do not send the updater's `User-Agent`) still honor `minimum` stepping.
    pub fn artifact_url(&self, target_slug: &str) -> String {
        protocol::artifact_url(&self.facts.service, &self.facts.channel, target_slug, Some(&self.facts.version))
    }

    /// Validates an external update URL and records it for the harness; `Ok(None)` if recorded.
    pub fn preflight_external_url(raw: &str) -> Result<Option<&str>, String> {
        let url = raw.trim();
        if !feed::allowed_update_url(url) || !browser_policy::is_safe_os_external_url(url) {
            return Err("Refusing unsafe update URL".into());
        }
        Ok((!harness_log::record("openExternal", &[("url", url)])).then_some(url))
    }

    /// Stages `found`: verified staged-base `ocpatch-v1` delta -> running-install delta ->
    /// primary full archive -> legacy `.zip` fallback.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn stage_found<T>(
        &self,
        found: &Found,
        staged_base: Option<DeltaBase<'_>>,
        running_root: &Path,
        stage_one: impl Fn(&Target, Option<(&Patch, &Path)>) -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(base) = staged_base
            && let Some(patch) = found.target.select_patch(Some(base.sha256), base.version)
        {
            match stage_one(&found.target, Some((patch, base.root))) {
                Ok(staged) => return Ok(staged),
                Err(why) => eprintln!("updater: staged-base delta patch failed ({why}); trying running install or full archive"),
            }
        }
        let primary = match self.matching_patch(&found.target) {
            Some(patch) => stage_one(&found.target, Some((&patch, running_root))).or_else(|why| {
                eprintln!("updater: delta patch failed ({why}); falling back to full archive");
                stage_one(&found.target, None)
            }),
            None => stage_one(&found.target, None),
        };
        match primary {
            Ok(staged) => Ok(staged),
            Err(primary_err) if found.target.format == ArchiveFormat::TarZst => {
                let Some(fallback) = found.fallback.as_ref().filter(|fb| fb.format == ArchiveFormat::Zip) else {
                    return Err(primary_err);
                };
                eprintln!("updater: tar.zst staging failed ({primary_err}); retrying with legacy zip fallback");
                stage_one(fallback, None)
            }
            Err(err) => Err(err),
        }
    }

    /// Streams `patch` directly from HTTP through [`VerifiedBodyReader`] into
    /// [`update_delta::apply_patch_reader_with`] (zero temp `.ocpatch` on disk), verifies exact
    /// size & SHA-256 before `verify(out_dir)` runs, and logs delta and copy-on-write statistics.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[allow(clippy::too_many_arguments)]
    pub fn download_and_apply_delta(
        &self,
        version: &str,
        patch: &Patch,
        target: &Target,
        source_dir: &Path,
        out_dir: &Path,
        clone_file: Option<update_delta::CloneFileFn<'_>>,
        report: Report<'_>,
        verify: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<update_delta::ApplyStats, String> {
        let mut resp = self.open_stream(&patch.url, "delta patch")?;
        let download_done = std::cell::Cell::new(false);
        let on_download = |done: u64, total: u64| {
            report(StagePhase::Downloading { delta: true }, done, total);
            if total > 0 && done >= total {
                download_done.set(true);
            }
        };
        let mut verified = VerifiedBodyReader::new(
            resp.body_mut().as_reader(),
            patch.size,
            &patch.sha256,
            "delta patch",
            &on_download,
        );
        let mut on_progress = |done: u64, total: u64| {
            if download_done.get() {
                report(StagePhase::Patching, done, total);
            }
        };
        let hooks = update_delta::ApplyHooks { on_progress: Some(&mut on_progress), clone_file };
        let stats = update_delta::apply_patch_reader_with(
            source_dir,
            &mut verified,
            out_dir,
            Some(&patch.from_sha256),
            Some(&target.sha256),
            hooks,
        )?;
        verified.finish()?;
        report(StagePhase::Verifying, 0, 0);
        verify(out_dir)?;
        eprintln!(
            "updater: applied delta for {version} ({} bytes vs {} full; {} copied, {} cloned, {} patched, {} replaced; {} cow_reused, {} written)",
            patch.size,
            target.size,
            stats.copied_files,
            stats.cloned_files,
            stats.patched_files,
            stats.replaced_files,
            stats.cow_reused_bytes,
            stats.written_bytes,
        );
        Ok(stats)
    }

    /// Streams `.tar.zst` archives directly from HTTP into `dirs.1` through [`VerifiedBodyReader`]
    /// (zero temp archive on disk) or falls back to disk-buffered `update.zip` for legacy `.zip`
    /// targets; `report` hears download/unpack progress (the caller reports its own verification).
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn download_and_unpack_archive(
        &self,
        version: &str,
        target: &Target,
        dirs: (&Path, &Path),
        symlinks: bool,
        report: Report<'_>,
        unpack_zip: impl FnOnce(&Path, &Path) -> Result<(), String>,
    ) -> Result<(), String> {
        match target.format {
            ArchiveFormat::TarZst => {
                let mut resp = self.open_stream(&target.url, "archive")?;
                let on_download = |done: u64, total: u64| report(StagePhase::Downloading { delta: false }, done, total);
                let mut verified = VerifiedBodyReader::new(
                    resp.body_mut().as_reader(),
                    target.size,
                    &target.sha256,
                    "archive",
                    &on_download,
                );
                tar_zst::unpack_reader_with(
                    &mut verified,
                    dirs.1,
                    tar_zst::Policy { symlinks, ..Default::default() },
                    tar_zst::Hooks::default(),
                )
                .map_err(|e| e.to_string())?;
                verified.finish()?;
                eprintln!("updater: streamed {version} ({} bytes, SHA-256 {} matches)", target.size, target.sha256);
                Ok(())
            }
            ArchiveFormat::Zip => {
                let archive = dirs.0.join("update.zip");
                self.download_target(target, &archive, &|done, total| report(StagePhase::Downloading { delta: false }, done, total))?;
                eprintln!("updater: downloaded {version} ({} bytes, SHA-256 {} matches)", target.size, target.sha256);
                report(StagePhase::Unpacking, 0, 0);
                unpack_zip(&archive, dirs.1)?;
                std::fs::remove_file(&archive).ok();
                Ok(())
            }
        }
    }

    fn fetch_blob(&self, url: &str, expected_size: u64, expected_sha256: &str, label: &str, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
        let result = self.fetch_blob_inner(url, expected_size, expected_sha256, label, dest, progress);
        if result.is_err() {
            std::fs::remove_file(dest).ok();
        }
        result
    }

    fn fetch_blob_inner(&self, url: &str, expected_size: u64, expected_sha256: &str, label: &str, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
        if !feed::allowed_update_url(url) {
            return Err("refusing insecure download URL".into());
        }
        let user_agent = self.user_agent();
        let mut resp = self.call(feed::requires_https(url), |agent| {
            agent
                .get(url)
                .header("User-Agent", &user_agent)
                .config()
                .timeout_global(Some(DOWNLOAD_TIMEOUT))
                .build()
                .call()
        })
        .map_err(|e| format!("{label} download failed: {e}"))?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            return Err(format!("{label} download returned HTTP {code}"));
        }
        let mut file = std::fs::File::create(dest).map_err(|e| format!("could not write {label}: {e}"))?;
        let mut reader = resp.body_mut().as_reader();
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut written: u64 = 0;
        progress(0, expected_size);
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("{label} download interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > expected_size {
                return Err(format!("downloaded {label} exceeded manifest size"));
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| format!("disk write failed: {e}"))?;
            progress(written, expected_size);
        }
        file.sync_all().map_err(|e| format!("sync failed: {e}"))?;
        if written != expected_size {
            return Err(format!("downloaded {written} bytes, expected {expected_size}"));
        }
        let digest = hex(&hasher.finalize());
        if digest != expected_sha256 {
            return Err(format!("update {label} SHA-256 mismatch"));
        }
        Ok(())
    }
}

/// Lowercase hex of `bytes`, one exact-size allocation instead of a `String` per byte.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

/// The updater's records, in the app's state (Desktop's updater plugin namespace): `ready` (the
/// staged version), `rune.rolloutBucket` (this install's 0-99 rollout seed) and
/// `rune.installedRelease` (`<version> <sha256>` of the release last staged). Read and written in
/// memory; the storage lands them behind.
pub const NAMESPACE: &str = "plugin.updater";

#[allow(clippy::disallowed_methods)]
fn load_or_create_rollout_bucket() -> u8 {
    if let Some(bucket) = opencode_platform::storage::read_json(NAMESPACE, "rune.rolloutBucket").and_then(|v| v.as_u64()).and_then(|b| u8::try_from(b).ok()).filter(|b| *b < 100) {
        return bucket;
    }
    let nanos = rune::time::SystemTime::now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let bucket = hasher.finalize()[0] % 100;
    opencode_platform::storage::write_json(NAMESPACE, "rune.rolloutBucket", &serde_json::json!(bucket));
    bucket
}

/// The SHA-256 of the archive the running build was installed from, when an update installed it:
/// the release last staged, if that's the version running now.
pub fn read_installed_sha(running_version: &str) -> Option<String> {
    let raw = opencode_platform::storage::read_json(NAMESPACE, "rune.installedRelease")?;
    let (ver, sha) = raw.as_str()?.split_once(' ')?;
    (ver == running_version && sha.len() == 64).then(|| sha.to_owned())
}

/// Probes whether `dir` accepts file creation and deletion by this process.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub fn probe_writable_dir(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(format!(".opencode-rune-update-probe-{}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map(drop)
        .and_then(|()| std::fs::remove_file(&probe))
}

/// Records the verified archive only after its bundle has reached the install path.
pub fn record_installed(version: &str, sha256: &str) {
    opencode_platform::storage::write_json(NAMESPACE, "rune.installedRelease", &serde_json::json!(format!("{version} {sha256}")));
}