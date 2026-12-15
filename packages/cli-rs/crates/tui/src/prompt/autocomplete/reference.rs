//! `@alias/…` completion inside a configured reference (`reference-completion.ts`). A reference's directory is
//! listed in the active location, one directory per typed segment, so no other location starts and nothing outside
//! the reference shows.

use std::future::Future;

use opencode_api::error::Error;
use opencode_api::generated::{
    FileListOutput, FileNotFoundError, FileSystemEntry, FileSystemEntryType, ReferenceInfo, RelativePath,
};
use opencode_tui_ui::path::Flavor;

use super::parse;

/// A visible reference an `@` query names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub alias: String,
    pub path: String,
    /// The query after `alias/`, without its line range, to list inside the reference; `None` for the bare alias.
    pub subquery: Option<String>,
}

/// The path flavour of a server's path (`serverPathFlavor`): Windows for a drive, `\\` or `//host` root. Unlike
/// [`Flavor::of`], `//host` is a UNC root, as the server may be a Windows machine whatever this one is.
pub fn server_path_flavor(path: &str) -> Flavor {
    let unc = path.strip_prefix("//").is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'));
    if unc { Flavor::Windows } else { Flavor::of(path) }
}

/// `path.join(directory, relative)` by the server's flavour.
pub fn join_server_path(directory: &str, relative: &str) -> String {
    server_path_flavor(directory).join(&[directory, relative])
}

/// The `file://` URL of an absolute POSIX, drive or UNC path on the server (`serverFileURL`). It sets the URL's
/// path, whose percent-encode set has `^` too.
pub fn server_file_url(path: &str) -> String {
    parse::file_url(server_path_flavor(path), path).replace('^', "%5E")
}

/// The search for an `@` query: without a complete `#start(-end)` suffix, or a bare `#` while a range is typed.
pub fn mention_search_base(query: &str) -> &str {
    let base = parse::file_line_range(query).0;
    if base.len() > 1 { base.strip_suffix('#').unwrap_or(base) } else { base }
}

/// The visible reference `query` names: `alias` exactly, else the longest `alias/` it starts with.
pub fn match_query(query: &str, references: &[ReferenceInfo]) -> Option<Match> {
    let base = mention_search_base(query);
    let visible = references.iter().filter(|reference| reference.hidden != Some(true));
    let matched = |reference: &ReferenceInfo, subquery: Option<&str>| Match {
        alias: reference.name.clone(),
        path: reference.path.0.clone(),
        subquery: subquery.map(str::to_owned),
    };
    if let Some(exact) = visible.clone().find(|reference| reference.name == base) {
        return Some(matched(exact, None));
    }
    // The first of the longest, as a stable sort by length takes it.
    let (reference, subquery) = visible
        .filter_map(|reference| Some((reference, base.strip_prefix(reference.name.as_str())?.strip_prefix('/')?)))
        .min_by_key(|(reference, _)| std::cmp::Reverse(reference.name.len()))?;
    Some(matched(reference, Some(subquery)))
}

/// The mention path (`alias/…`, `/`-separated, a directory ending in `/`) and the server path of an entry listed
/// inside the reference at `root`, unless it leaves the reference (`resolveReferenceFile`).
pub fn resolve_file(root: &str, alias: &str, path: &str, is_directory: bool) -> Option<(String, String)> {
    let flavor = server_path_flavor(root);
    let trimmed = match flavor {
        Flavor::Windows => path.strip_prefix(".\\").or_else(|| path.strip_prefix("./")).unwrap_or(path),
        Flavor::Posix => path.strip_prefix("./").unwrap_or(path),
    };
    if trimmed.is_empty() || flavor.is_absolute(trimmed) {
        return None;
    }
    let relative = flavor.relative(root, &flavor.resolve(&[root, trimmed]));
    if relative.is_empty() || flavor.outside(&relative) {
        return None;
    }
    let shown = match flavor {
        Flavor::Windows => relative.replace('\\', "/"),
        Flavor::Posix => relative.clone(),
    };
    let shown = shown.trim_start_matches('/');
    if shown.is_empty() {
        return None;
    }
    let (shown, server) = match is_directory {
        true if shown.ends_with('/') => (shown.to_owned(), format!("{relative}{}", flavor.sep())),
        true => (format!("{shown}/"), format!("{relative}{}", flavor.sep())),
        false => (shown.to_owned(), relative),
    };
    Some((format!("{alias}/{shown}"), flavor.join(&[root, &server])))
}

