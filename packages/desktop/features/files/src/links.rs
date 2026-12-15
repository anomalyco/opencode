//! Links in Markdown (replies, and files rendered in the viewer): web and app links open as
//! before; a file link opens the file in the side file viewer, as Desktop's file `LinkHandler`
//! does (`gui-plugins/src/file/renderer.tsx`, `resolve-link.ts`).
//!
//! | Link | Opens |
//! | --- | --- |
//! | `https:`, `mailto:`, `opencode-rune:`, any scheme but `file:` | The browser or the app that owns it (live runs only) |
//! | `docs/plan.md`, `./x.md`, `../x.md`, `/abs/in/folder`, `~/…`, `file://…` | The file's tab, at `#L12`, `#L12-L20`, `:12` or `:12-20`; a `#heading` scrolls a rendered file to it |
//! | An HTML file in the session's folder, on the app's own server with the browser on and the window wide | A page in the browser pane (`fileOrPage`, [`FilesHost::opens_as_page`]) |
//! | A file outside the session's folder | The usual viewer, with a single-document browser preview for HTML (UNC/device paths refused) |
//! | `skill://<id>/<file>`, a skill's virtual file | The file's tab, read through the server, at `:12` or `:12-20` |
//! | `lnx:/home/kit/a.md`, `win:C:\a.png`, a machine's file (`opencode_kit::machine_path`) | The file's tab, read through the server's machine route, at `#L12`, `:12` or `:12-20` |
//! | A file that isn't there | A toast naming it |
//! | A bare word (`link`, `Makefile`) that isn't a file there | A toast saying it points nowhere (a bare word that is a file opens it) |
//!
//! Relative links resolve against the session's folder in a reply, and against the file's own
//! folder in a rendered file.

use opencode_kit::path::is_absolute;
use rune::Tx;

use crate::{FilesHost, code_paths, data, markdown};

mod file;
mod parse;
mod reveal;

use file::open_file_link;
pub(crate) use file::finish_file_link;
use parse::{collapse, decode, machine, parse_l_fragment, scheme, split_line_suffix};
pub use parse::slug;
use reveal::reveal_reply_file;
pub use reveal::reveal_outside_file;

/// Where a link goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// A web or app address, opened as it is.
    Web(String),
    /// A heading in the document the link is in (`#usage`).
    Heading(String),
    /// A file in the session's folder, relative to it.
    Inside { path: String, lines: Option<(u32, u32)>, heading: Option<String> },
    /// A file outside the session's folder, absolute (or as written, when there's no folder).
    Outside { path: String, lines: Option<(u32, u32)>, heading: Option<String> },
    /// A skill's virtual file, `skill://<id>/<file>` (`data::is_virtual_skill`): read through
    /// the server and shown in the viewer as any file (official
    /// `gui-plugins/src/file/resolve-link.ts:27-29`, `:109-120`).
    Skill { path: String, lines: Option<(u32, u32)> },
    /// A file on one of the server's machines, `<machine>:<absolute path>`
    /// (`opencode_kit::machine_path`, canonical): read through the server's machine route.
    Machine { path: String, lines: Option<(u32, u32)> },
}

