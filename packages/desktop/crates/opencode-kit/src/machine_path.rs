//! Machine paths: a file on one of the computers paired with the server, as the agent names it,
//! `<machine>:<absolute path>` (`lnx:/home/kit/out.mp4`, `win:C:\Users\kit\a.png`, `mac:~/a.png`).
//! Mirrors the server's `EnvironmentPath.parse`: the machine's name is `[a-z][a-z0-9-]{1,62}`, so a
//! drive (`C:`) is never one, and not `local`; the rest starts at a root (`/`, `~`, a drive or
//! `\`) and isn't URL-like (`//`).

/// A machine path split at its machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MachinePath<'a> {
    pub machine: &'a str,
    /// The path on that machine, as written.
    pub path: &'a str,
}

/// `value` as a machine path, or `None` for any other path or URL.
pub fn parse(value: &str) -> Option<MachinePath<'_>> {
    let (machine, path) = value.split_once(':')?;
    let b = machine.as_bytes();
    let named = (2..=63).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
    (named && machine != "local" && !path.starts_with("//") && rooted(path)).then_some(MachinePath { machine, path })
}

/// Whether `value` is a machine path.
pub fn is_machine_path(value: &str) -> bool {
    parse(value).is_some()
}

/// `value` as the server takes it in a query: a drive or `~\` path with `/` separators
/// (`win:C:/Users/kit/a.png`), any other as written. `None` when it's no machine path.
pub fn canonical(value: &str) -> Option<String> {
    let p = parse(value)?;
    let path = if drive(p.path) || p.path.starts_with("~\\") { p.path.replace('\\', "/") } else { p.path.to_owned() };
    Some(format!("{}:{path}", p.machine))
}

/// `/`, `\`, `~` (`~/`, `~\`) or a drive (`C:\`, `C:/`).
fn rooted(path: &str) -> bool {
    path.starts_with(['/', '\\']) || path == "~" || path.starts_with("~/") || path.starts_with("~\\") || drive(path)
}

fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}
