//! Native actions for links in assistant Markdown. Follow the file plugin's resolve-link.ts
//! and browser policy; never reinterpret a remote session's paths on the client, never probe
//! UNC/mapped/subst/reparse paths before showing a menu, and never execute local files via the OS
//! default handler.
use crate::App;
use crate::files::code_paths::{MediaProbe, reply_media_found};
use crate::files::{FilesHost, Link, links, video};
use crate::popup::{self, Item, Menu};
use browser_policy::{destination_origin, file_url_within, is_file_scheme};
use opencode_i18n::t;
use rune::{PointerPress, Tx};

fn resolve_session<'a>(app: &'a App, session: Option<&'a str>) -> Option<&'a str> {
    session.filter(|s| !s.is_empty()).or_else(|| app.active_session_id())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetMode {
    /// Display-only pre-check (`media_preview`): zero disk/network I/O. Reads only already-cached
    /// pinned roots (falling back to pure lexical root safety when uncached) and never runs
    /// physical `file_url_within`.
    Display,
    /// Play-click resolution (`try_load_media`): uses any cached pinned root or resolves an
    /// uncached workspace root through pre-probe mount-protected `resolve_local_media_workspace_root`
    /// before any `openat`, then verifies the file (including `file://` links inside the workspace)
    /// via `verify_local_regular_file` / `verify_local_regular_file_within_root`.
    MediaClick,
    /// Strict right-click context menu (`menu`): pins the local workspace root and enforces
    /// non-symlink `file_url_within` on `file://` URLs.
    StrictMenu,
}

struct ResolvedTarget {
    dir: String,
    pinned: Option<String>,
    link: Link,
}

fn target(app: &App, session: Option<&str>, href: &str, mode: TargetMode) -> Option<ResolvedTarget> {
    if browser_policy::is_raw_unc_href(href) {
        return None;
    }
    let is_code_link = href.starts_with(opencode_ui::style::CODE_LINK);
    let href = href.strip_prefix(opencode_ui::style::CODE_LINK).unwrap_or(href).trim();
    let raw_dir = links::link_directory(app, resolve_session(app, session)?);
    let remote = is_remote_session(app, session);
    let home = app.home_directory();
    let pinned = if app.can_reveal_outside() && !remote {
        match mode {
            TargetMode::Display => match app.cached_pinned_local_root_status(&raw_dir) {
                Some(browser_policy::LocalWorkspaceRoot::Safe(phys)) => Some(phys),
                Some(_) => None,
                None => {
                    let home_opt = (!home.is_empty()).then_some(&*home);
                    (browser_policy::is_safe_workspace_root(&raw_dir, home_opt)
                        && browser_policy::safe_local_reveal_path(&raw_dir).is_some())
                        .then(|| raw_dir.clone())
                }
            },
            TargetMode::MediaClick => match app.cached_pinned_local_root_status(&raw_dir) {
                Some(browser_policy::LocalWorkspaceRoot::Safe(phys)) => Some(phys),
                Some(_) => None,
                None => {
                    let home_opt = (!home.is_empty()).then_some(&*home);
                    browser_policy::resolve_local_media_workspace_root(&raw_dir, home_opt)
                }
            },
            TargetMode::StrictMenu => app.pinned_local_root(&raw_dir),
        }
    } else {
        Some(raw_dir.clone())
    };
    // Inline code links carry raw paths, not URL-encoded Markdown hrefs: keep literal `#`, `?`,
    // `%XX`, and POSIX backslashes verbatim for paired-machine paths (`opencode#68381`).
    if is_code_link {
        let (path, lines) = crate::files::code_paths::path_line_suffix(href);
        if opencode_kit::machine_path::is_machine_path(path) {
            let dir = pinned.clone().unwrap_or(raw_dir);
            return Some(ResolvedTarget { dir, pinned, link: Link::Machine { path: path.to_owned(), lines } });
        }
    }
    let file_path = if is_file_scheme(href) {
        // This form names a file inside the workspace, never a foreign host or a path
        // escaping its root through a symlink. Remote paths use the server's file route.
        let decoded = browser_policy::local_file_path(href)?;
        let root = pinned.as_deref()?;
        if mode == TargetMode::StrictMenu && app.can_open_in() && !file_url_within(href, &[root.to_owned()]) {
            return None;
        }
        Some(decoded)
    } else {
        None
    };
    let mut link = links::classify(href, "", &raw_dir, &home);
    if matches!(link, Link::Outside { .. })
        && let Some(ref phys) = pinned
        && phys != &raw_dir
    {
        let phys_link = links::classify(href, "", phys, &home);
        if matches!(phys_link, Link::Inside { .. }) {
            link = phys_link;
        }
    }
    #[cfg(target_os = "macos")]
    if matches!(link, Link::Outside { .. })
        && let Some(ref decoded) = file_path
        && let Some(ref phys) = pinned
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
    if is_file_scheme(href) && !matches!(link, Link::Inside { .. }) {
        return None;
    }
    let dir = pinned.clone().unwrap_or(raw_dir);
    Some(ResolvedTarget { dir, pinned, link })
}

fn web_url(href: &str) -> bool {
    destination_origin(href).is_some()
}

fn is_remote_session(app: &App, session: Option<&str>) -> bool {
    let non_local = app.live_server().is_some_and(|s| !s.is_local());
    #[cfg(not(target_arch = "wasm32"))]
    let non_sidecar = !crate::servers::runtime::is_local_sidecar(&app.browser_server_for_session(resolve_session(app, session)));
    #[cfg(target_arch = "wasm32")]
    let non_sidecar = false;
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
fn media_preview(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Option<(String, MediaProbe)> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) { return None; }
    let resolved = target(app, session, href, TargetMode::Display)?;
    let remote = is_remote_session(app, session);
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
                // Pure lexical pre-check using any already-cached `pinned_local_root` (zero
                // disk/SMB/autofs I/O on display); full `verify_local_regular_file_within_root`
                // runs in `load_video` / `load_media` only when clicked.
                let root = resolved.pinned?;
                let abs = opencode_kit::path::absolute(&root, &path);
                let shown = browser_policy::safe_local_reveal_path(&abs).map(display_local_path)?;
                Some((shown, MediaProbe::Within { root, path }))
            }
        }
        Link::Outside { path } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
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

