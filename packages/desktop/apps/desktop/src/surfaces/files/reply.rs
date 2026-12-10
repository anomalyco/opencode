//! Native actions for links in assistant Markdown. Follow the file plugin's resolve-link.ts
//! and browser policy; never reinterpret a remote session's paths on the client, never probe
//! UNC/mapped/subst/reparse paths before showing a menu, and never execute local files via the OS
//! default handler.
use crate::App;
use crate::files::{FilesHost, Link, links, video};
use crate::popup::{self, Item, Menu};
use browser_policy::{destination_origin, file_url_within, is_file_scheme};
use opencode_i18n::t;
use rune::{PointerPress, Tx};

fn resolve_session<'a>(app: &'a App, session: Option<&'a str>) -> Option<&'a str> {
    session.filter(|s| !s.is_empty()).or_else(|| app.active_session_id())
}

fn target(app: &App, session: Option<&str>, href: &str) -> Option<(String, Link)> {
    if browser_policy::is_raw_unc_href(href) {
        return None;
    }
    let is_code_link = href.starts_with(opencode_ui::style::CODE_LINK);
    let href = href.strip_prefix(opencode_ui::style::CODE_LINK).unwrap_or(href).trim();
    let raw_dir = links::link_directory(app, resolve_session(app, session)?);
    let pinned = if app.can_reveal_outside() {
        app.pinned_local_root(&raw_dir)
    } else {
        Some(raw_dir.clone())
    };
    // Inline code links carry raw paths, not URL-encoded Markdown hrefs: keep literal `#`, `?`,
    // `%XX`, and POSIX backslashes verbatim for paired-machine paths (`opencode#68381`).
    if is_code_link {
        let (path, lines) = crate::files::code_paths::path_line_suffix(href);
        if opencode_kit::machine_path::is_machine_path(path) {
            return Some((pinned.unwrap_or(raw_dir), Link::Machine { path: path.to_owned(), lines }));
        }
    }
    if is_file_scheme(href) {
        // This form names a file inside the workspace, never a foreign host or a path
        // escaping its root through a symlink. Remote paths use the server's file route.
        browser_policy::local_file_path(href)?;
        let root = pinned.as_deref()?;
        if app.can_open_in() && !file_url_within(href, &[root.to_owned()]) {
            return None;
        }
    }
    let mut link = links::classify(href, "", &raw_dir, &app.home_directory());
    if matches!(link, Link::Outside { .. })
        && let Some(ref phys) = pinned
        && phys != &raw_dir
    {
        let phys_link = links::classify(href, "", phys, &app.home_directory());
        if matches!(phys_link, Link::Inside { .. }) {
            link = phys_link;
        }
    }
    if is_file_scheme(href) && !matches!(link, Link::Inside { .. }) {
        return None;
    }
    let dir = pinned.unwrap_or(raw_dir);
    Some((dir, link))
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

fn media_preview(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Option<String> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) { return None; }
    let (dir, link) = target(app, session, href)?;
    let remote = is_remote_session(app, session);
    match link {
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
                Some(path)
            } else {
                // A workspace whose aliased root was refused at start-up (`pinned_local_root`)
                // shows no Play control. Pure lexical pre-check on display; full
                // `verify_within_root` runs in `load_video` / `load_media` only when clicked.
                let root = app.pinned_local_root(&dir)?;
                let abs = opencode_kit::path::absolute(&root, &path);
                browser_policy::safe_local_reveal_path(&abs).map(display_local_path)
            }
        }
        Link::Outside { path } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
            // Pure lexical pre-check on display (zero disk/SMB/autofs I/O); full
            // `verify_local_path` runs in `load_video` / `load_media` only when clicked.
            browser_policy::safe_local_reveal_path(&path).map(display_local_path)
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
    media_preview(app, Some(session), href, false)
}

/// Pure lexical pre-check for a video or audio file named in inline code (`opencode#68464`),
/// trying `folder` and project-lookup candidate paths without touching disk or network.
pub(crate) fn media_source(app: &App, session: &str, path: &str, folder: Option<&str>, lookup: bool) -> Option<String> {
    let sid = resolve_session(app, Some(session));
    let dir = sid.map(|id| links::link_directory(app, id));
    for cand in session_view::media::parse::candidate_paths(dir.as_deref(), path, folder, lookup) {
        if let Some(shown) = media_preview(app, sid, &cand, true) {
            return Some(shown);
        }
    }
    None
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

/// Verifies and resolves a standalone reply video target strictly on an explicit user click on
/// the Play control:
/// - `Link::Inside`: verifies inside workspace via `video::source` (`verify_within_root` on local
///   sessions; ranged URL for unauthenticated remote servers or `Authorization`-header temp download
///   for password-protected remote servers — never `auth_token` in a URL).
/// - `Link::Machine`: a machine's file, streamed or downloaded through the server's machine route
///   as a remote session's file is.
/// - `Link::Outside` (local sessions only): verifies via `browser_policy::verify_local_path`
///   (fixed drive / `MNT_LOCAL`, no UNC, mapped/`subst`-to-UNC, symlinks/junctions, or autofs;
///   regular file only).
fn try_load_media(app: &App, session: Option<&str>, href: &str, allow_audio: bool) -> Result<String, String> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return Err(t!("rune.files.link.outside").to_owned());
    }
    let Some((dir, link)) = target(app, session, href) else {
        return Err(t!("rune.files.link.outside").to_owned());
    };
    let remote = is_remote_session(app, session);
    match link {
        Link::Inside { path, .. } | Link::Machine { path, .. } if is_playable_media(&path, allow_audio) => {
            let src = if remote || crate::files::data::is_machine_file(&path) {
                match app.live_server() {
                    Some(srv) if srv.has_auth() => {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let (req, ext) = video::remote_read_request(&dir, &path);
                            srv.download_media_temp(&req, &ext).ok().and_then(keep_reply_temp_media)
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            None
                        }
                    }
                    srv => video::source(srv, &dir, &path),
                }
            } else {
                app.pinned_local_root(&dir).and_then(|root| video::source(app.live_server(), &root, &path))
            };
            src.ok_or_else(|| t!("rune.files.link.outside").to_owned())
        }
        Link::Outside { path } if app.can_open_in() && !remote && is_playable_media(&path, allow_audio) => {
            match browser_policy::verify_local_path(&path) {
                Ok(verified) if verified.is_file => Ok(verified.path),
                Ok(_) => Err(t!("rune.files.link.outside").to_owned()),
                Err(e) => Err(e.to_string()),
            }
        }
        _ => Err(t!("rune.files.link.outside").to_owned()),
    }
}