/// Classifies `href` from a document in folder `base` (relative to `directory`, the session's
/// folder; `""` for a reply). `home` expands `~`.
pub fn classify(href: &str, base: &str, directory: &str, home: &str) -> Link {
    let href = href.trim();
    if let Some(frag) = href.strip_prefix('#') {
        return Link::Heading(decode(frag));
    }
    if href.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("skill://")) {
        let raw = href.split_once('#').map_or(href, |(path, _)| path);
        let (raw, lines) = split_line_suffix(raw);
        return Link::Skill { path: format!("skill://{}", collapse(&decode(raw.get(8..).unwrap_or_default()))), lines };
    }
    let file_url = href.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://"));
    // A relative link in a skill's own file names another file of that skill. Official joins the
    // two into `skill:/<id>/...`, one slash (`gui-plugins/src/file/artifact.ts:123-143` from
    // `renderer.tsx:708`), which reads as no skill's file: not copied.
    if let Some(skill) = base.get(..8).filter(|s| s.eq_ignore_ascii_case("skill://")).map(|_| &base[8..])
        && !file_url
        && !scheme(href)
        && !is_absolute(href)
        && !href.starts_with('~')
    {
        let raw = href.split_once('#').map_or(href, |(path, _)| path);
        let (raw, lines) = split_line_suffix(raw);
        return Link::Skill { path: format!("skill://{}", collapse(&format!("{skill}/{}", decode(raw)))), lines };
    }
    // `lnx:/home/kit/a.md:12` reads as a scheme, so a machine's file is told apart first.
    if !file_url && let Some(link) = machine(href, base) {
        return link;
    }
    if !file_url && scheme(href) {
        return Link::Web(href.to_owned());
    }
    let raw = if file_url {
        let rest = &href[7..];
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        rest.split('?').next().unwrap_or(rest)
    } else {
        href
    };
    let (raw, frag) = match raw.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (raw, None),
    };
    let (raw, mut lines) = split_line_suffix(raw);
    let mut heading = None;
    if let Some(f) = frag.filter(|f| !f.is_empty()) {
        match parse_l_fragment(f) {
            Some(l) => lines = Some(l),
            None => heading = Some(decode(f)),
        }
    }
    let path = decode(raw).replace('\\', "/");
    // `file:///C:/notes.md` names `C:/notes.md`.
    let path = match path.strip_prefix('/') {
        Some(p) if p.as_bytes().get(1) == Some(&b':') && is_absolute(p) => p.to_owned(),
        _ => path,
    };
    let (directory, home) = (directory.replace('\\', "/"), home.replace('\\', "/"));
    let dir = directory.trim_end_matches('/');
    let joined = if let Some(rest) = path.strip_prefix("~/").or((path == "~").then_some("")) {
        let base = home.trim_end_matches('/');
        if rest.is_empty() { base.to_owned() } else { [base, "/", rest].concat() }
    } else if is_absolute(&path) {
        path
    } else if is_absolute(base) {
        // Links in a document outside the project start in that document's own folder.
        opencode_kit::path::absolute(base, &path)
    } else {
        let base = base.trim_matches('/');
        let rel = if base.is_empty() { path } else { [base, "/", path.as_str()].concat() };
        if dir.is_empty() { rel } else { [dir, "/", rel.as_str()].concat() }
    };
    let abs = is_absolute(&joined);
    let norm = collapse(&joined);
    if !dir.is_empty() {
        return match data::relative_path(&norm, dir) {
            Some(path) => Link::Inside { path, lines, heading },
            None => Link::Outside { path: norm, lines, heading },
        };
    }
    if abs || norm.starts_with("../") || norm == ".." {
        return Link::Outside { path: norm, lines, heading };
    }
    Link::Inside { path: norm, lines, heading }
}

/// Whether `path` is one bare word (`link`, `Makefile`): no folder, no extension.
pub(crate) fn is_bare_word(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['/', '.', ':', '\\', '%', '#', '~'])
        && !path.contains(char::is_whitespace)
}

/// The folder links in session `sid` resolve against.
pub fn link_directory(host: &dyn FilesHost, sid: &str) -> String {
    host.session_directory(sid)
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| host.draft_directory())
        .to_owned()
}

/// Opens a link inside the session folder through its canonical absolute path when it follows a
/// local symlink out of the workspace's physical root (for example `xy-service/...` in a repo
/// that links a sibling checkout). The server confines relative reads to the location's real
/// root, so the symlinked spelling returns 404; an absolute path is read from its own folder, as
/// any other outside link is.
fn local_symlink_link(host: &dyn FilesHost, sid: &str, link: Link) -> Link {
    let Link::Inside { path, lines, heading } = link else {
        return link;
    };
    match local_escaped_symlink_target(host, sid, &path) {
        Some(path) => Link::Outside { path, lines, heading },
        None => Link::Inside { path, lines, heading },
    }
}

