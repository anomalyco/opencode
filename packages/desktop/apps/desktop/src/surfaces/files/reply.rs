//! Native actions for links in assistant Markdown. Follow the file plugin's resolve-link.ts
//! and browser policy; never reinterpret a remote session's paths on the client, never probe
//! UNC/mapped/subst/reparse paths before showing a menu, and never execute local files via the OS
//! default handler.
mod visibility;

pub(super) use visibility::active_non_file_tab_listed;
pub(crate) use visibility::visibility_stamp;

use crate::App;
use crate::surfaces::browser::links::{LinkOpen, LinkSource};
use crate::files::code_paths::{MediaProbe, reply_media_found};
use crate::files::{FilesHost, Link, links, video};
use crate::popup::{self, Item, Menu};
use browser_policy::{destination_origin, is_file_scheme};
use opencode_i18n::t;
use rune::{PointerPress, Tx};

fn resolve_session<'a>(app: &'a App, session: Option<&'a str>) -> Option<&'a str> {
    session.filter(|s| !s.is_empty()).or_else(|| app.active_session_id())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetMode {
    /// Display-only pre-check (`media_preview`): zero disk/network I/O. Reads only already-cached
    /// pinned roots (falling back to pure lexical root safety when uncached) without probing the file.
    Display,
    /// Play-click resolution (`try_load_media`): uses any cached pinned root or resolves an
    /// uncached workspace root through pre-probe mount-protected `resolve_local_media_workspace_root`
    /// before any `openat`, then verifies the file (including `file://` links)
    /// via `verify_local_regular_file` / `verify_local_regular_file_within_root`.
    MediaClick,
    /// Strict right-click context menu (`menu`): verifies the full local path before offering actions.
    StrictMenu,
}

enum LocalRoot {
    Unpinned,
    Pinned(String),
    Broad,
}

impl LocalRoot {
    fn pinned(&self) -> Option<&str> {
        match self {
            Self::Pinned(root) => Some(root),
            Self::Unpinned | Self::Broad => None,
        }
    }

    fn broad_if_safe(raw_dir: &str) -> Self {
        if browser_policy::safe_local_reveal_path(raw_dir).is_some() { Self::Broad } else { Self::Unpinned }
    }
}

struct ResolvedTarget {
    dir: String,
    root: LocalRoot,
    link: Link,
}

fn target(app: &App, session: Option<&str>, href: &str, mode: TargetMode) -> Option<ResolvedTarget> {
    if browser_policy::is_raw_unc_href(href) {
        return None;
    }
    let is_code_link = href.starts_with(opencode_ui::style::CODE_LINK);
    let href = href.strip_prefix(opencode_ui::style::CODE_LINK).unwrap_or(href).trim();
    let raw_dir = super::app_link_directory(app, resolve_session(app, session)?);
    let remote = is_remote_session(app, session);
    let home = app.home_directory();
    let root = if app.can_reveal_outside() && !remote {
        match mode {
            TargetMode::Display | TargetMode::MediaClick => match app.cached_pinned_local_root_status(&raw_dir) {
                Some(browser_policy::LocalWorkspaceRoot::Safe(phys)) => LocalRoot::Pinned(phys),
                Some(browser_policy::LocalWorkspaceRoot::Home | browser_policy::LocalWorkspaceRoot::Broad) => {
                    LocalRoot::broad_if_safe(&raw_dir)
                }
                Some(browser_policy::LocalWorkspaceRoot::Unsafe) => LocalRoot::Unpinned,
                None => {
                    let home_opt = (!home.is_empty()).then_some(&*home);
                    match browser_policy::classify_workspace_root(&raw_dir, home_opt) {
                        browser_policy::WorkspaceRootSafety::Safe if mode == TargetMode::Display => {
                            if browser_policy::safe_local_reveal_path(&raw_dir).is_some() {
                                LocalRoot::Pinned(raw_dir.clone())
                            } else {
                                LocalRoot::Unpinned
                            }
                        }
                        browser_policy::WorkspaceRootSafety::Safe => {
                            browser_policy::resolve_local_media_workspace_root(&raw_dir, home_opt)
                                .map_or(LocalRoot::Unpinned, LocalRoot::Pinned)
                        }
                        browser_policy::WorkspaceRootSafety::Home | browser_policy::WorkspaceRootSafety::Broad => {
                            LocalRoot::broad_if_safe(&raw_dir)
                        }
                        browser_policy::WorkspaceRootSafety::Invalid => LocalRoot::Unpinned,
                    }
                }
            },
            TargetMode::StrictMenu => app.pinned_local_root(&raw_dir).map_or(LocalRoot::Unpinned, LocalRoot::Pinned),
        }
    } else {
        LocalRoot::Pinned(raw_dir.clone())
    };
    // Inline code links carry raw paths, not URL-encoded Markdown hrefs: keep literal `#`, `?`,
    // `%XX`, and POSIX backslashes verbatim for paired-machine paths (`opencode#68381`).
    if is_code_link {
        let (path, lines) = crate::files::code_paths::path_line_suffix(href);
        if opencode_kit::machine_path::is_machine_path(path) {
            let dir = root.pinned().map_or(raw_dir, str::to_owned);
            let root = match root {
                LocalRoot::Pinned(phys) => LocalRoot::Pinned(phys),
                LocalRoot::Unpinned | LocalRoot::Broad => LocalRoot::Unpinned,
            };
            return Some(ResolvedTarget { dir, root, link: Link::Machine { path: path.to_owned(), lines } });
        }
    }
    let file_path = if is_file_scheme(href) {
        // The menu verifies the entire path below, for both workspace and external files.
        Some(browser_policy::local_file_path(href)?)
    } else {
        None
    };
    let mut link = links::classify(href, "", &raw_dir, &home);
    if matches!(link, Link::Outside { .. })
        && let Some(phys) = root.pinned()
        && phys != raw_dir.as_str()
    {
        let phys_link = links::classify(href, "", phys, &home);
        if matches!(phys_link, Link::Inside { .. }) {
            link = phys_link;
        }
    }
    #[cfg(target_os = "macos")]
    if matches!(link, Link::Outside { .. })
        && let Some(ref decoded) = file_path
        && let Some(phys) = root.pinned()
    {
        for alias in ["/tmp", "/var", "/etc"] {
            if let Some(rest) = decoded.strip_prefix(alias)
                && rest.starts_with('/')
            {
                let norm = format!("/private{alias}{rest}");
                let alias_link = links::classify(&norm, "", phys, &home);
                if matches!(alias_link, Link::Inside { .. }) {
                    link = alias_link;
                }
                break;
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = file_path;
    let dir = root.pinned().map_or(raw_dir, str::to_owned);
    Some(ResolvedTarget { dir, root, link })
}

fn web_url(href: &str) -> bool {
    destination_origin(href).is_some()
}

pub(crate) fn is_remote_session(app: &App, session: Option<&str>) -> bool {
    let non_local = app.live_server().is_some_and(|s| !s.is_local());
    #[cfg(not(target_arch = "wasm32"))]
    let non_sidecar = !crate::servers::runtime::is_local_sidecar(&app.browser_server_for_session(resolve_session(app, session)));
    #[cfg(target_arch = "wasm32")]
    let non_sidecar = {
        let _ = session;
        false
    };
    non_local || non_sidecar
}

fn display_local_path(clean: String) -> String {
    if cfg!(windows) {
        clean.replace('/', "\\")
    } else {
        clean
    }
}

fn is_audio_file(path: &str) -> bool {
    const AUDIO: [&str; 7] = ["mp3", "wav", "ogg", "opus", "m4a", "aac", "flac"];
    opencode_kit::path::basename(path)
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && AUDIO.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn is_playable_media(path: &str, allow_audio: bool) -> bool {
    video::is_video(path) || (allow_audio && is_audio_file(path))
}

/// The path a Play control shows for `href`, and how to check its file is there, both decided
/// from the text alone.
/// Whether a video or audio file has to be reached through the server rather than read where it
/// lies. The browser build has no filesystem of its own — every workspace file lives on the
/// server it is paired with, so it behaves as a remote session even when that server is local.
fn media_via_server(app: &App, session: Option<&str>) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, session);
        true
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        is_remote_session(app, session)
    }
}

fn media_preview(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Option<(String, MediaProbe)> {
    let resolved = target(app, session, href, TargetMode::Display)?;
    let remote = media_via_server(app, session);
    match resolved.link {
        // A machine's file streams through the server as a remote session's does.
        Link::Inside { path, .. } | Link::Machine { path, .. } if is_playable_media(&path, allow_audio) => {
            if remote || crate::files::data::is_machine_file(&path) {
                let unsafe_char = path.chars().any(|c| {
                    let n = c as u32;
                    c.is_control()
                        || matches!(n, 0x7f..=0x9f | 0x061c | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060 | 0x2066..=0x2069 | 0xfeff)
                });
                if browser_policy::is_raw_unc_href(&path) || unsafe_char {
                    return None;
                }
                Some((path.clone(), MediaProbe::Listed { directory: resolved.dir, path }))
            } else {
                match resolved.root {
                    LocalRoot::Pinned(root) => {
                        // Pure lexical pre-check using any already-cached `pinned_local_root` (zero
                        // disk/SMB/autofs I/O on display); full `verify_local_regular_file_within_root`
                        // runs in `load_video` / `load_media` only when clicked.
                        let abs = opencode_kit::path::absolute(&root, &path);
                        let shown = browser_policy::safe_local_reveal_path(&abs).map(display_local_path)?;
                        Some((shown, MediaProbe::Within { root, path }))
                    }
                    LocalRoot::Broad if app.can_open_in() => {
                        // Home/broad local roots are not pinned for browser HTML previews, so treat
                        // media inside them like `Link::Outside`: lexical pre-check on display
                        // (zero disk/network I/O) and click-time `verify_local_regular_file` in
                        // `load_video` / `load_media`.
                        let abs = opencode_kit::path::absolute(&resolved.dir, &path);
                        let shown = browser_policy::safe_local_reveal_path(&abs).map(display_local_path)?;
                        Some((shown, MediaProbe::Outside { path: abs }))
                    }
                    LocalRoot::Broad | LocalRoot::Unpinned => None,
                }
            }
        }
        Link::Outside { path, .. } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
            // Pure lexical pre-check on display (zero disk/SMB/autofs I/O); full
            // `verify_local_regular_file` runs in `load_video` / `load_media` only when clicked.
            let shown = browser_policy::safe_local_reveal_path(&path).map(display_local_path)?;
            Some((shown, MediaProbe::Outside { path }))
        }
        _ => None,
    }
}

/// Decides on reply display whether a standalone video link shows a click-to-load play control.
/// **No video in a reply ever loads without a user click** (neither inside-workspace nor
/// outside-workspace), keeping cloned-repo bytes out of in-process OS demuxers/decoders until
/// clicked. Returns the real sanitized display path shown on the control with zero disk or
/// network I/O on display. `http(s)` video links stay ordinary links and open in the browser pane.
pub(crate) fn video(app: &App, session: &str, href: &str) -> Option<String> {
    media_preview(app, Some(session), href, false).map(|(shown, _)| shown)
}

#[cfg(target_arch = "wasm32")]
type CandidatePathsFn = fn(Option<&str>, &str, Option<&str>, bool) -> Vec<String>;

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// Set by `media_sources` (in `media_lightbox`) right before invoking
    /// `WorkspaceCodeModule::reply_media_sources` so `media_sources_impl` (in `workspace_code`)
    /// keeps no static edge to `session_view::media::parse::candidate_paths`.
    static CANDIDATE_PATHS: std::cell::Cell<Option<CandidatePathsFn>> = const { std::cell::Cell::new(None) };
}

/// The display path of each video or audio file a gallery names in inline code, as (path, folder
/// hint) (`opencode#68464`): the first of its `folder` and project-lookup candidates that has a
/// file. Official reads each candidate and shows what it could read, so a path that names
/// nothing, such as one an agent only announces, shows nothing
/// (`packages/session-ui/src/components/markdown-image.ts`). No clip loads before its Play is
/// clicked here, so the candidates are checked instead, on a worker and without reading a byte of
/// them (`code_paths::reply_media_found`); a tile shows once one answers yes. The view itself
/// touches neither disk nor network.
pub(crate) fn media_sources(app: &App, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
    if let Some(m) = super::split::ready_module(app) {
        #[cfg(target_arch = "wasm32")]
        CANDIDATE_PATHS.set(Some(session_view::media::parse::candidate_paths));
        return (m.reply_media_sources)(app, session, files, lookup);
    }
    if files.is_empty() { return Vec::new(); }
    if let Some(sid) = resolve_session(app, Some(session)) {
        let dir = super::app_link_directory(app, sid);
        let has_probe = files.iter().any(|&(path, folder)| {
            session_view::media::parse::candidate_paths(Some(&dir), path, folder, lookup)
                .into_iter()
                .any(|cand| media_preview(app, Some(sid), &cand, true).is_some())
        });
        if has_probe && (app.live() || cfg!(not(target_arch = "wasm32"))) {
            super::split::request_load_from_render(app, false);
        }
    }
    vec![None; files.len()]
}

pub(crate) fn media_sources_impl(app: &App, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
    let Some(sid) = resolve_session(app, Some(session)) else { return vec![None; files.len()] };
    #[cfg(target_arch = "wasm32")]
    let Some(candidate_paths) = CANDIDATE_PATHS.get() else { return vec![None; files.len()] };
    let dir = super::app_link_directory(app, sid);
    // Each file's candidates in the order its load tries them, with the path its tile shows.
    let mut shown: Vec<Vec<(String, String)>> = Vec::with_capacity(files.len());
    let mut probes = Vec::new();
    for &(path, folder) in files {
        let mut cands = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        let candidates = session_view::media::parse::candidate_paths(Some(&dir), path, folder, lookup);
        #[cfg(target_arch = "wasm32")]
        let candidates = candidate_paths(Some(&dir), path, folder, lookup);
        for cand in candidates {
            if let Some((display, probe)) = media_preview(app, Some(sid), &cand, true) {
                if !probes.iter().any(|(key, _)| *key == cand) {
                    probes.push((cand.clone(), probe));
                }
                cands.push((cand, display));
            }
        }
        shown.push(cands);
    }
    let found = reply_media_found(app, sid, probes);
    shown
        .into_iter()
        .map(|cands| cands.into_iter().find(|(cand, _)| found.contains(cand)).map(|(_, display)| display))
        .collect()
}

/// Moves when an answer [`media_sources`] gave for `session` may have changed.
pub(crate) fn media_version(app: &App, session: &str) -> u64 {
    super::split::ready_module(app).map_or(0, |m| {
        resolve_session(app, Some(session)).map_or(0, |sid| (m.reply_versions)(app, sid).1.wrapping_add(1))
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn keep_reply_temp_media(temp: opencode_kit::client::TempMediaFile) -> Option<String> {
    use std::collections::VecDeque;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<VecDeque<opencode_kit::client::TempMediaFile>>> = OnceLock::new();
    let path = temp.path_str()?.to_owned();
    let mut guard = CACHE.get_or_init(|| Mutex::new(VecDeque::new())).lock().unwrap_or_else(|e| e.into_inner());
    guard.push_back(temp);
    while guard.len() > 16 {
        guard.pop_front();
    }
    Some(path)
}

enum LoadMediaError {
    NotFound(String),
    Other(String),
}

impl LoadMediaError {
    fn into_message(self) -> String {
        match self {
            Self::NotFound(msg) | Self::Other(msg) => msg,
        }
    }
}

fn from_local_path_error(err: browser_policy::LocalPathError) -> LoadMediaError {
    match err {
        browser_policy::LocalPathError::NotFound => LoadMediaError::NotFound(t!("rune.files.link.notFound").to_owned()),
        browser_policy::LocalPathError::OutsideRoot => LoadMediaError::Other(t!("rune.files.link.outside").to_owned()),
        other => LoadMediaError::Other(other.to_string()),
    }
}

/// Verifies and resolves a reply media target strictly on an explicit user click on the Play
/// control:
/// - `Link::Inside`: on local sessions with a pinned workspace root, verifies via
///   `browser_policy::verify_local_regular_file_within_root` against that physical root (allowing
///   local symlinks/junctions whose canonical regular-file target stays inside the workspace,
///   including `/tmp`/`/var` workspaces, while blocking escapes, UNC, network mounts, autofs, and
///   non-regular files). On local `$HOME`/broad sessions (which are intentionally not pinned for
///   HTML preview confinement), falls back to the same `browser_policy::verify_local_regular_file`
///   check as `Link::Outside` when `app.can_open_in()` is true. On remote servers, streams via
///   `video::source` or downloads via `Authorization` headers (never `auth_token` in a URL).
/// - `Link::Machine`: a machine's file, streamed or downloaded through the server's machine route
///   as a remote session's file is.
/// - `Link::Outside` (local sessions only): verifies via
///   `browser_policy::verify_local_regular_file` (local fixed/removable drive or `MNT_LOCAL`,
///   allowing local symlinks/junctions to a local regular file while blocking UNC,
///   mapped/`subst`-to-UNC, network mounts, autofs, and device/FIFO/special files).
///
/// `rune::video` and the underlying OS media players (`AVURLAsset` on macOS and Media Foundation
/// on Windows) accept a canonical filesystem path rather than an open file descriptor or handle,
/// so returning the verified canonical local regular file path here is the playback boundary.
#[cfg(not(target_arch = "wasm32"))]
struct AuthMediaCandidate {
    req: String,
    ext: String,
    is_audio: bool,
    is_machine: bool,
    machine_path: String,
}

#[cfg(not(target_arch = "wasm32"))]
enum DownloadedReplyMedia {
    Stream(String),
    Temp(opencode_kit::client::TempMediaFile),
}

enum MediaResolution {
    Ready(String),
    #[cfg(not(target_arch = "wasm32"))]
    AuthDownload(AuthMediaCandidate),
    /// wasm32: the bytes still have to be read, and a browser request can only run inside a rune
    /// task. The caller starts that work and completes the clip when it lands.
    #[cfg(target_arch = "wasm32")]
    AsyncBlob { req: String, mime: &'static str },
}

/// Resolves a video or audio file that has to be read through the server it lives on, rather
/// than from the local filesystem. Used for remote sessions, machine files and the browser build.
fn load_via_server(
    app: &App,
    dir: &str,
    path: &str,
    is_audio: bool,
    is_machine: bool,
) -> Result<MediaResolution, LoadMediaError> {
    match app.live_server() {
        Some(srv) if srv.has_auth() => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let (req, ext) = video::remote_read_request(dir, path);
                Ok(MediaResolution::AuthDownload(AuthMediaCandidate {
                    req,
                    ext,
                    is_audio,
                    is_machine,
                    machine_path: path.to_owned(),
                }))
            }
            #[cfg(target_arch = "wasm32")]
            {
                // The browser media element cannot send an Authorization header, and stream_url
                // deliberately refuses password-protected servers. The bytes are read through the
                // authenticated API instead and handed to the player as a blob URL, which is
                // same-origin and needs no credentials. A browser fetch may only run inside a rune
                // task, so this returns the request to run rather than running it.
                let _ = srv;
                let (req, _ext) = video::remote_read_request(dir, path);
                Ok(MediaResolution::AsyncBlob {
                    req,
                    mime: if is_audio { "audio/mpeg" } else { "video/mp4" },
                })
            }
        }
        srv => video::source(srv, dir, path)
            .map(MediaResolution::Ready)
            .ok_or_else(|| LoadMediaError::NotFound(t!("rune.files.link.notFound").to_owned())),
    }
}

fn try_load_media(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Result<MediaResolution, LoadMediaError> {
    let Some(resolved) = target(app, session, href, TargetMode::MediaClick) else {
        return Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned()));
    };
    let remote = media_via_server(app, session);
    match resolved.link {
        Link::Inside { path, .. } | Link::Machine { path, .. } if is_playable_media(&path, allow_audio) => {
            let is_machine = crate::files::data::is_machine_file(&path);
            if remote || is_machine {
                return load_via_server(app, &resolved.dir, &path, is_audio_file(&path), is_machine);
            }
            match resolved.root {
                LocalRoot::Pinned(root) => {
                    let abs = opencode_kit::path::absolute(&root, &path);
                    browser_policy::verify_local_regular_file_within_root(&abs, &root)
                        .map(|verified| MediaResolution::Ready(verified.path))
                        .map_err(from_local_path_error)
                }
                LocalRoot::Broad if app.can_open_in() => {
                    let abs = opencode_kit::path::absolute(&resolved.dir, &path);
                    browser_policy::verify_local_regular_file(&abs)
                        .map(|verified| MediaResolution::Ready(verified.path))
                        .map_err(from_local_path_error)
                }
                LocalRoot::Broad | LocalRoot::Unpinned => {
                    Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned()))
                }
            }
        }
        Link::Outside { path, .. } if remote && is_playable_media(&path, allow_audio) => {
            // Outside the workspace, but still served by the machine the file lives on.
            let is_machine = crate::files::data::is_machine_file(&path);
            return load_via_server(app, &resolved.dir, &path, is_audio_file(&path), is_machine);
        }
        Link::Outside { path, .. } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
            browser_policy::verify_local_regular_file(&path)
                .map(|verified| MediaResolution::Ready(verified.path))
                .map_err(from_local_path_error)
        }
        _ => Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned())),
    }
}