/// The display path of each video or audio file a gallery names in inline code, as (path, folder
/// hint) (`opencode#68464`): the first of its `folder` and project-lookup candidates that has a
/// file. Official reads each candidate and shows what it could read, so a path that names
/// nothing, such as one an agent only announces, shows nothing
/// (`packages/session-ui/src/components/markdown-image.ts`). No clip loads before its Play is
/// clicked here, so the candidates are checked instead, on a worker and without reading a byte of
/// them (`code_paths::reply_media_found`); a tile shows once one answers yes. The view itself
/// touches neither disk nor network.
pub(crate) fn media_sources(app: &App, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
    let Some(sid) = resolve_session(app, Some(session)) else { return vec![None; files.len()] };
    let dir = links::link_directory(app, sid);
    // Each file's candidates in the order its load tries them, with the path its tile shows.
    let mut shown: Vec<Vec<(String, String)>> = Vec::with_capacity(files.len());
    let mut probes = Vec::new();
    for &(path, folder) in files {
        let mut cands = Vec::new();
        for cand in session_view::media::parse::candidate_paths(Some(&dir), path, folder, lookup) {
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
    resolve_session(app, Some(session)).map_or(0, |sid| app.kernel.slots.untracked(&crate::files::FILES).reply_media_version(sid))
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
/// - `Link::Inside`: on local sessions, verifies via
///   `browser_policy::verify_local_regular_file_within_root` against the pinned physical workspace
///   root (allowing local symlinks/junctions whose canonical regular-file target stays inside the
///   workspace, including `/tmp`/`/var` workspaces, while blocking escapes, UNC, network mounts,
///   autofs, and non-regular files); on remote servers, streams via `video::source` or downloads
///   via `Authorization` headers (never `auth_token` in a URL).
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
fn try_load_media(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Result<String, LoadMediaError> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned()));
    }
    let Some(resolved) = target(app, session, href, TargetMode::MediaClick) else {
        return Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned()));
    };
    let remote = is_remote_session(app, session);
    match resolved.link {
        Link::Inside { path, .. } | Link::Machine { path, .. } if is_playable_media(&path, allow_audio) => {
            if remote || crate::files::data::is_machine_file(&path) {
                let src = match app.live_server() {
                    Some(srv) if srv.has_auth() => {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let (req, ext) = video::remote_read_request(&resolved.dir, &path);
                            let download = if is_audio_file(&path) {
                                srv.download_audio_temp(&req, &ext)
                            } else {
                                srv.download_media_temp(&req, &ext)
                            };
                            download.ok().and_then(keep_reply_temp_media)
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            None
                        }
                    }
                    srv => video::source(srv, &resolved.dir, &path),
                };
                return src.ok_or_else(|| LoadMediaError::NotFound(t!("rune.files.link.notFound").to_owned()));
            }
            let Some(root) = resolved.pinned else {
                return Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned()));
            };
            let abs = opencode_kit::path::absolute(&root, &path);
            browser_policy::verify_local_regular_file_within_root(&abs, &root)
                .map(|verified| verified.path)
                .map_err(from_local_path_error)
        }
        Link::Outside { path } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
            browser_policy::verify_local_regular_file(&path)
                .map(|verified| verified.path)
                .map_err(from_local_path_error)
        }
        _ => Err(LoadMediaError::Other(t!("rune.files.link.outside").to_owned())),
    }
}

