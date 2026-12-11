//! Revealing files in the file manager: a reply's file link when Settings asks for it, and a file
//! outside the session's folder.

use opencode_kit::path::is_absolute;
use rune::Tx;

use super::{Link, classify, link_directory, open_file_link};
use crate::FilesHost;

/// [`super::ReplyFileClick::FileManager`]: a reply's file link, in the session's folder or outside it, is
/// revealed in the file manager instead of opening in the side panel; `false` for a link that
/// isn't a file (web, heading, a skill's virtual file), which opens as before. A remote server, a
/// refused path or a missing file says so in a toast, never falling back to the side panel.
pub(super) fn reveal_reply_file(host: &mut dyn FilesHost, sid: &str, href: &str) -> bool {
    // A `file:` URL names a local file only with no host, as the link menu checks
    // (`reply::target`): a foreign or UNC host is refused before anything touches disk.
    if browser_policy::is_file_scheme(href) && browser_policy::local_file_path(href).is_none() {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), href.trim().to_owned());
        return true;
    }
    let dir = link_directory(host, sid);
    let home = host.home_directory().into_owned();
    let phys = host.session_physical_directory(sid);
    let mut classified = classify(href, "", &dir, &home);
    if matches!(classified, Link::Outside { .. })
        && let Some(ref p) = phys
        && p != &dir
    {
        let phys_link = classify(href, "", p, &home);
        if matches!(phys_link, Link::Inside { .. }) {
            classified = phys_link;
        }
    }
    match classified {
        Link::Inside { path, .. } => {
            if !host.can_reveal_outside() {
                host.toast_fail(opencode_i18n::t!("rune.openIn.failed").to_owned(), path);
                return true;
            }
            // `session_physical_directory` is `None` where the pin refused a broad folder such as
            // `$HOME` (the browser preview scope, `is_safe_workspace_root`): fall back to `dir`
            // as `ops::ensure_file_loaded` does. The reveal still verifies the file's whole path
            // (`verify_local_path`: `O_NOFOLLOW`, local fixed drive), so a symlinked, UNC or
            // network root stays refused.
            let root = phys.unwrap_or(dir);
            reveal_outside_file(host, &opencode_kit::path::absolute(&root, &path));
            true
        }
        Link::Outside { path } => {
            reveal_outside_file(host, &path);
            true
        }
        Link::Web(_) | Link::Heading(_) | Link::Skill { .. } | Link::Machine { .. } => false,
    }
}

/// A file outside the session's folder opens in the viewer as Desktop's does (`file/renderer.tsx`
/// `open` -> `openSource`): read through the server with its own folder as the Location, so it
/// works on a remote server too and nothing is handed to the OS. Refused before the server is
/// asked anything: a UNC or device path, and one `~` could not expand; an HTML file gets
/// Desktop's words (`preview.outside`). A video stays with the file manager, where a file
/// outside the folder plays.
pub(super) fn open_outside_file(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    let drive = path.as_bytes().get(1) == Some(&b':');
    if !is_absolute(path) || browser_policy::is_unc_or_device_path_for(path, drive) {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), path.to_owned());
        return;
    }
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    if ["html", "htm"].iter().any(|e| ext.eq_ignore_ascii_case(e)) {
        host.toast_fail(opencode_i18n::t!("plugin.file.preview.outside").to_owned(), String::new());
        return;
    }
    if crate::video::is_video(path) {
        return reveal_outside_file(host, path);
    }
    open_file_link(host, sid, path, None, None, tx);
}

/// A file outside the session's folder: NEVER executes or opens with the default OS app, and
/// NEVER calls `exists()` / `metadata()` / `canonicalize()` on UNC or device paths. At most
/// reveals a verified local fixed-drive path in the file manager (`SHOpenFolderAndSelectItems` /
/// `open -R`).
pub fn reveal_outside_file(host: &mut dyn FilesHost, path: &str) {
    let Some(clean) = browser_policy::safe_local_reveal_path(path) else {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), path.to_owned());
        return;
    };
    if !host.can_reveal_outside() {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), clean);
        return;
    }
    host.open_in_reveal_abs(&clean);
}