pub(crate) fn load_video(app: &mut App, session: &str, href: &str) -> Option<String> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) { return None; }
    match try_load_media(app, Some(session), href, false) {
        Ok(src) => Some(src),
        Err(reason) => {
            crate::status_toast::fail(app, t!("rune.openIn.failed"), reason);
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
    let mut last_err: Option<String> = None;
    for cand in session_view::media::parse::candidate_paths(dir.as_deref(), path, folder, lookup) {
        match try_load_media(app, sid.as_deref(), &cand, true) {
            Ok(src) => return Some(src),
            Err(reason) => last_err = Some(reason),
        }
    }
    if let Some(reason) = last_err {
        crate::status_toast::fail(app, t!("rune.openIn.failed"), reason);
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
    let Some((dir, link)) = target(app, None, href) else { return false };
    let (inside, path) = match link {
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

/// Lightweight untracked structural stamp covering every host input read by `poll_files`
/// visibility checks (`active_session_id`, `side_open`, `active_file_tab`,
/// `files_tree_shown_session`, `visible_file_tabs`, `live_server`, `session_directory`).
///
/// Returns `None` (bypassing the fast path) when a session has stored `file:` tabs alongside an
/// active non-`file:` dynamic plugin panel whose visibility may depend on composer text or live
/// plugin predicates.
pub(crate) fn visibility_stamp(app: &App) -> Option<u64> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use rune::Tracked;

    let slots = &app.kernel.slots;
    if let Some(view_sid) = app.active_session_id()
        && let Some(side) = slots.try_untracked(&crate::panels::SIDE)
        && let Some(st) = side.sessions.get(app.panel_root(view_sid))
    {
        let tabs = &st.tab_state.tabs;
        if let Some(act) = tabs.active.as_deref()
            && !act.starts_with("file:")
            && tabs.all.iter().any(|k| k.starts_with("file:"))
            && let Some((plugin, _)) = act.split_once(':')
            && let Some((_, p)) = Tracked::untracked(&app.plugins).running().find(|(_, p)| p.manifest.id == plugin)
            && p.half.contribs.borrow().panels.iter().any(|c| c.f("enabled").is_some() || c.f("list").is_some())
        {
            return None;
        }
    }
    let side_ver = slots.try_tracked(&crate::panels::SIDE).map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let files_ver = slots.try_tracked(&super::FILES).map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let sess_ver = crate::session_cost::sessions_structural_version(app);
    let mut h = DefaultHasher::new();
    [
        (Tracked::id(&app.route), Tracked::version(&app.route)),
        (Tracked::id(&app.tabs), Tracked::version(&app.tabs)),
        side_ver,
        files_ver,
        (Tracked::id(&app.workspace_panes.panel_sidebar), Tracked::version(&app.workspace_panes.panel_sidebar)),
        (Tracked::id(&app.workspace_panes.browser), Tracked::version(&app.workspace_panes.browser)),
        (Tracked::id(&app.gestures.sidebar_drag), Tracked::version(&app.gestures.sidebar_drag)),
        (Tracked::id(&app.layout), Tracked::version(&app.layout)),
        (Tracked::id(&app.plugins), Tracked::version(&app.plugins)),
        (crate::plugin_host::epoch(), crate::plugin_host::contrib::epoch()),
        (Tracked::id(&app.source), Tracked::version(&app.source)),
        sess_ver,
    ]
        .hash(&mut h);
    (
        (Tracked::id(&app.settings), Tracked::version(&app.settings)),
        app.checkout.version(),
        crate::plugin_host::surfaces_version(app),
        app.plugins.mcp_calls.borrow().len(),
        opencode_i18n::I18N.locale(),
        app.narrow(),
        app.narrow_view(),
        app.fixture_run.stage.is_some(),
        !app.fixture_run.fixture.is_null(),
        app.plugins.panel_width.get().to_bits(),
        app.plugins.last_sidebar_panel_w.get().to_bits(),
        slots.try_untracked(&crate::panels::SIDE).map_or(0, |s| s.laid_w.get().to_bits()),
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