pub(crate) fn load_video(app: &mut App, session: &str, href: &str) -> Option<String> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) { return None; }
    match try_load_media(app, Some(session), href, false) {
        Ok(src) => Some(src),
        Err(err) => {
            crate::status_toast::fail(app, t!("rune.openIn.failed"), err.into_message());
            None
        }
    }
}

/// Verifies and resolves an inline-code video or audio target strictly on explicit user click
/// (`opencode#68464`), trying `folder` and project-lookup candidates in order.
pub(crate) fn load_media(app: &mut App, session: &str, path: &str, folder: Option<&str>, lookup: bool) -> Option<String> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) { return None; }
    let sid = resolve_session(app, Some(session)).map(str::to_owned);
    let dir = sid.as_deref().map(|id| links::link_directory(app, id));
    let mut best_err: Option<LoadMediaError> = None;
    for cand in session_view::media::parse::candidate_paths(dir.as_deref(), path, folder, lookup) {
        match try_load_media(app, sid.as_deref(), &cand, true) {
            Ok(src) => return Some(src),
            Err(err) => {
                // Keep the first specific policy/path refusal instead of letting later fallback
                // candidates overwrite it with a generic "not found" error.
                if best_err.is_none() || matches!((&best_err, &err), (Some(LoadMediaError::NotFound(_)), LoadMediaError::Other(_))) {
                    best_err = Some(err);
                }
            }
        }
    }
    if let Some(err) = best_err {
        crate::status_toast::fail(app, t!("rune.openIn.failed"), err.into_message());
    }
    None
}

pub(crate) fn menu(app: &mut App, href: &str, press: PointerPress, tx: &mut Tx) -> bool {
    let menu = Menu::new(t!("ui.message.moreActions")).min_width(160.0);
    if web_url(href) {
        let url = href.to_owned();
        let menu = menu.item(Item::new("external", t!("rune.browser.menu.external")))
            .item(Item::new("copy", t!("rune.browser.menu.copyLink")));
        popup::open(app, menu, press, tx, move |app, id, tx| match id {
            Some("external") => app.route_web_or_app_link(None, &url, crate::surfaces::browser::links::LinkSource::Chat, crate::surfaces::browser::links::LinkOpen::External, tx),
            Some("copy") => tx.copy(url),
            _ => {}
        });
        return true;
    }
    if !app.can_reveal_outside() { return false; }
    let Some(resolved) = target(app, None, href, TargetMode::StrictMenu) else { return false };
    let dir = resolved.dir;
    let (inside, path) = match resolved.link {
        // `target` gives the pinned physical root, or the session's own directory where
        // `pinned_local_root` refused it: that pin enforces the browser HTML preview scope
        // (`is_safe_workspace_root`, official `packages/gui-plugins/src/browser/disk/preview-scope.ts`)
        // and refuses broad folders such as `$HOME`, where official still opens and reveals a
        // linked file (`packages/app/src/workspaces/files/model.tsx`), as `ops::ensure_file_loaded`
        // does for videos. `verify_local_path` below still walks every component of the file's
        // path (`O_NOFOLLOW`, local fixed drive / `MNT_LOCAL`), so a symlinked, UNC or network
        // root shows no file menu.
        Link::Inside { path, .. } => (true, opencode_kit::path::absolute(&dir, &path)),
        Link::Outside { path } => (false, path),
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
    } else if inside && verified.is_file {
        // Inside-workspace files open in the built-in viewer (never OS default-app execution).
        menu.item(Item::new("open", t!("ui.sessionReview.openFile")))
            .item(Item::new("manager", t!("plugin.file.view.reveal", app = manager)))
    } else if verified.is_file || verified.is_dir {
        // Outside-workspace files and bundles offer reveal only — never OS default-app execution.
        menu.item(Item::new("manager", t!("plugin.file.view.reveal", app = manager)))
    } else {
        return false;
    };
    let reveal_path = verified.path;
    let open_href = href.to_owned();
    popup::open(app, menu, press, tx, move |app, id, tx| match id {
        Some("open") if inside => app.open_reply_link(&open_href, tx),
        Some("manager") if is_plain_dir && app.can_open_in() => app.open_in_at(crate::open_in::FINDER, &reveal_path),
        Some("manager") => crate::open_in::reveal_abs(app, reveal_path),
        _ => {}
    });
    true
}

