//! What hovering a link in Markdown shows: where it goes, shortened. Web links show their host
//! and path, files their path in the session's folder, and a bare word that isn't a file there
//! says it points nowhere, as a click would (`links.rs`).

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use super::links::{Link, classify, is_bare_word, link_directory};
use crate::FilesHost;
use crate::path_index::PackedPaths;

/// The open session's folder, and its bare-word files once its file list has loaded.
#[derive(Default)]
struct Scope {
    dir: String,
    home: String,
    known_files: Option<Weak<PackedPaths>>,
    bare: Option<Vec<String>>,
    version: u64,
}

thread_local! {
    static SCOPE: RefCell<Scope> = RefCell::default();
}

/// Before the view builds: the folder links in the open session resolve against.
pub fn prepare(host: &dyn FilesHost) {
    let sid = host.active_session_id();
    let dir = sid.map_or_else(|| host.draft_directory().to_owned(), |sid| link_directory(host, sid));
    let home = host.home_directory();
    let files = host.files_untracked();
    let ws = sid.and_then(|sid| files.sessions.get(sid)).filter(|w| w.tree_load.is_ready());
    let known = ws.map(|w| &w.known_files);
    SCOPE.with_borrow_mut(|sc| {
        let same_files = match (&sc.known_files, known) {
            (None, None) => true,
            (Some(prev), Some(next)) => prev.strong_count() > 0 && std::ptr::eq(prev.as_ptr(), Arc::as_ptr(next)),
            _ => false,
        };
        if sc.dir == dir && sc.home == home && same_files {
            return;
        }
        let bare = known.map(|f| f.direct_children("").filter(|f| is_bare_word(f)).map(str::to_owned).collect());
        let version = sc.version.wrapping_add(1);
        *sc = Scope { dir, home: home.into_owned(), known_files: known.map(Arc::downgrade), bare, version };
    });
}

/// Monotonic revision bumped whenever [`prepare`] updates the active link-tip scope.
pub fn version() -> u64 {
    SCOPE.with_borrow(|sc| sc.version)
}

/// The tip for `href` in a reply, or in a file at `base` in the open session's folder.
pub fn tip(href: &str, base: &str) -> Option<String> {
    SCOPE.with_borrow(|sc| label(href, base, &sc.dir, &sc.home, sc.bare.as_deref()))
}

/// Where `href` goes, shortened; `bare` lists the folder's bare-word files when known.
pub fn label(href: &str, base: &str, dir: &str, home: &str, bare: Option<&[String]>) -> Option<String> {
    let out = match classify(href, base, dir, home) {
        Link::Web(url) => web(&url),
        Link::Heading(h) => format!("#{h}"),
        Link::Inside { path, .. } if is_bare_word(&path) && bare.is_some_and(|b| !b.contains(&path)) => {
            opencode_i18n::t!("rune.files.link.nowhere").to_owned()
        }
        Link::Inside { path, lines, heading } | Link::Outside { path, lines, heading } => {
            let path = if path != home && opencode_kit::path::is_absolute(&path) {
                opencode_kit::path::tilde(&path, home)
            } else {
                path
            };
            let at = match (lines, heading) {
                (Some((a, b)), _) if a == b => format!(":{a}"),
                (Some((a, b)), _) => format!(":{a}-{b}"),
                (None, Some(h)) => format!("#{h}"),
                (None, None) => String::new(),
            };
            [path.as_str(), at.as_str()].concat()
        }
        Link::Skill { path, lines: Some((a, b)) } | Link::Machine { path, lines: Some((a, b)) } if a == b => format!("{path}:{a}"),
        Link::Skill { path, lines: Some((a, b)) } | Link::Machine { path, lines: Some((a, b)) } => format!("{path}:{a}-{b}"),
        Link::Skill { path, lines: None } | Link::Machine { path, lines: None } => path,
    };
    (!out.is_empty()).then_some(out)
}

/// `https://www.example.com/a/b?q#x` → `www.example.com/a/b`; other schemes as written.
fn web(url: &str) -> String {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let Some(rest) = ["https://", "http://"]
        .iter()
        .find(|p| lower.starts_with(**p))
        .map(|p| &url[p.len()..])
    else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let rest = rest
        .rsplit_once('@')
        .filter(|(user, _)| !user.contains('/'))
        .map_or(rest, |(_, r)| r);
    rest.trim_end_matches('/').to_owned()
}