#[cfg(target_arch = "wasm32")]
fn local_escaped_symlink_target(host: &dyn FilesHost, sid: &str, path: &str) -> Option<String> {
    let _ = (host, sid, path);
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn local_escaped_symlink_target(host: &dyn FilesHost, sid: &str, path: &str) -> Option<String> {
    if path.is_empty() || crate::data::is_virtual(path) || browser_policy::is_raw_unc_href(path) {
        return None;
    }
    let server = host.live_server()?;
    if !server.is_local() {
        return None;
    }
    let dir = link_directory(host, sid);
    if dir.is_empty() {
        return None;
    }
    let root = host
        .session_physical_directory(sid)
        .or_else(|| browser_policy::resolve_local_root(&dir).ok().map(|v| v.path))?;
    let candidate = opencode_kit::path::absolute(&dir, path);
    let verified = browser_policy::verify_local_regular_file(&candidate).ok()?;
    (verified.is_file && !opencode_kit::path::contains(&root, &verified.path)).then_some(verified.path)
}

/// What a left click on a file link in the timeline does (Settings › Timeline › Open file links
/// in, Rune's own: official always opens the viewer, `gui-plugins/src/file/renderer.tsx`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplyFileClick {
    /// Opens the file in the side panel's viewer.
    #[default]
    SidePanel,
    /// Reveals the file in the system file manager (never opens it with its default app).
    FileManager,
}

/// Follows `href` clicked in the open session's timeline (a reply, a note, a card), opening a
/// file link in the side panel (the link menu's Open file, a built-in plugin's link).
pub fn open_reply_link(host: &mut dyn FilesHost, href: &str, tx: &mut Tx) {
    click_reply_link(host, href, ReplyFileClick::SidePanel, tx);
}

/// Follows `href` clicked in the open session's timeline, a file link going where `click` says.
/// Web, mail and heading links, inline code naming a file, a middle click and a plugin's link
/// handler behave as [`open_reply_link`].
pub fn click_reply_link(host: &mut dyn FilesHost, href: &str, click: ReplyFileClick, tx: &mut Tx) {
    // Refuse raw UNC/SMB/device paths BEFORE anything touches the filesystem or invokes plugins.
    if browser_policy::is_raw_unc_href(href) {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), href.trim().to_owned());
        return;
    }
    if tx.button() == rune::PointerButton::Middle {
        return open_middle_link(host, href, tx);
    }
    // Inline code naming a file (`code_paths`).
    if let Some(code) = href.strip_prefix(opencode_ui::style::CODE_LINK) {
        return code_paths::open_code_path(host, code, tx);
    }
    // A plugin's link handler (`LinkHandler`) takes the links it matches first.
    if host.plugin_open_link(href, tx) {
        return;
    }
    if let Some(sid) = host.active_session_id().map(str::to_owned) {
        if click == ReplyFileClick::FileManager && reveal_reply_file(host, &sid, href) {
            return;
        }
        return open_link(host, &sid, None, href, tx);
    }
    // A new session's page: no side panel to open a file in. Never execute via OS default app;
    // at most reveal a local fixed-drive path in the file manager, routing the draft directory
    // through the same process-wide physical root pin table.
    let draft_dir = host.draft_directory().to_owned();
    let draft_phys = host.draft_physical_directory();
    let home = host.home_directory().into_owned();
    let is_file_uri = href.trim().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    let mut classified = classify(href, "", &draft_dir, &home);
    if matches!(classified, Link::Outside { .. })
        && let Some(ref phys) = draft_phys
        && phys != &draft_dir
    {
        let phys_link = classify(href, "", phys, &home);
        if matches!(phys_link, Link::Inside { .. }) {
            classified = phys_link;
        }
    }
    match classified {
        Link::Web(_) => open_web(host, None, href, false, tx),
        Link::Heading(_) => {}
        Link::Inside { path, .. } if !is_file_uri => {
            let Some(root) = draft_phys else {
                host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), path);
                return;
            };
            let abs = opencode_kit::path::absolute(&root, &path);
            reveal_outside_file(host, &abs);
        }
        Link::Outside { path, .. } if !is_file_uri => reveal_outside_file(host, &path),
        Link::Inside { .. } | Link::Outside { .. } | Link::Skill { .. } | Link::Machine { .. } => {
            host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), href.trim().to_owned());
        }
    }
}