/// The entries inside the reference at `reference` that `subquery` names, as paths relative to it
/// (`listReferenceEntries`). `list` lists one server directory in the active location, whose `directory` is the
/// fallback base for listed paths. Each directory segment must be listed as a directory, so a symlink, which is not,
/// is never followed; `..` and absolute segments list nothing. `None` when the reference cannot be listed.
pub async fn list_entries<F, R>(
    list: F,
    directory: &str,
    reference: &str,
    subquery: &str,
    limit: usize,
) -> Option<Vec<FileSystemEntry>>
where
    F: Fn(String) -> R,
    R: Future<Output = Result<FileListOutput, Error>>,
{
    let flavor = server_path_flavor(reference);
    let (subdirectory, leaf) = subquery.rsplit_once('/').unwrap_or(("", subquery));
    let leaf = leaf.to_lowercase();
    if !subdirectory.is_empty() && flavor.is_absolute(subdirectory) {
        return Some(Vec::new());
    }
    let segments: Vec<&str> = match flavor {
        _ if subdirectory.is_empty() => Vec::new(),
        Flavor::Windows => subdirectory.split(['/', '\\']).collect(),
        Flavor::Posix => subdirectory.split('/').collect(),
    };
    if segments.contains(&"..") {
        return Some(Vec::new());
    }
    let listed = list(reference.to_owned()).await.ok()?;
    let mut entries = direct_entries(flavor, directory, reference, reference, listed);
    for segment in segments.into_iter().filter(|segment| !segment.is_empty() && *segment != ".") {
        let Some(next) = entries.into_iter().find(|entry| entry.is_directory() && entry.name == segment) else {
            return Some(Vec::new());
        };
        let listed = match list(next.absolute.clone()).await {
            Ok(listed) => listed,
            // The directory went away after its parent listed it.
            Err(error) if error.declared().is_some_and(|declared| declared.is::<FileNotFoundError>()) => {
                return Some(Vec::new());
            }
            Err(_) => return None,
        };
        entries = direct_entries(flavor, directory, &next.absolute, reference, listed);
    }
    let entries = entries.into_iter().filter(|entry| leaf.is_empty() || entry.name.to_lowercase().contains(&leaf));
    Some(
        entries
            .take(limit)
            .map(|entry| FileSystemEntry {
                path: RelativePath(match entry.is_directory() {
                    true => format!("{}{}", entry.relative, flavor.sep()),
                    false => entry.relative,
                }),
                r#type: entry.kind,
            })
            .collect(),
    )
}

/// A listed entry directly inside the directory walked to.
struct Direct {
    name: String,
    /// Relative to the reference.
    relative: String,
    absolute: String,
    kind: FileSystemEntryType,
}

impl Direct {
    fn is_directory(&self) -> bool {
        self.kind == FileSystemEntryType::Directory
    }
}