#[derive(Clone, Copy, Hash)]
enum VisibilitySurfaces {
    /// Visibility outcome is completely determined by host state (`SIDE`, `FILES`, `plugins`,
    /// `contrib::epoch()`, etc.) without consulting `plugin_host::surfaces_version`.
    None,
    /// Outcome is determined by host state plus `workspace_panes.browser` and `mcp_calls`
    /// (built-in `browser:<id>` active tab).
    #[cfg(not(target_arch = "wasm32"))]
    BrowserOnly,
    /// Outcome falls back to `resolve_side_region()` or `side_wide()`, so `surfaces_version`
    /// must be hashed.
    Full,
    /// Active non-`file:` tab belongs to a plugin with dynamic `enabled` or `list` panels while
    /// a `file:` tab could take over; bypass the stamp so `poll_files` checks `active_file_tab()`.
    Bypass,
}

fn classify_visibility_surfaces(app: &App) -> VisibilitySurfaces {
    use rune::Tracked;

    if !(app.side_open() || Tracked::untracked(&app.fixture_run.stage).is_some()) {
        return VisibilitySurfaces::None;
    }
    let Some(view_sid) = app.active_session_id() else {
        return VisibilitySurfaces::None;
    };
    let plugins = Tracked::untracked(&app.plugins);
    let Some((_, fp)) = plugins.running().find(|(_, p)| p.manifest.id == "file") else {
        return VisibilitySurfaces::None;
    };
    let (no_panels, all_list, builtin_main_list) = {
        let c = fp.half.contribs.borrow();
        let all_list = c.panels.iter().all(|p| p.f("list").is_some());
        let builtin_main = fp.half.is_builtin("file")
            && c.panels.len() == 1
            && c.panels[0].spec.id == "main"
            && c.panels[0].f("list").is_some()
            && c.panels[0].f("enabled").is_none()
            && c.panels[0].spec.enabled != Some(false);
        (c.panels.is_empty(), all_list, builtin_main)
    };
    if no_panels || (all_list && fp.adopted_script().is_none()) {
        return VisibilitySurfaces::None;
    }
    let side = app.kernel.slots.try_untracked(&crate::panels::SIDE);
    let stored = side
        .and_then(|s| s.sessions.get(app.panel_root(view_sid)))
        .map(|st| &st.tab_state.tabs);
    let has_file_tabs = stored.is_some_and(|s| s.all.iter().any(|k| k.starts_with("file:")));
    if all_list && !has_file_tabs {
        return VisibilitySurfaces::None;
    }
    let Some(stored) = stored else {
        return VisibilitySurfaces::Full;
    };
    let Some(act) = stored
        .active
        .as_deref()
        .filter(|a| stored.all.iter().any(|k| k == a))
    else {
        return VisibilitySurfaces::Full;
    };
    if let Some(id) = act.strip_prefix("file:") {
        if !builtin_main_list {
            return VisibilitySurfaces::Full;
        }
        if id == crate::files::data::OPEN_TAB_ID {
            return VisibilitySurfaces::None;
        }
        // `files_tree_shown_session` calls `current_panel_width`, which falls back to
        // `app.side_width` (`side_wide` -> plugin `wide` answers) only before any
        // `panelSidebar` width has been measured.
        if crate::files::data::file_tab_path(id).is_some()
            && (plugins.panel_width.get() > 0.0 || plugins.last_sidebar_panel_w.get() > 0.0)
        {
            return VisibilitySurfaces::None;
        }
        return VisibilitySurfaces::Full;
    }
    let Some((plugin, tab_id)) = act.split_once(':') else {
        return VisibilitySurfaces::Full;
    };
    let Some((_, other)) = plugins.running().find(|(_, p)| p.manifest.id == plugin) else {
        return VisibilitySurfaces::Full;
    };
    #[cfg(not(target_arch = "wasm32"))]
    if other.half.is_builtin(crate::surfaces::browser::PLUGIN)
        && plugins.mcp_calls.borrow().is_empty()
        && other.adopted_script().is_some()
        && let Ok(id) = tab_id.parse::<u64>()
        && Tracked::untracked(&app.workspace_panes.browser)
            .host
            .tab(id)
            .is_some()
        && !crate::plugin_host::native::embeds::is_embed_tab(app, id)
    {
        return VisibilitySurfaces::BrowserOnly;
    }
    let c = other.half.contribs.borrow();
    if c.panels.iter().any(|p| {
        p.spec.id == tab_id
            && p.f("list").is_none()
            && p.f("enabled").is_none()
            && p.spec.enabled != Some(false)
    }) {
        return VisibilitySurfaces::None;
    }
    if c.panels
        .iter()
        .any(|p| p.f("enabled").is_some() || p.f("list").is_some())
    {
        return VisibilitySurfaces::Bypass;
    }
    VisibilitySurfaces::Full
}

