//! Machine paths: a file on one of the computers paired with the server, or in one of its
//! workspaces, as the agent names it, `<machine>:<absolute path>` (`lnx:/home/kit/out.mp4`,
//! `win:C:\Users\kit\a.png`, `mac:~/a.png`, `wrk_01JQ:/workspace/a.txt`).
//! Mirrors `parseMachinePath` (`packages/util/src/path.ts`): the machine's name is
//! `[a-z][a-z0-9-]{1,62}`, so a drive (`C:`) is never one, and not `local`, or a workspace's
//! `wrk_[A-Za-z0-9_-]+`; the rest starts at a root as the server roots them (`/`, `~`, `~/`, and
//! on a machine also a drive or `~\`) and never with two slashes (`//`, `\\`: URL-like or UNC).

#[cfg(not(opencode_client_core))]
use std::borrow::Cow;

#[cfg(not(opencode_client_core))]
#[inline]
fn slash_cow(s: &str) -> Cow<'_, str> {
    if s.as_bytes().contains(&b'\\') { Cow::Owned(s.replace('\\', "/")) } else { Cow::Borrowed(s) }
}

/// A machine path split at its machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MachinePath<'a> {
    pub machine: &'a str,
    /// The path on that machine, as written.
    pub path: &'a str,
}

/// `value` as a machine path, or `None` for any other path or URL.
#[cfg(opencode_client_core)]
pub fn parse(value: &str) -> Option<MachinePath<'_>> {
    let parsed = opencode_client_core::machine_path::parse_machine_path(value)?;
    let (machine, path) = value.split_once(':')?;
    debug_assert_eq!(machine, parsed.machine.as_str());
    debug_assert_eq!(path, parsed.path.as_str());
    Some(MachinePath { machine, path })
}

#[cfg(not(opencode_client_core))]
pub fn parse(value: &str) -> Option<MachinePath<'_>> {
    let (machine, path) = value.split_once(':')?;
    let b = machine.as_bytes();
    let named = (2..=63).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
    let workspace = machine
        .strip_prefix("wrk_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'));
    let unc = path.as_bytes().get(..2).is_some_and(|s| s.iter().all(|c| matches!(c, b'/' | b'\\')));
    ((workspace || named && machine != "local") && !unc && rooted(path, workspace)).then_some(MachinePath { machine, path })
}

/// Whether `value` is a machine path.
#[cfg(opencode_client_core)]
pub fn is_machine_path(value: &str) -> bool {
    opencode_client_core::machine_path::is_machine_path(value)
}

#[cfg(not(opencode_client_core))]
pub fn is_machine_path(value: &str) -> bool {
    parse(value).is_some()
}

/// `value` as the server takes it in a query: a drive or `~\` path with `/` separators
/// (`win:C:/Users/kit/a.png`), any other as written. `None` when it's no machine path.
#[cfg(opencode_client_core)]
pub fn canonical(value: &str) -> Option<String> {
    opencode_client_core::machine_path::canonical_machine_path(value)
}

#[cfg(not(opencode_client_core))]
pub fn canonical(value: &str) -> Option<String> {
    let p = parse(value)?;
    let path = if drive(p.path) || p.path.starts_with("~\\") { slash_cow(p.path) } else { Cow::Borrowed(p.path) };
    Some(format!("{}:{path}", p.machine))
}

/// `/` or `~` (`~/`), and on a machine also `~\` or a drive (`C:\`, `C:/`).
#[cfg(not(opencode_client_core))]
fn rooted(path: &str, workspace: bool) -> bool {
    path.starts_with('/') || path == "~" || path.starts_with("~/") || !workspace && (path.starts_with("~\\") || drive(path))
}

/// A machine file split into its parent directory (with trailing `/`) and file name, plus whether
/// the path syntax is Windows (`splitMachineFile`, `packages/app/src/workspaces/files/path.ts`,
/// `opencode#68381`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineFile<'a> {
    pub directory: String,
    pub name: &'a str,
    pub windows: bool,
}

impl MachineFile<'_> {
    /// Whether a directory-listing entry (`entry_path`, canonicalized by the server) names this
    /// file (`machineFileMatches`, `packages/app/src/workspaces/files/path.ts`, `opencode#68381`).
    pub fn matches_entry(&self, entry_path: &str) -> bool {
        let Some(parsed) = parse(entry_path) else { return false };
        let entry_name = match parsed.path.rfind('/') {
            Some(slash) => &parsed.path[slash + 1..],
            None => parsed.path,
        };
        if self.windows || drive_prefix(parsed.path) {
            // ASCII names fold byte for byte (no allocations); others keep the Unicode fold.
            if entry_name.is_ascii() && self.name.is_ascii() {
                return entry_name.eq_ignore_ascii_case(self.name);
            }
            return entry_name.to_lowercase() == self.name.to_lowercase();
        }
        entry_name == self.name
    }
}

/// Splits a machine file path into its parent directory and file name, preserving literal
/// backslashes on POSIX machines and normalizing separators on Windows machines
/// (`splitMachineFile`, `packages/app/src/workspaces/files/path.ts`, `opencode#68381`).
/// Returns `None` for non-machine paths and machine root paths (`gpu:/`, `gpu:~`, `win:C:/`).
#[cfg(opencode_client_core)]
pub fn split_file(input: &str) -> Option<MachineFile<'_>> {
    let split = opencode_client_core::machine_path::split_machine_file(input)?;
    let parsed = parse(input)?;
    let trimmed = if split.windows {
        parsed.path.trim_end_matches(['/', '\\'])
    } else {
        parsed.path.trim_end_matches('/')
    };
    let separator = if split.windows {
        trimmed.rfind(['/', '\\'])
    } else {
        trimmed.rfind('/')
    }?;
    let name = &trimmed[separator + 1..];
    debug_assert_eq!(name, split.name.as_str());
    Some(MachineFile { directory: split.directory, name, windows: split.windows })
}

#[cfg(not(opencode_client_core))]
pub fn split_file(input: &str) -> Option<MachineFile<'_>> {
    let parsed = parse(input)?;
    let windows = drive_prefix(parsed.path) || parsed.path.starts_with("~\\");
    let trimmed = if windows {
        parsed.path.trim_end_matches(['/', '\\'])
    } else {
        parsed.path.trim_end_matches('/')
    };
    let separator = if windows {
        trimmed.rfind(['/', '\\'])
    } else {
        trimmed.rfind('/')
    }?;
    let parent = &trimmed[..=separator];
    let parent_norm = if windows { slash_cow(parent) } else { Cow::Borrowed(parent) };
    let directory = format!("{}:{parent_norm}", parsed.machine);
    Some(MachineFile { directory, name: &trimmed[separator + 1..], windows })
}

#[cfg(not(opencode_client_core))]
fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn drive_prefix(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}