/// A middle click on `href`: routes web and mail addresses through browser URL policy (always
/// external for valid `http:`/`https:`, mail client for safe `mailto:`, copy-only for `mailto:`
/// with attachment params, never `file:` or credentialed URLs).
fn open_middle_link(host: &mut dyn FilesHost, href: &str, tx: &mut Tx) {
    let web = ["http:", "https:", "mailto:"]
        .iter()
        .any(|s| href.get(..s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s)));
    if web {
        let sid = host.active_session_id().map(str::to_owned);
        open_web(host, sid.as_deref(), href, false, tx);
    }
}

fn open_web(host: &mut dyn FilesHost, sid: Option<&str>, url: &str, from_file: bool, tx: &mut Tx) {
    host.route_web_link(sid, url, from_file, tx);
}

/// Follows `href` clicked in session `sid`'s timeline, or in its file `from` (`Some`) rendered
/// in the viewer, whose folder relative links resolve against.
pub fn open_link(host: &mut dyn FilesHost, sid: &str, from: Option<&str>, href: &str, tx: &mut Tx) {
    // Refuse raw UNC/SMB/device paths BEFORE anything touches the filesystem or invokes plugins.
    if browser_policy::is_raw_unc_href(href) {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), href.trim().to_owned());
        return;
    }
    if tx.button() == rune::PointerButton::Middle {
        return open_middle_link(host, href, tx);
    }
    if from.is_some() && host.plugin_open_link(href, tx) {
        return;
    }
    let base = from.map_or("", opencode_kit::path::parent);
    let dir = link_directory(host, sid);
    let home = host.home_directory().into_owned();
    let mut classified = classify(href, base, &dir, &home);
    if matches!(classified, Link::Outside { .. })
        && let Some(phys) = host.session_physical_directory(sid)
        && phys != dir
    {
        let phys_link = classify(href, base, &phys, &home);
        if matches!(phys_link, Link::Inside { .. }) {
            classified = phys_link;
        }
    }
    let classified = local_symlink_link(host, sid, classified);
    match classified {
        Link::Web(url) => {
            let m = tx.mods();
            let plain = !m.shift && !m.ctrl && !m.cmd && !m.alt && !m.logo;
            if !(plain && host.try_open_artifact_link(sid, &url)) {
                open_web(host, Some(sid), href, from.is_some(), tx);
            }
        }
        Link::Heading(h) => {
            if let Some(f) = from {
                markdown::scroll_to_heading(host, sid, f, &h, tx);
            }
        }
        Link::Inside { path, lines, heading } if from == Some(path.as_str()) && lines.is_none() => {
            if let Some(h) = heading {
                markdown::scroll_to_heading(host, sid, &path, &h, tx);
            }
        }
        Link::Inside { path, lines: None, .. } if host.opens_as_page(&path) => {
            host.open_workspace_preview(sid, &path, tx);
        }
        Link::Inside { path, lines, heading } => open_file_link(host, sid, &path, lines, heading, tx),
        Link::Outside { path, lines, heading } => {
            let drive = path.as_bytes().get(1) == Some(&b':');
            if !is_absolute(&path) || browser_policy::is_unc_or_device_path_for(&path, drive) {
                host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), path);
                return;
            }
            // packages/gui-plugins/src/file/renderer.tsx rejects even readable temp reports.
            // Preview just the clicked document; a line reference always goes to source.
            if lines.is_none() && !data::is_virtual(&path) && host.try_open_outside_html(sid, &path, tx) {
                return;
            }
            open_file_link(host, sid, &path, lines, heading, tx);
        }
        Link::Skill { path, lines } | Link::Machine { path, lines } => open_file_link(host, sid, &path, lines, None, tx),
    }
}