/// Lightweight untracked structural stamp covering every host input read by `poll_files`
/// visibility checks (`active_session_id`, `side_open`, `active_file_tab`,
/// `files_tree_shown_session`, `visible_file_tabs`, `live_server`, `session_directory`).
///
/// Skips `plugin_host::surfaces_version` whenever visibility is determined purely by host state
/// (side closed, `file` plugin dormant, zero stored `file:` tabs, active built-in `file:` tab
/// with measured width, or active static/built-in-browser non-`file:` tab), and returns `None`
/// when a dynamic non-`file:` plugin panel could hide and expose a stored `file:` tab.
pub(crate) fn visibility_stamp(app: &App) -> Option<u64> {
    use rune::Tracked;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mode = classify_visibility_surfaces(app);
    let plugins = Tracked::untracked(&app.plugins);
    let (browser_ver, mcp_len, surfaces_ver) = match mode {
        VisibilitySurfaces::Bypass => return None,
        VisibilitySurfaces::None => ((0, 0), 0usize, 0u64),
        #[cfg(not(target_arch = "wasm32"))]
        VisibilitySurfaces::BrowserOnly => (
            (
                Tracked::id(&app.workspace_panes.browser),
                Tracked::version(&app.workspace_panes.browser),
            ),
            plugins.mcp_calls.borrow().len(),
            0u64,
        ),
        VisibilitySurfaces::Full => (
            (
                Tracked::id(&app.workspace_panes.browser),
                Tracked::version(&app.workspace_panes.browser),
            ),
            plugins.mcp_calls.borrow().len(),
            crate::plugin_host::surfaces_version(app),
        ),
    };
    let slots = &app.kernel.slots;
    let side_ver = slots
        .try_tracked(&crate::panels::SIDE)
        .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let files_ver = slots
        .try_tracked(&super::FILES)
        .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let sess_ver = crate::session_cost::sessions_structural_version(app);
    let mut h = DefaultHasher::new();
    mode.hash(&mut h);
    [
        (Tracked::id(&app.route), Tracked::version(&app.route)),
        (Tracked::id(&app.tabs), Tracked::version(&app.tabs)),
        side_ver,
        files_ver,
        (
            Tracked::id(&app.workspace_panes.panel_sidebar),
            Tracked::version(&app.workspace_panes.panel_sidebar),
        ),
        browser_ver,
        (
            Tracked::id(&app.gestures.sidebar_drag),
            Tracked::version(&app.gestures.sidebar_drag),
        ),
        (Tracked::id(&app.layout), Tracked::version(&app.layout)),
        (Tracked::id(&app.plugins), Tracked::version(&app.plugins)),
        (
            crate::plugin_host::epoch(),
            crate::plugin_host::contrib::epoch(),
        ),
        (Tracked::id(&app.source), Tracked::version(&app.source)),
        sess_ver,
    ]
    .hash(&mut h);
    (
        (Tracked::id(&app.settings), Tracked::version(&app.settings)),
        app.checkout.version(),
        surfaces_ver,
        mcp_len,
        opencode_i18n::I18N.locale_untracked(),
        app.narrow(),
        app.narrow_view(),
        Tracked::untracked(&app.fixture_run.stage).is_some(),
        !Tracked::untracked(&app.fixture_run.fixture).is_null(),
        plugins.panel_width.get().to_bits(),
        plugins.last_sidebar_panel_w.get().to_bits(),
        slots
            .try_untracked(&crate::panels::SIDE)
            .map_or(0, |s| s.laid_w.get().to_bits()),
    )
        .hash(&mut h);
    Some(h.finish())
}

