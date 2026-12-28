//! Finds the bundled server beside the real client executable, following symlinks on `PATH`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::path::realpath;

/// Companion binary base names in lookup order: dedicated server first, legacy name second.
pub const NAMES: [&str; 2] = ["opencode-server", "opencode"];

/// The dedicated companion server's file name, preferred over legacy [`SERVER`].
pub const COMPANION: &str = if cfg!(windows) { "opencode-server.exe" } else { "opencode-server" };

/// The bundled TypeScript binary's legacy file name.
pub const SERVER: &str = if cfg!(windows) { "opencode.exe" } else { "opencode" };

/// Marker file shipped beside standalone preview bundles; absent in unified installs.
pub const VERSION_FILE: &str = "opencode.version";

/// This executable's real path, as it was when first asked (at startup). An upgrade moves the running file away, and
/// Linux's `current_exe` follows it there, so a client already open keeps the folder it was installed in.
pub fn executable() -> Option<&'static Path> {
    static EXECUTABLE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let executable = || std::env::current_exe().ok().map(|exe| realpath(&exe).unwrap_or(exe));
    EXECUTABLE.get_or_init(executable).as_deref()
}

/// Default CLI display name when `OPENCODE_CLI_NAME` is unset: `opencode` when invoked under that name, otherwise
/// `opencode-native` so preview installs and Cargo test binaries keep their existing name.
pub fn cli_name() -> &'static str {
    let invoked = std::env::args_os().next();
    cli_name_for(invoked.as_deref())
}

fn cli_name_for(arg0: Option<&std::ffi::OsStr>) -> &'static str {
    let is_opencode = arg0.map(Path::new).is_some_and(|path| {
        if cfg!(windows) {
            path.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("opencode"))
        } else {
            path.file_name().is_some_and(|name| name == "opencode")
        }
    });
    if is_opencode { "opencode" } else { "opencode-native" }
}

/// Whether `left` and `right` refer to the same underlying file (following symlinks and matching hard links).
pub fn same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(left), Ok(right)) = (std::fs::metadata(left), std::fs::metadata(right)) {
            return (left.dev(), left.ino()) == (right.dev(), right.ino());
        }
    }
    #[cfg(windows)]
    if let (Ok(left), Ok(right)) = (crate::win::file_id(left), crate::win::file_id(right)) {
        return left == right;
    }
    matches!((realpath(left), realpath(right)), (Some(left), Some(right)) if left == right)
}

/// The TypeScript binary beside this executable, when there is one ([`beside`]).
pub fn server() -> Option<PathBuf> {
    beside(executable()?)
}

/// Returns the sibling server's real path, without a Windows verbatim prefix, preferring [`COMPANION`] over legacy
/// [`SERVER`]. Rejects any candidate that refers to the same file as `executable`.
pub fn beside(executable: &Path) -> Option<PathBuf> {
    let real = realpath(executable)?;
    let dir = real.parent()?;
    [COMPANION, SERVER].into_iter().find_map(|name| distinct_file(dir, &real, name))
}

/// The sibling [`COMPANION`] server of a unified install: a distinct regular file beside this executable's real path
/// with no [`VERSION_FILE`] marker beside it.
pub fn unified_server() -> Option<PathBuf> {
    unified_server_beside(executable()?)
}

/// [`unified_server`] for an explicit executable path.
pub fn unified_server_beside(executable: &Path) -> Option<PathBuf> {
    let real = realpath(executable)?;
    let dir = real.parent()?;
    (!dir.join(VERSION_FILE).exists()).then(|| distinct_file(dir, &real, COMPANION)).flatten()
}

fn distinct_file(dir: &Path, real: &Path, name: &str) -> Option<PathBuf> {
    let server = realpath(&dir.join(name))?;
    (server.is_file() && !same_file(&server, real)).then_some(server)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected (the bundled layout): the server is the sibling of the client's real path, through a link to the client; a
    // directory, a missing file or the client itself is none.
    #[test]
    fn the_server_is_the_file_beside_the_clients_real_path() {
        let dir = crate::temp::tempdir().unwrap();
        let real = |path: &Path| realpath(path).unwrap();
        let install = dir.path().join("lib");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join(if cfg!(windows) { "opencode-native.exe" } else { "opencode-native" });
        std::fs::write(&client, "client").unwrap();
        assert_eq!(beside(&client), None, "no server yet");
        std::fs::create_dir(install.join(SERVER)).unwrap();
        assert_eq!(beside(&client), None, "a directory");
        std::fs::remove_dir(install.join(SERVER)).unwrap();
        std::fs::write(install.join(SERVER), "server").unwrap();
        assert_eq!(beside(&client), Some(real(&install.join(SERVER))));
        assert_eq!(beside(&install.join(SERVER)), None, "the client named opencode");
        // Companion name wins over legacy `SERVER`, and a self-pointing companion falls back to `SERVER`.
        let companion = install.join(COMPANION);
        std::fs::hard_link(&client, &companion).unwrap();
        assert_eq!(beside(&client), Some(real(&install.join(SERVER))), "skips hard-linked self");
        std::fs::remove_file(&companion).unwrap();
        std::fs::write(&companion, "companion").unwrap();
        assert_eq!(beside(&client), Some(real(&companion)), "prefers companion");
        assert_eq!(unified_server_beside(&client), Some(real(&companion)), "unified without marker");
        assert_eq!(unified_server_beside(&companion), None, "not self");
        std::fs::write(install.join(VERSION_FILE), "1.0.0\n").unwrap();
        assert_eq!(unified_server_beside(&client), None, "preview bundle has marker");
        std::fs::remove_file(install.join(VERSION_FILE)).unwrap();
        assert_eq!(beside(&install.join(SERVER)), Some(real(&companion)), "client named opencode finds companion");
        std::fs::remove_file(&companion).unwrap();
        assert_eq!(beside(&dir.path().join("missing")), None);
        assert_eq!(cli_name_for(Some(std::ffi::OsStr::new("opencode"))), "opencode");
        assert_eq!(cli_name_for(Some(std::ffi::OsStr::new("opencode-native"))), "opencode-native");
        assert_eq!(cli_name_for(Some(std::ffi::OsStr::new("all-deadbeef"))), "opencode-native");
        #[cfg(unix)]
        {
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&client, bin.join("opencode-native")).unwrap();
            std::fs::write(bin.join(SERVER), "someone else's").unwrap();
            assert_eq!(beside(&bin.join("opencode-native")), Some(real(&install.join(SERVER))), "through the link");
        }
    }
}
