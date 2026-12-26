//! Revealing files in the file manager: a reply's file link when Settings asks for it, and a file
//! outside the session's folder.

use super::{Link, classify, link_directory};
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
            let root = phys.as_deref().unwrap_or(&dir);
            let candidate = opencode_kit::path::absolute(root, &path);
            // On an explicit reveal, resolve a local symlink only with a pinned workspace
            // and only when its regular-file target stays within that physical root.
            if let Some(root) = phys.as_deref()
                && !crate::data::is_virtual(&path)
                && host.live_server().is_some_and(|server| server.is_local())
                && let Ok(target) = browser_policy::verify_local_regular_file_within_root(&candidate, root)
            {
                reveal_outside_file(host, &target.path);
            } else {
                // Keep the normal no-symlink policy for directories and unpinned workspaces.
                reveal_outside_file(host, &candidate);
            }
            true
        }
        Link::Outside { path, .. } => {
            reveal_outside_file(host, &path);
            true
        }
        Link::Web(_) | Link::Heading(_) | Link::Skill { .. } | Link::Machine { .. } => false,
    }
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
