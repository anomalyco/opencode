//! Sidecar engines without internet: a mirror named when the app runs, and the engines an offline
//! package ships beside the app (`scripts/fetch-engines.mjs`). Both only say where the bytes come
//! from: an archive still has to pass the build's trust rule.

use std::path::{Path, PathBuf};

use super::local_file_url_path;

/// The folder an offline package ships, with one folder an engine (`browser`, `office`).
const BUNDLED_DIR: &str = "offline-engines";
const INDEX_FILE: &str = "index.json";

/// Which source is read first when an offline package ships the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefer {
    /// To install an engine: the shipped one is there at once.
    Bundled,
    /// To update one: only the published index knows of newer and revoked versions.
    Published,
}

/// The source named by the environment variable `name` as the app runs: a URL, or the absolute
/// path of an index or of its folder. Set to nothing, it turns the source off in debug builds.
pub fn mirror(name: &str) -> Option<String> {
    let value = std::env::var_os(name)?.into_string().ok()?;
    let value = value.trim();
    if value.is_empty() {
        return cfg!(debug_assertions).then(String::new);
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return Some(value.to_owned());
    }
    Some(if path.is_dir() { file_url(&path.join(INDEX_FILE)) } else { file_url(path) })
}

/// The index of the `engine` an offline package ships, as a `file:` URL.
pub fn bundled_index(engine: &str) -> Option<String> {
    let index = bundled_dir()?.join(engine).join(INDEX_FILE);
    index.is_file().then(|| file_url(&index))
}

/// Beside the executable (Windows), in the bundle's resources (macOS), or in the prefix's
/// `share/<executable>` (Linux packages).
fn bundled_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if cfg!(windows) {
        return Some(dir.join(BUNDLED_DIR));
    }
    let prefix = dir.parent()?;
    if cfg!(target_os = "macos") {
        return Some(prefix.join("Resources").join(BUNDLED_DIR));
    }
    Some(prefix.join("share").join(exe.file_name()?).join(BUNDLED_DIR))
}

/// Reads the bundled and the published index in the order `prefer` asks for; the first that offers
/// a release wins. When neither does, the bundled one's fault is returned: that package was meant
/// to work, and "couldn't reach the server" would hide why it doesn't.
pub fn pick<R, F>(bundled: Option<&str>, published: &str, prefer: Prefer, read: impl Fn(&str) -> Result<R, F>) -> Result<R, F> {
    let Some(bundled) = bundled else { return read(published) };
    match prefer {
        Prefer::Bundled => read(bundled).or_else(|fault| read(published).map_err(|_| fault)),
        Prefer::Published => read(published).or_else(|_| read(bundled)),
    }
}

/// An archive lying next to a `file:` index under the name its URL ends in, so a published index
/// and its downloads work from one folder without editing the URLs.
pub fn beside_index(index: &str, url: &str) -> Option<String> {
    let index = local_file_url_path(index)?;
    let name = url.split(['?', '#']).next()?.rsplit('/').next().filter(|n| !n.is_empty() && *n != "..")?;
    let file = index.parent()?.join(name);
    file.is_file().then(|| file_url(&file))
}

/// `path` as the `file:` URL `local_file_url_path` reads back. Separators become `/`, which
/// relative archive URLs resolve against and Windows opens too.
fn file_url(path: &Path) -> String {
    let path = path.to_string_lossy().replace('%', "%25");
    format!("file://{}", if cfg!(windows) { path.replace('\\', "/") } else { path })
}