/// The entries of `listed` directly inside `current` and inside `reference` (`listDirectEntries`). Listed paths are
/// relative to the listing's location directory, else `directory`.
fn direct_entries(
    flavor: Flavor,
    directory: &str,
    current: &str,
    reference: &str,
    listed: FileListOutput,
) -> Vec<Direct> {
    let base = match listed.location.directory.0.as_str() {
        "" => directory,
        base => base,
    };
    listed
        .data
        .into_iter()
        .filter_map(|entry| {
            let absolute = flavor.resolve(&[base, &entry.path.0]);
            let name = flavor.relative(current, &absolute);
            let parent = name == "." || name == "..";
            if name.is_empty() || parent || name.contains(flavor.sep()) || flavor.is_absolute(&name) {
                return None;
            }
            let relative = flavor.relative(reference, &absolute);
            if relative.is_empty() || flavor.outside(&relative) {
                return None;
            }
            Some(Direct { name, relative, absolute, kind: entry.r#type })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures_util::FutureExt;
    use opencode_api::error::DeclaredError;
    use serde_json::{Value, json};

    use super::*;

    fn references(value: Value) -> Vec<ReferenceInfo> {
        serde_json::from_value(value).unwrap()
    }

    fn named(alias: &str, path: &str, subquery: Option<&str>) -> Option<Match> {
        Some(Match { alias: alias.into(), path: path.into(), subquery: subquery.map(str::to_owned) })
    }

    #[test]
    fn a_bare_alias_stays_and_a_nested_query_lists_without_its_line_range() {
        let references = references(json!([
            { "name": "home", "path": "/Users/alice/notes", "hidden": false, "source": { "type": "local", "path": "/n" } },
            { "name": "docs", "path": "/refs/docs", "source": { "type": "local", "path": "/refs/docs" } },
            { "name": "secret", "path": "/refs/secret", "hidden": true, "source": { "type": "local", "path": "/s" } },
        ]));
        let home = |subquery| named("home", "/Users/alice/notes", subquery);
        assert_eq!(match_query("home", &references), home(None));
        assert_eq!(match_query("home#10-20", &references), home(None));
        assert_eq!(match_query("home/", &references), home(Some("")));
        assert_eq!(match_query("home/guides/intro.md#12-20", &references), home(Some("guides/intro.md")));
        assert_eq!(match_query("home/guides/intro.md#", &references), home(Some("guides/intro.md")));
        assert_eq!(mention_search_base("home/guides/intro.md#bad"), "home/guides/intro.md#bad");
        assert_eq!(mention_search_base("#"), "#");
        assert_eq!(mention_search_base("a#"), "a");
        for query in ["secret", "secret/", "homepage", "homepage/index.ts", "Home/", "/home/"] {
            assert_eq!(match_query(query, &references), None, "{query}");
        }
    }

    #[test]
    fn the_longest_alias_wins_and_the_first_of_two_alike() {
        let references = references(json!([
            { "name": "a", "path": "/a", "source": { "type": "local", "path": "/a" } },
            { "name": "a/b", "path": "/ab", "source": { "type": "local", "path": "/ab" } },
            { "name": "a/b", "path": "/ab2", "source": { "type": "local", "path": "/ab2" } },
        ]));
        assert_eq!(match_query("a/b/c", &references), named("a/b", "/ab", Some("c")));
        assert_eq!(match_query("a/b", &references), named("a/b", "/ab", None));
        assert_eq!(match_query("a/bc", &references), named("a", "/a", Some("bc")));
    }

    #[test]
    fn posix_drive_and_unc_paths_resolve_and_escapes_are_refused() {
        assert_eq!(server_path_flavor("/srv/docs"), Flavor::Posix);
        assert_eq!(server_path_flavor("C:\\srv\\docs"), Flavor::Windows);
        assert_eq!(server_path_flavor("c:/srv"), Flavor::Windows);
        assert_eq!(server_path_flavor("\\\\server\\share"), Flavor::Windows);
        assert_eq!(server_path_flavor("//server/share"), Flavor::Windows);
        assert_eq!(server_path_flavor("///srv"), Flavor::Posix);
        assert_eq!(join_server_path("/srv/docs", "a/b.ts"), "/srv/docs/a/b.ts");
        assert_eq!(join_server_path("C:\\srv\\docs", "a\\b.ts"), "C:\\srv\\docs\\a\\b.ts");

        let pair = |display: &str, server: &str| Some((display.to_owned(), server.to_owned()));
        let notes = "/Users/alice/notes";
        assert_eq!(resolve_file(notes, "home", "sub/", true), pair("home/sub/", "/Users/alice/notes/sub/"));
        assert_eq!(
            resolve_file(notes, "home", "a\\b.txt", false),
            pair("home/a\\b.txt", "/Users/alice/notes/a\\b.txt")
        );
        assert_eq!(resolve_file(notes, "home", "./a.md", false), pair("home/a.md", "/Users/alice/notes/a.md"));
        let docs = "C:\\Users\\dev\\docs";
        assert_eq!(resolve_file(docs, "win", "src\\", true), pair("win/src/", "C:\\Users\\dev\\docs\\src\\"));
        let unc = "\\\\server\\share\\docs";
        let expected = pair("unc/sub/a.md", "\\\\server\\share\\docs\\sub\\a.md");
        assert_eq!(resolve_file(unc, "unc", "sub\\a.md", false), expected);
        for (root, path) in [
            (notes, "../secret.txt"),
            (notes, "/etc/passwd"),
            (notes, "a/../../x"),
            (notes, ""),
            (notes, "."),
            (docs, "..\\secret.txt"),
            (docs, "D:\\x"),
            (docs, "\\x"),
            (unc, "..\\..\\other\\x"),
        ] {
            assert_eq!(resolve_file(root, "x", path, false), None, "{root} {path}");
        }

        assert_eq!(server_file_url("/srv/docs/a b#1?2%3.md"), "file:///srv/docs/a%20b%231%3F2%253.md");
        assert_eq!(server_file_url("/srv/docs/tab\tcr\rlf\n.txt"), "file:///srv/docs/tab%09cr%0Dlf%0A.txt");
        assert_eq!(server_file_url("/srv/docs/back\\slash.txt"), "file:///srv/docs/back%5Cslash.txt");
        assert_eq!(server_file_url("/srv/a^b'(c)[d]|e"), "file:///srv/a%5Eb'(c)[d]|e");
        assert_eq!(server_file_url("C:\\refs\\a^b.md"), "file:///C:/refs/a%5Eb.md");
        assert_eq!(server_file_url("C:\\Users\\dev\\docs\\a b.md"), "file:///C:/Users/dev/docs/a%20b.md");
        assert_eq!(server_file_url("\\\\server\\share\\docs\\a b.md"), "file://server/share/docs/a%20b.md");
        assert_eq!(server_file_url("//server/share/docs/a b.md"), "file://server/share/docs/a%20b.md");
    }

    /// A server whose listing of a path `answer` gives, else `FileNotFoundError`, logging each path in `calls`.
    fn lister<'a>(
        directory: &'static str,
        calls: &'a RefCell<Vec<String>>,
        answer: impl Fn(&str) -> Option<Value> + 'a,
    ) -> impl Fn(String) -> std::future::Ready<Result<FileListOutput, Error>> + 'a {
        move |path| {
            calls.borrow_mut().push(path.clone());
            let body = json!({ "_tag": "FileNotFoundError", "path": path, "message": "Not found" });
            std::future::ready(match answer(&path) {
                Some(data) => {
                    Ok(serde_json::from_value(json!({ "location": { "directory": directory }, "data": data })).unwrap())
                }
                None => Err(Error::Declared(Box::new(DeclaredError::new(404, body)))),
            })
        }
    }

    fn entries(listed: &[(&str, FileSystemEntryType)]) -> Option<Vec<FileSystemEntry>> {
        let entry = |(path, kind): &(&str, FileSystemEntryType)| FileSystemEntry {
            path: RelativePath((*path).into()),
            r#type: kind.clone(),
        };
        Some(listed.iter().map(entry).collect())
    }

    #[test]
    fn listing_walks_listed_directories_in_the_active_location_and_refuses_escapes_and_symlinks() {
        use FileSystemEntryType::{Directory, File};
        let calls = RefCell::new(Vec::new());
        let posix = lister("/project", &calls, |path| match path {
            "/refs/home/guides" => Some(json!([{ "path": "../refs/home/guides/intro.md", "type": "file" }])),
            "/refs/home" => Some(json!([
                { "path": "../refs/home/guides/", "type": "directory" },
                { "path": "../refs/home/README.md", "type": "file" },
                { "path": "../refs/home/guides/deep.md", "type": "file" },
                { "path": "../other/leak.txt", "type": "file" },
                { "path": "../refs", "type": "directory" },
            ])),
            _ => None,
        });
        let list = |subquery, limit| list_entries(&posix, "/project", "/refs/home", subquery, limit).now_or_never();
        assert_eq!(list("", 20).unwrap(), entries(&[("guides/", Directory), ("README.md", File)]));
        assert_eq!(list("", 1).unwrap(), entries(&[("guides/", Directory)]));
        assert_eq!(list("guides/in", 20).unwrap(), entries(&[("guides/intro.md", File)]));
        assert_eq!(list("./guides//IN", 20).unwrap(), entries(&[("guides/intro.md", File)]));
        assert_eq!(list("read", 20).unwrap(), entries(&[("README.md", File)]));
        // A symlink is not listed as a directory, so the walk never descends into it.
        for subquery in ["link/", "README.md/", "../etc/passwd", "guides/../../etc/", "/etc/"] {
            assert_eq!(list(subquery, 20).unwrap(), Some(Vec::new()), "{subquery}");
        }
        assert!(calls.borrow().iter().all(|path| path == "/refs/home" || path == "/refs/home/guides"), "{calls:?}");

        // The reference itself missing fails; a directory gone during the walk lists nothing.
        let gone = list_entries(&posix, "/project", "/refs/gone", "", 20).now_or_never().unwrap();
        assert_eq!(gone, None);
        let racing = lister("/project", &calls, |path| {
            (path == "/refs/home").then(|| json!([{ "path": "../refs/home/guides/", "type": "directory" }]))
        });
        let listed = list_entries(&racing, "/project", "/refs/home", "guides/", 20).now_or_never().unwrap();
        assert_eq!(listed, Some(Vec::new()));

        let windows = lister("C:\\proj", &calls, |_| {
            Some(json!([
                { "path": "..\\refs\\docs\\src\\", "type": "directory" },
                { "path": "..\\refs\\docs\\README.md", "type": "file" },
            ]))
        });
        let listed = list_entries(&windows, "C:\\proj", "C:\\refs\\docs", "", 20).now_or_never().unwrap();
        assert_eq!(listed, entries(&[("src\\", Directory), ("README.md", File)]));
        let listed = list_entries(&windows, "C:\\proj", "C:\\refs\\docs", "..\\x/", 20).now_or_never().unwrap();
        assert_eq!(listed, Some(Vec::new()));
        // A listing without a location directory resolves against the active one.
        let bare = lister("", &calls, |_| Some(json!([{ "path": "../refs/home/a.md", "type": "file" }])));
        let listed = list_entries(&bare, "/project", "/refs/home", "", 20).now_or_never().unwrap();
        assert_eq!(listed, entries(&[("a.md", File)]));
    }
}