/// `true` when non-`file:` tab `plugin:tab_id` (present in `stored.all`) is guaranteed to appear
/// in `resolve_side_region().strip`, skipping `surfaces_version()`.
pub(super) fn active_non_file_tab_listed(
    app: &App, plugins: &crate::plugin_host::PluginHost, other: &crate::plugin_host::Plugin,
    plugin: &str, tab_id: &str, view_sid: &str, stored: &crate::panels::SessionTabs,
) -> bool {
    use std::hash::{Hash, Hasher};
    use crate::plugin_host::ui::{panel_cache::{ListedKeyRef, deps_may_reenter}, surfaces::stamp_surface_deps};
    #[cfg(not(target_arch = "wasm32"))]
    if other.half.is_builtin(crate::surfaces::browser::PLUGIN) && plugins.mcp_calls.borrow().is_empty()
        && other.adopted_script().is_some()
        && let Ok(id) = tab_id.parse::<u64>()
        && rune::Tracked::untracked(&app.workspace_panes.browser).host.tab(id).is_some()
        && !crate::plugin_host::native::embeds::is_embed_tab(app, id)
    { return true; }
    let (mut list_panels, mut list_len, mut open_buf, mut open_len) = ([([0u8; 64], 0usize); 4], 0usize, [""; 32], 0usize);
    {
        let c = other.half.contribs.borrow();
        if c.panels.iter().any(|p| p.spec.id == tab_id && p.f("list").is_none() && p.f("enabled").is_none() && p.spec.enabled != Some(false)) { return true; }
        if c.panels.iter().any(|p| p.f("list").is_none() && p.spec.id == tab_id) { return false; }
        for q in c.panels.iter().filter(|q| q.f("list").is_some() && q.f("enabled").is_none() && q.spec.enabled != Some(false)) {
            let b = q.spec.id.as_bytes();
            if list_len == list_panels.len() || b.len() > 64 { return false; }
            list_panels[list_len].0[..b.len()].copy_from_slice(b);
            list_panels[list_len].1 = b.len();
            list_len += 1;
        }
        if list_len == 0 { return false; }
        for k in &stored.all {
            let Some(kid) = k.strip_prefix(plugin).and_then(|r| r.strip_prefix(':')) else { continue };
            if c.panels.iter().any(|q| q.f("list").is_none() && q.spec.id == kid) { continue; }
            if open_len == open_buf.len() { return false; }
            open_buf[open_len] = kid;
            open_len += 1;
        }
    }
    let Some(script) = other.adopted_script() else { return false };
    let mut h = std::hash::DefaultHasher::new();
    (other.half.surface_version(Some(script)), &open_buf[..open_len]).hash(&mut h);
    let (asked, map) = (h.finish(), plugins.panel_listed.borrow());
    list_panels[..list_len].iter().any(|(buf, len)| {
        std::str::from_utf8(&buf[..*len]).ok().and_then(|pid| map.get(&(plugin, pid, view_sid) as &dyn ListedKeyRef)).is_some_and(|e| {
            e.asked == asked && !deps_may_reenter(&e.reads) && stamp_surface_deps(app, plugins, &e.reads) == e.read
                && e.tabs.iter().any(|t| t.instance == tab_id)
        })
    })
}