/// Wraps fetched media bytes in a blob URL the browser media element can play without
/// credentials. The URL stays valid for the page lifetime, which is how long the clip is on screen.
#[cfg(target_arch = "wasm32")]
fn wasm_blob_url(bytes: &[u8], mime: &str) -> Option<String> {
    let array = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::new();
    parts.push(&array.buffer());
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(mime);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts).ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

/// wasm32: reads the authenticated media inside an async job, where a browser fetch can run, and
/// completes the clip once the bytes arrive. Mirrors the native spawn_auth_media_load.
#[cfg(target_arch = "wasm32")]
fn spawn_wasm_media_load(
    app: &App,
    kind: session_view::media::ClipKind,
    key: session_view::media::ClipKey,
    token: u64,
    href: String,
    req: String,
    mime: &'static str,
) {
    let srv = app.live_server().cloned();
    app.job_async(move |_srv| async move {
        let bytes = match srv {
            Some(s) => s.get_media_bytes(&req).await.ok(),
            None => None,
        };
        let outcome = bytes.and_then(|b| wasm_blob_url(&b, mime));
        Box::new(move |app: &mut App, tx: &mut Tx| {
            let applied = app.composer_ext.attach.store.finish_reply_media_load(kind, &key, token, href, outcome.clone());
            if applied && outcome.is_none() {
                crate::status_toast::fail(app, t!("rune.openIn.failed"), t!("rune.files.link.notFound"));
            }
            tx.instant();
        }) as crate::jobs::Apply
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_auth_media_load(
    app: &App,
    kind: session_view::media::ClipKind,
    key: session_view::media::ClipKey,
    token: u64,
    href: String,
    candidates: Vec<AuthMediaCandidate>,
    fallback_err: Option<String>,
) {
    let not_found = t!("rune.files.link.notFound").to_owned();
    app.job_async(move |srv| async move {
        let mut outcome: Option<DownloadedReplyMedia> = None;
        for cand in candidates {
            if cand.is_machine
                && !srv.is_p2p()
                && let Ok(ticket) = srv.machine_file_ticket(&cand.machine_path).await
                && srv.head_ticket(&ticket.url).is_some()
            {
                outcome = Some(DownloadedReplyMedia::Stream(ticket.url));
                break;
            }
            let download = if cand.is_audio {
                srv.download_audio_temp(&cand.req, &cand.ext)
            } else {
                srv.download_media_temp(&cand.req, &cand.ext)
            };
            if let Ok(temp) = download {
                outcome = Some(DownloadedReplyMedia::Temp(temp));
                break;
            }
        }
        Box::new(move |app: &mut App, tx: &mut Tx| {
            match outcome {
                Some(DownloadedReplyMedia::Stream(url)) => {
                    if app.composer_ext.attach.store.finish_reply_media_load(kind, &key, token, href, Some(url)) {
                        tx.instant();
                    }
                }
                Some(DownloadedReplyMedia::Temp(temp)) => {
                    let path = temp.path_str().map(str::to_owned);
                    let applied = app
                        .composer_ext
                        .attach
                        .store
                        .finish_reply_media_load(kind, &key, token, href, path.clone());
                    if applied && path.is_some() {
                        let _ = keep_reply_temp_media(temp);
                        tx.instant();
                    } else if applied {
                        crate::status_toast::fail(app, t!("rune.openIn.failed"), fallback_err.unwrap_or(not_found));
                        tx.instant();
                    }
                }
                None => {
                    if app.composer_ext.attach.store.finish_reply_media_load(kind, &key, token, href, None) {
                        crate::status_toast::fail(app, t!("rune.openIn.failed"), fallback_err.unwrap_or(not_found));
                        tx.instant();
                    }
                }
            }
        }) as crate::jobs::Apply
    });
}

pub(crate) fn load_video(
    app: &mut App,
    key: &session_view::media::ClipKey,
    token: u64,
    href: &str,
) -> session_view::media::ReplyMediaLoad {
    match try_load_media(app, Some(&key.0), href, false) {
        Ok(MediaResolution::Ready(src)) => session_view::media::ReplyMediaLoad::Ready(src),
        #[cfg(target_arch = "wasm32")]
        Ok(MediaResolution::AsyncBlob { req, mime }) => {
            spawn_wasm_media_load(app, session_view::media::ClipKind::Video, key.clone(), token, href.to_owned(), req, mime);
            session_view::media::ReplyMediaLoad::Pending
        }
        #[cfg(not(target_arch = "wasm32"))]
        Ok(MediaResolution::AuthDownload(cand)) => {
            spawn_auth_media_load(
                app,
                session_view::media::ClipKind::Video,
                key.clone(),
                token,
                href.to_owned(),
                vec![cand],
                None,
            );
            session_view::media::ReplyMediaLoad::Pending
        }
        Err(err) => {
            let _ = token;
            crate::status_toast::fail(app, t!("rune.openIn.failed"), err.into_message());
            session_view::media::ReplyMediaLoad::Failed
        }
    }
}

/// Verifies and resolves an inline-code video or audio target strictly on explicit user click
/// (`opencode#68464`), trying `folder` and project-lookup candidates in order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_media(
    app: &mut App,
    kind: session_view::media::ClipKind,
    key: &session_view::media::ClipKey,
    token: u64,
    path: &str,
    folder: Option<&str>,
    lookup: bool,
) -> session_view::media::ReplyMediaLoad {
    let sid = resolve_session(app, Some(&key.0)).map(str::to_owned);
    let dir = sid.as_deref().map(|id| super::app_link_directory(app, id));
    let mut best_err: Option<LoadMediaError> = None;
    #[cfg(not(target_arch = "wasm32"))]
    let mut auth_candidates: Vec<AuthMediaCandidate> = Vec::new();
    for cand in session_view::media::parse::candidate_paths(dir.as_deref(), path, folder, lookup) {
        match try_load_media(app, sid.as_deref(), &cand, true) {
            Ok(MediaResolution::Ready(src)) => return session_view::media::ReplyMediaLoad::Ready(src),
            #[cfg(target_arch = "wasm32")]
            Ok(MediaResolution::AsyncBlob { req, mime }) => {
                spawn_wasm_media_load(app, kind, key.clone(), token, cand, req, mime);
                return session_view::media::ReplyMediaLoad::Pending;
            }
            #[cfg(not(target_arch = "wasm32"))]
            Ok(MediaResolution::AuthDownload(dl)) => auth_candidates.push(dl),
            Err(err) => {
                // Keep the first specific policy/path refusal instead of letting later fallback
                // candidates overwrite it with a generic "not found" error.
                if best_err.is_none() || matches!((&best_err, &err), (Some(LoadMediaError::NotFound(_)), LoadMediaError::Other(_))) {
                    best_err = Some(err);
                }
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !auth_candidates.is_empty() {
        spawn_auth_media_load(
            app,
            kind,
            key.clone(),
            token,
            path.to_owned(),
            auth_candidates,
            best_err.map(LoadMediaError::into_message),
        );
        return session_view::media::ReplyMediaLoad::Pending;
    }
    let _ = (kind, token);
    if let Some(err) = best_err {
        crate::status_toast::fail(app, t!("rune.openIn.failed"), err.into_message());
    }
    session_view::media::ReplyMediaLoad::Failed
}

pub(crate) fn menu(app: &mut App, href: &str, press: PointerPress, tx: &mut Tx) -> bool {
    if web_menu(app, href, LinkSource::Chat, press, tx) {
        return true;
    }
    let menu = Menu::new(t!("ui.message.moreActions")).min_width(160.0);
    if !app.can_reveal_outside() { return false; }
    let Some(resolved) = target(app, None, href, TargetMode::StrictMenu) else { return false };
    let dir = resolved.dir;
    let path = match resolved.link {
        // `target` gives the pinned physical root, or the session's own directory where
        // `pinned_local_root` refused it: that pin enforces the browser HTML preview scope
        // (`is_safe_workspace_root`, official `packages/gui-plugins/src/browser/disk/preview-scope.ts`)
        // and refuses broad folders such as `$HOME`, where official still opens and reveals a
        // linked file (`packages/app/src/workspaces/files/model.tsx`), as `ops::ensure_file_loaded`
        // does for videos. `verify_local_path` below still walks every component of the file's
        // path (`O_NOFOLLOW`, local fixed drive / `MNT_LOCAL`), so a symlinked, UNC or network
        // root shows no file menu.
        Link::Inside { path, .. } => opencode_kit::path::absolute(&dir, &path),
        Link::Outside { path, .. } => path,
        _ => return false,
    };
    // Verify local fixed drive / MNT_LOCAL and zero reparse points BEFORE touching disk so
    // right-clicking a mapped drive, subst-to-UNC, junction, or autofs link never leaks credentials.
    let Ok(verified) = browser_policy::verify_local_path(&path) else { return false };
    let is_plain_dir = verified.is_dir
        && !browser_policy::is_macos_bundle(&verified.path)
        && !browser_policy::is_clsid_folder_name(&verified.path);
    let manager = crate::open_in::finder_label(app);
    let menu = if is_plain_dir {
        menu.item(Item::new("manager", t!("plugin.file.open.ariaLabel", app = manager)))
    } else if verified.is_file {
        // Open uses the same in-app routing as a click, even for files outside the project.
        menu.item(Item::new("open", t!("ui.sessionReview.openFile")))
            .item(Item::new("manager", t!("plugin.file.view.reveal", app = manager)))
    } else if verified.is_dir {
        menu.item(Item::new("manager", t!("plugin.file.view.reveal", app = manager)))
    } else {
        return false;
    };
    let reveal_path = verified.path;
    let open_href = href.to_owned();
    popup::open(app, menu, press, tx, move |app, id, tx| match id {
        Some("open") => app.open_reply_link(&open_href, tx),
        Some("manager") if is_plain_dir && app.can_open_in() => app.open_in_at(crate::open_in::FINDER, &reveal_path),
        Some("manager") => crate::open_in::reveal_abs(app, reveal_path),
        _ => {}
    });
    true
}

/// The menu for a right-clicked web link from `source` in the open session: Open link (where a
/// click opens it, per `Settings > Browser` (`Open links in`)), the other place where the pane can
/// take it, and Copy link. False, with no menu, for anything but an `http(s)` address.
pub(crate) fn web_menu(app: &mut App, href: &str, source: LinkSource, press: PointerPress, tx: &mut Tx) -> bool {
    if !web_url(href) {
        return false;
    }
    let sid = app.active_session_id().map(str::to_owned);
    let can_pane = app.links_open_in_pane(sid.as_deref());
    let mut menu = Menu::new(t!("ui.message.moreActions")).min_width(160.0);
    if can_pane && app.browser_links_in_opencode() {
        menu = menu.item(Item::new("pane", t!("rune.link.menu.open")))
            .item(Item::new("external", t!("rune.browser.menu.external")));
    } else {
        menu = menu.item(Item::new("external", t!("rune.link.menu.open")));
        if can_pane {
            menu = menu.item(Item::new("pane", t!("rune.link.menu.openInBrowser")));
        }
    }
    let menu = menu.item(Item::new("copy", t!("rune.link.menu.copy")));
    let url = href.to_owned();
    popup::open(app, menu, press, tx, move |app, id, tx| match id {
        Some("external") => app.route_web_or_app_link(sid.as_deref(), &url, source, LinkOpen::External, tx),
        Some("pane") => app.route_web_or_app_link(sid.as_deref(), &url, source, LinkOpen::Pane, tx),
        Some("copy") => tx.copy(url),
        _ => {}
    });
    true
}
