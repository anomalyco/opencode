//! Node's `path.resolve` and `FSUtil.resolve`, by the rules of this platform's `path` (`path.win32` on Windows,
//! where ACP clients such as Zed send `C:\` paths).

pub use opencode_util::path::windows_path;
use opencode_util::path::{Flavor, strip_verbatim};

/// `path.resolve(path)`: absolute against the working directory, with `.` and `..` folded.
pub fn resolve_lexical(path: &str) -> String {
    resolve_from("", path)
}

/// `path.resolve(base, path)`.
pub fn resolve_from(base: &str, path: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    resolve_in(Flavor::NATIVE, &strip_verbatim(&cwd.to_string_lossy()), base, path)
}

/// `FSUtil.resolve`: the real path when it exists, else the lexical one. `realpath` gives no `\\?\` prefix.
pub fn fs_resolve(path: &str) -> String {
    let resolved = resolve_lexical(&windows_path(Flavor::NATIVE, path));
    match std::fs::canonicalize(&resolved) {
        Ok(real) => strip_verbatim(&real.to_string_lossy()).into_owned(),
        Err(_) => resolved,
    }
}

/// `path.isAbsolute`.
pub fn is_absolute(path: &str) -> bool {
    Flavor::NATIVE.is_absolute(path)
}

/// `Global.Path.home`: `OPENCODE_TEST_HOME` when set, else `os.homedir()`.
pub fn home() -> String {
    std::env::var_os("OPENCODE_TEST_HOME")
        .map_or_else(opencode_local::paths::home, |home| home.to_string_lossy().into_owned())
}

/// `FSUtil.expandHome`: expands a leading `~`, `~/`, and, for Windows homes, `~\` to `home`. Anything else, including
/// `~user`, is returned unchanged. Uses the path rules of `home` (falling back to the host platform).
pub fn expand_home(input: &str, home: &str) -> String {
    if input == "~" {
        return home.to_owned();
    }
    let rules = if Flavor::Posix.is_absolute(home) {
        Flavor::Posix
    } else if Flavor::Windows.is_absolute(home) {
        Flavor::Windows
    } else {
        Flavor::NATIVE
    };
    let rest =
        input.strip_prefix("~/").or_else(|| (rules == Flavor::Windows).then(|| input.strip_prefix("~\\")).flatten());
    match rest {
        Some(rest) => rules.join(&[home, rest]),
        None => input.to_owned(),
    }
}

// `path.resolve(base, path)` from `cwd`, rooted at `/` (or `\`) when nothing is.
fn resolve_in(flavor: Flavor, cwd: &str, base: &str, path: &str) -> String {
    let root = flavor.sep().to_string();
    flavor.resolve(&[&root, cwd, base, path])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_by_flavor() {
        let p = Flavor::Posix;
        assert_eq!(resolve_in(p, "/w", "", "a/../b"), "/w/b");
        assert_eq!(resolve_in(p, "/w", "/p", "../q"), "/q");
        assert_eq!(resolve_in(p, "/w", "/p", "/x/./y"), "/x/y");
        assert_eq!(resolve_in(p, "/", "", ".."), "/");
        let w = Flavor::Windows;
        assert_eq!(resolve_in(w, "C:\\w", "", "a/../b"), "C:\\w\\b");
        assert_eq!(resolve_in(w, "C:\\w", "D:\\p", "src/x.ts"), "D:\\p\\src\\x.ts");
        assert_eq!(resolve_in(w, "C:\\w", "D:\\p", "\\x"), "D:\\x");
        assert_eq!(resolve_in(w, "C:\\w", "C:\\p", "E:/y\\..\\z"), "E:\\z");
        assert_eq!(resolve_in(w, "C:\\w", "\\\\srv\\share\\p", "..\\..\\q"), "\\\\srv\\share\\q");
        // A rooted base without a drive takes the working directory's.
        assert_eq!(resolve_in(w, "D:\\a\\b", "/w", "sub"), "D:\\w\\sub");
        assert!(w.is_absolute("C:\\x") && w.is_absolute("c:/x") && !w.is_absolute("x\\y"));
    }

    #[test]
    fn expands_home_like_fs_util() {
        assert_eq!(expand_home("~", "/home/test"), "/home/test");
        assert_eq!(expand_home("~/", "/home/test"), "/home/test");
        assert_eq!(expand_home("~/notes/a.md", "/home/test"), "/home/test/notes/a.md");
        assert_eq!(expand_home("~\\private\\*", "/home/test"), "~\\private\\*");
        assert_eq!(expand_home("~/p/**", "C:\\Users\\test"), "C:\\Users\\test\\p\\**");
        assert_eq!(expand_home("~\\private\\*", "C:\\Users\\test"), "C:\\Users\\test\\private\\*");
        assert_eq!(expand_home("~\\", "C:\\Users\\test"), "C:\\Users\\test");
        assert_eq!(expand_home("~\\\\dir\\\\secret.txt", "C:\\Users\\test"), "C:\\Users\\test\\dir\\secret.txt");
        assert_eq!(expand_home("~\\docs", "C:/Users/test"), "C:\\Users\\test\\docs");
        assert_eq!(expand_home("~\\docs", "\\\\server\\share\\test"), "\\\\server\\share\\test\\docs");
        for input in ["~user", "~user/a", "~user\\a", "~+/a", "a/~/b", "./~", "/abs/path", ""] {
            assert_eq!(expand_home(input, "C:\\Users\\test"), input);
            assert_eq!(expand_home(input, "/home/test"), input);
        }
    }
}
