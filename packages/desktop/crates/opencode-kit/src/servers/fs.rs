//! The remote folder picker's reads: a server's directories through `/api/fs`, for a server
//! whose files aren't this computer's (WSL, SSH, another machine), where the native folder
//! dialog can't reach (`workspaces/selection/domain.ts:404-417`, `picker.tsx:29-76`). Blocking,
//! so off the app's thread only.

mod cache;
mod find;
mod wire;

pub(crate) use cache::normalize_rel_dir;

use std::time::Duration;

use super::probe::{HttpBase, RequestError};
use crate::async_task::BoxFuture;
use crate::client::Server;
use crate::wire_error::WireError;

/// Drops all cached `/api/fs/list` misses and `/api/fs/find` results for `endpoint`.
pub fn invalidate_server(endpoint: &str) { cache::invalidate_server(endpoint); find::invalidate_server(endpoint); }

/// Drops cached `/api/fs/list` misses and `/api/fs/find` results overlapping `(endpoint, dir, rel_dir)`.
pub fn invalidate_dir(endpoint: &str, dir: &str, rel_dir: &str) { cache::invalidate_dir(endpoint, dir, rel_dir); find::invalidate_dir(endpoint, dir, rel_dir); }

/// Drops cached `/api/fs/list` misses and `/api/fs/find` results overlapping `rel_path`.
pub fn invalidate_file(endpoint: &str, dir: &str, rel_path: &str) { cache::invalidate_file(endpoint, dir, rel_path); find::invalidate_file(endpoint, dir, rel_path); }

/// Drops cached `/api/fs/find` results overlapping `(endpoint, dir)` without clearing `/api/fs/list` misses.
pub fn invalidate_find_dir(endpoint: &str, dir: &str) { find::invalidate_dir(endpoint, dir, ""); }

/// Drops cached `/api/fs/find` results overlapping `(endpoint, dir, rel_path)` without clearing `/api/fs/list` misses.
pub fn invalidate_find_file(endpoint: &str, dir: &str, rel_path: &str) { find::invalidate_file(endpoint, dir, rel_path); }

/// Clears all cached `/api/fs/list` and `/api/fs/find` entries and releases spare capacity.
pub fn clear_cache() { cache::clear_cache(); find::clear_cache(); }

/// Approximate heap bytes retained by the shared `/api/fs/list` and `/api/fs/find` caches.
pub fn estimated_bytes() -> usize { cache::estimated_bytes().saturating_add(find::estimated_bytes()) }

/// What an entry is (`FileSystemEntry.type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    File,
    Directory,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Directory => "directory",
        }
    }
}

/// One entry, with its absolute path on the server (`listPickerDirectory`'s items).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub absolute: String,
}

/// A listing and the directory the server resolved its location to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Listing {
    pub location: String,
    pub entries: Vec<Entry>,
}

/// How long one listing may take before the picker gives up on it.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(15);

enum ListStart {
    #[cfg(not(target_arch = "wasm32"))]
    Ready(Listing),
    Fetch(String, cache::Flight),
}

enum FindStart {
    Hit(Vec<String>),
    Fetch(String, find::Ticket),
}

enum EntriesStart {
    #[cfg(not(target_arch = "wasm32"))]
    Ready(Option<Vec<(String, bool)>>),
    Fetch(String, cache::Flight),
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn server_for(http: &HttpBase) -> Server {
    http.apply_auth(Server::anonymous(http.url.trim_end_matches('/')))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn find_url(location: Option<&str>, query: &str, kind: Option<Kind>, limit: Option<u32>) -> String {
    let limit = limit.map(|l| l.to_string());
    let params = [
        location.map(|d| ("location%5Bdirectory%5D", d)),
        Some(("query", query)),
        kind.map(|k| ("type", k.name())),
        limit.as_deref().map(|l| ("limit", l)),
    ];
    with_query("/api/fs/find", &params)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_listing(res: Result<wire::RawListing, WireError>) -> Result<Listing, RequestError> {
    res.map_err(RequestError::from)?.into_listing()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_list_server(
    server: &Server,
    location: Option<&str>,
    path: Option<&str>,
    timeout: Duration,
    fresh: bool,
) -> Result<ListStart, RequestError> {
    let query = [location.map(|d| ("location%5Bdirectory%5D", d)), path.map(|p| ("path", p))];
    let url = with_query("/api/fs/list", &query);
    let (dir_key, rel_key) = (location.unwrap_or(""), path.unwrap_or(""));
    let auth = server.auth_header();
    let flight = match cache::acquire(&server.base, auth, dir_key, rel_key, fresh, timeout) {
        cache::Acquire::Miss(kind) => return Err(RequestError::from(kind.into_wire_error(&url))),
        #[cfg(not(target_arch = "wasm32"))]
        cache::Acquire::Shared(cache::SharedOutcome::Listing(listing)) => return Ok(ListStart::Ready(listing)),
        #[cfg(not(target_arch = "wasm32"))]
        cache::Acquire::Shared(_) => cache::standalone(&server.base, auth, dir_key, rel_key),
        cache::Acquire::Fetch(flight) => flight,
    };
    Ok(ListStart::Fetch(url, flight))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_list_server(
    flight: cache::Flight,
    res: Result<wire::RawListing, WireError>,
    fallback: Option<&str>,
) -> Result<Listing, RequestError> {
    let raw = match res {
        Ok(raw) => raw,
        Err(err) => {
            flight.complete_err(&err);
            return Err(RequestError::from(err));
        }
    };
    let listing = match fallback {
        Some(dir) => raw.into_listing_or(dir)?,
        None => raw.into_listing()?,
    };
    flight.complete_listing(&listing);
    Ok(listing)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_find_paths(
    server: &Server,
    directory: &str,
    query: &str,
    files_only: bool,
    limit: Option<usize>,
) -> FindStart {
    let ticket = match find::lookup(&server.base, server.auth_header(), directory, query, files_only, limit) {
        find::Lookup::Hit(paths) => return FindStart::Hit(paths),
        find::Lookup::Miss(ticket) => ticket,
    };
    let mut url = format!(
        "/api/fs/find?location%5Bdirectory%5D={}&query={}",
        crate::client::encode_component(directory),
        crate::client::encode_component(query),
    );
    if files_only {
        url.push_str("&type=file");
    }
    if let Some(limit) = limit {
        url.push_str("&limit=");
        url.push_str(&limit.to_string());
    }
    FindStart::Fetch(url, ticket)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_find_paths(
    ticket: find::Ticket,
    res: Result<Option<Vec<String>>, WireError>,
) -> Result<Option<Vec<String>>, WireError> {
    let paths = res?;
    if let Some(paths) = &paths {
        ticket.store(paths);
    }
    Ok(paths)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_list_entries(server: &Server, directory: &str, rel_dir: &str) -> Result<EntriesStart, WireError> {
    let mut url = format!("/api/fs/list?location%5Bdirectory%5D={}", crate::client::encode_component(directory));
    if !rel_dir.is_empty() {
        url.push_str("&path=");
        url.push_str(&crate::client::encode_component(rel_dir));
    }
    let auth = server.auth_header();
    let flight = match cache::acquire(&server.base, auth, directory, rel_dir, false, LIST_TIMEOUT) {
        cache::Acquire::Miss(kind) => return Err(kind.into_wire_error(&url)),
        #[cfg(not(target_arch = "wasm32"))]
        cache::Acquire::Shared(cache::SharedOutcome::Entries(entries)) => return Ok(EntriesStart::Ready(entries)),
        #[cfg(not(target_arch = "wasm32"))]
        cache::Acquire::Shared(_) => cache::standalone(&server.base, auth, directory, rel_dir),
        cache::Acquire::Fetch(flight) => flight,
    };
    Ok(EntriesStart::Fetch(url, flight))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_list_entries(
    flight: cache::Flight,
    res: Result<Option<Vec<(String, bool)>>, WireError>,
) -> Result<Option<Vec<(String, bool)>>, WireError> {
    match res {
        Ok(entries) => {
            flight.complete_entries(&entries);
            Ok(entries)
        }
        Err(err) => {
            flight.complete_err(&err);
            Err(err)
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn prepare_list_dir_paths(server: &Server, location: &str, path: &str) -> Option<(String, cache::Flight)> {
    let url = format!(
        "/api/fs/list?location%5Bdirectory%5D={}&path={}",
        crate::client::encode_component(location),
        crate::client::encode_component(path),
    );
    match cache::acquire(&server.base, server.auth_header(), location, path, false, LIST_TIMEOUT) {
        cache::Acquire::Miss(_) => None,
        cache::Acquire::Fetch(flight) => Some((url, flight)),
    }
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn finish_list_dir_paths(
    flight: cache::Flight,
    res: Result<Option<(String, Vec<String>)>, WireError>,
) -> Option<(String, Vec<String>)> {
    match res {
        Ok(Some(pair)) => {
            flight.complete_ok();
            Some(pair)
        }
        Ok(None) => None,
        Err(err) => {
            flight.complete_err(&err);
            None
        }
    }
}

/// `GET /api/fs/list` (`client.file.list`): `path`'s entries, relative to `location` (the
/// server's own directory when None), streamed directly from UTF-8 JSON bytes.
pub async fn list(http: &HttpBase, location: Option<&str>, path: Option<&str>, timeout: Duration) -> Result<Listing, RequestError> {
    let server = server_for(http);
    list_server_inner(&server, location, path, timeout, false, false).await
}

/// `GET /api/fs/find` (`client.file.find`): entries matching `query` under `location`,
/// streamed directly from UTF-8 JSON bytes.
pub async fn find(http: &HttpBase, location: Option<&str>, query: &str, kind: Option<Kind>, limit: Option<u32>, timeout: Duration) -> Result<Listing, RequestError> {
    let url = find_url(location, query, kind, limit);
    get_listing(http, &url, timeout).await
}

// Cold `/api/fs` listing and search helpers are outlined behind `BoxFuture` (`+ Send` on native,
// `!Send`-compatible on `wasm32`) to keep duplicated `Server` HTTP futures out of callers.
#[cold]
#[inline(never)]
fn get_listing<'a>(http: &'a HttpBase, path: &'a str, timeout: Duration) -> BoxFuture<'a, Result<Listing, RequestError>> {
    Box::pin(async move {
        let server = server_for(http);
        let res = server
            .get_json_within_with(path, timeout, wire::parse_listing_bytes)
            .await;
        drop(server);
        finish_listing(res)
    })
}

/// Streams `GET /api/fs/list` on an existing [`Server`] connection without building a
/// `serde_json::Value` DOM.
pub(crate) async fn list_from_server(
    server: &Server,
    location: &str,
    path: &str,
) -> Result<Listing, RequestError> {
    list_server_inner(server, Some(location), Some(path), LIST_TIMEOUT, false, false).await
}

/// Streams `GET /api/fs/list` on an existing [`Server`] with an optional `location` and a `fresh`
/// flag that bypasses the shared negative-404 cache and in-flight coalescing. Falls back to
/// `location.or(Some(path))` when the response omits `location.directory`.
pub async fn list_server_dir(
    server: &Server,
    location: Option<&str>,
    path: &str,
    fresh: bool,
) -> Result<Listing, RequestError> {
    list_server_inner(server, location, Some(path), LIST_TIMEOUT, fresh, true).await
}

#[cold]
#[inline(never)]
fn list_server_inner<'a>(
    server: &'a Server,
    location: Option<&'a str>,
    path: Option<&'a str>,
    timeout: Duration,
    fresh: bool,
    fallback_location: bool,
) -> BoxFuture<'a, Result<Listing, RequestError>> {
    Box::pin(async move {
        #[cfg(not(target_arch = "wasm32"))]
        let (url, flight) = match prepare_list_server(server, location, path, timeout, fresh)? {
            ListStart::Ready(listing) => return Ok(listing),
            ListStart::Fetch(url, flight) => (url, flight),
        };
        #[cfg(target_arch = "wasm32")]
        let ListStart::Fetch(url, flight) = prepare_list_server(server, location, path, timeout, fresh)?;
        let res = server.get_json_within_with(&url, timeout, wire::parse_listing_bytes).await;
        drop(url);
        finish_list_server(flight, res, fallback_location.then_some(location.or(path).unwrap_or("")))
    })
}

/// `GET /api/fs/find` paths streamed directly from UTF-8 JSON bytes without building a
/// `serde_json::Value` DOM. Returns `Ok(None)` when the JSON payload has no `"data"` array and
/// is not itself an array (leaving malformed envelopes uncached). When `files_only` is true,
/// requests `&type=file` and skips `"directory"` entries; `limit` appends `&limit=<n>`.
pub async fn find_paths_opt(server: &Server, directory: &str, query: &str, files_only: bool, limit: Option<usize>) -> Result<Option<Vec<String>>, WireError> {
    find_paths_opt_boxed(server, directory, query, files_only, limit).await
}
#[cold]
#[inline(never)]
fn find_paths_opt_boxed<'a>(
    server: &'a Server,
    directory: &'a str,
    query: &'a str,
    files_only: bool,
    limit: Option<usize>,
) -> BoxFuture<'a, Result<Option<Vec<String>>, WireError>> {
    Box::pin(async move {
        let (url, ticket) = match prepare_find_paths(server, directory, query, files_only, limit) {
            FindStart::Hit(paths) => return Ok(Some(paths)),
            FindStart::Fetch(url, ticket) => (url, ticket),
        };
        let res = server
            .get_json_within_with(&url, LIST_TIMEOUT, |bytes| wire::parse_find_paths_bytes(bytes, files_only))
            .await;
        drop(url);
        finish_find_paths(ticket, res)
    })
}

/// `GET /api/fs/find` paths (see [`find_paths_opt`]), treating payloads without a `"data"` or
/// top-level array as an empty list.
pub async fn find_paths(server: &Server, directory: &str, query: &str, files_only: bool, limit: Option<usize>) -> Result<Vec<String>, WireError> {
    Ok(find_paths_opt_boxed(server, directory, query, files_only, limit).await?.unwrap_or_default())
}

/// `GET /api/fs/list` direct `(path, is_dir)` pairs streamed directly from UTF-8 JSON bytes.
/// Returns `Ok(None)` when the JSON payload has no `"data"` array and is not itself an array
/// (distinguishing an invalid/empty payload from a legitimately empty directory `Ok(Some([]))`).
pub async fn list_entries(server: &Server, directory: &str, rel_dir: &str) -> Result<Option<Vec<(String, bool)>>, WireError> {
    list_entries_boxed(server, directory, rel_dir).await
}
type ListEntriesResult = Result<Option<Vec<(String, bool)>>, WireError>;
#[cold]
#[inline(never)]
fn list_entries_boxed<'a>(
    server: &'a Server,
    directory: &'a str,
    rel_dir: &'a str,
) -> BoxFuture<'a, ListEntriesResult> {
    Box::pin(async move {
        #[cfg(not(target_arch = "wasm32"))]
        let (url, flight) = match prepare_list_entries(server, directory, rel_dir)? {
            EntriesStart::Ready(entries) => return Ok(entries),
            EntriesStart::Fetch(url, flight) => (url, flight),
        };
        #[cfg(target_arch = "wasm32")]
        let EntriesStart::Fetch(url, flight) = prepare_list_entries(server, directory, rel_dir)?;
        let res = server.get_json_within_with(&url, LIST_TIMEOUT, wire::parse_list_entries_bytes).await;
        drop(url);
        finish_list_entries(flight, res)
    })
}

/// `wasm32`-only `GET /api/fs/list` directory-path reader for `/cd` completion.
///
/// Keeps `mentions_search` off `list_server_inner`, [`Listing`], and [`RequestError`] (which
/// `remote_picker` uses via [`list_server_dir`]) so `rune split` does not hoist the full listing
/// pipeline into eager `shared.wasm`. Preserves the exact URL, encoding, timeout, negative-404
/// cache, and strict `location.directory` + `data` requirements of `list_from_server`.
#[cfg(target_arch = "wasm32")]
pub async fn list_dir_paths(server: &Server, location: &str, path: &str) -> Option<(String, Vec<String>)> {
    list_dir_paths_boxed(server, location, path).await
}
#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn list_dir_paths_boxed<'a>(
    server: &'a Server,
    location: &'a str,
    path: &'a str,
) -> BoxFuture<'a, Option<(String, Vec<String>)>> {
    Box::pin(async move {
        let (url, flight) = prepare_list_dir_paths(server, location, path)?;
        let res = server.get_json_within_with(&url, LIST_TIMEOUT, wire::parse_dir_paths_bytes).await;
        drop(url);
        finish_list_dir_paths(flight, res)
    })
}

/// Streams `/api/skill` JSON bytes to extract the non-empty `"content"` of the first entry whose
/// `"path"` equals `target_path`, skipping non-matching entries without retaining a DOM.
pub fn find_skill_content_bytes(bytes: &[u8], target_path: &str) -> Option<String> {
    wire::parse_skill_content_bytes(bytes, target_path).ok().flatten()
}

/// `GET path` and reports whether the JSON body is a non-empty array (`[x, …]`) or an object
/// whose `"data"` field is a non-empty array, validating JSON strictly while draining entries
/// without allocating a `serde_json::Value` DOM or retaining large patch strings.
pub async fn has_non_empty_list(server: &Server, path: &str) -> Result<bool, WireError> {
    server.get_json_within_with(path, LIST_TIMEOUT, wire::parse_non_empty_list_bytes).await
}

/// `GET path` and validates that the server answered with 2xx valid JSON without building a
/// `serde_json::Value` DOM.
pub async fn check_json_ok(server: &Server, path: &str) -> Result<(), WireError> {
    server.get_json_within_with(path, LIST_TIMEOUT, wire::validate_json_bytes).await
}

fn with_query(path: &str, params: &[Option<(&str, &str)>]) -> String {
    let q: Vec<String> = params.iter().flatten().map(|(k, v)| format!("{k}={}", crate::client::encode_component(v))).collect();
    if q.is_empty() { path.to_owned() } else { format!("{path}?{}", q.join("&")) }
}


/// `pickerAbsolutePath` (`domain.ts:77-82`): `input` as is when rooted, else under `current`,
/// with `.` and `..` resolved and forward slashes.
pub fn absolute_path(input: &str, current: &str) -> String {
    let value = normalize_drive(input);
    let absolute = if root(&value).is_empty() { join(current, &value) } else { value };
    canonical(&absolute)
}

/// `canonicalPickerPath` (`domain.ts:88-107`).
pub fn canonical(path: &str) -> String {
    let value = normalize_drive(path);
    let root = root(&value);
    let mut out: Vec<&str> = Vec::new();
    for part in value[root.len()..].split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    join(&root, &out.join("/"))
}

/// `normalizePickerPath` (`domain.ts:278-284`): forward slashes, runs of them collapsed except a
/// UNC path's leading pair.
fn normalize(input: &str) -> String {
    let value = input.replace('\\', "/");
    let collapse = |s: &str| {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if !(c == '/' && out.ends_with('/')) {
                out.push(c);
            }
        }
        out
    };
    if value.starts_with("//") && !value.starts_with("///") {
        return format!("//{}", collapse(&value[2..]));
    }
    collapse(&value)
}

/// `normalizePickerDrive` (`domain.ts:286-292`): a bare drive gets its root slash.
fn normalize_drive(input: &str) -> String {
    let value = normalize(input);
    if is_drive(&value) { format!("{value}/") } else { value }
}

fn has_drive_prefix(b: &[u8]) -> bool {
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_drive(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 2 && has_drive_prefix(b)
}

/// `trimPickerPath` (`domain.ts:294-300`).
fn trim(input: &str) -> String {
    let value = normalize_drive(input);
    let b = value.as_bytes();
    if value == "/" || value == "//" || (b.len() == 3 && has_drive_prefix(b) && b[2] == b'/') {
        return value;
    }
    value.trim_end_matches('/').to_owned()
}

/// `joinPickerPath` (`domain.ts:302-313`).
fn join(base: &str, relative: &str) -> String {
    let root = trim(base);
    let path = trim(relative);
    let path = path.trim_start_matches('/');
    if root.is_empty() {
        return path.to_owned();
    }
    if path.is_empty() {
        return root;
    }
    let sep = if root.ends_with('/') { "" } else { "/" };
    [root.as_str(), sep, path].concat()
}

/// `pickerRoot` (`domain.ts:315-330`): `//server/share`, `/`, `C:/`, or none.
fn root(input: &str) -> String {
    let value = normalize_drive(input);
    if let Some(rest) = value.strip_prefix("//") {
        let mut parts = rest.split('/');
        return match (parts.next(), parts.next()) {
            (Some(server), Some(share)) if !server.is_empty() && !share.is_empty() => format!("//{server}/{share}"),
            _ => "//".to_owned(),
        };
    }
    if value.starts_with('/') {
        return "/".to_owned();
    }
    let b = value.as_bytes();
    if b.len() >= 3 && has_drive_prefix(b) && b[2] == b'/' {
        return value[..3].to_owned();
    }
    String::new()
}

/// The directory a typed `/cd` path lists, the prefix to keep as typed, and the part left to
/// match (`directoryCompletionSearch`, `packages/app/src/composer/directory-completion.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionSearch {
    pub directory: String,
    pub prefix: String,
    pub query: String,
}

/// The TUI's `/cd` completion (`packages/tui/src/prompt/directory-completion.ts`) on
/// browser-safe paths: list the directory the typed path is in, and keep the path as typed
/// (`~/`, `/`, `../` or relative to the session).
pub fn completion_search(query: &str, directory: &str, home: &str) -> CompletionSearch {
    if query == "~" {
        return CompletionSearch { directory: home.to_owned(), prefix: "~/".to_owned(), query: String::new() };
    }
    if let Some(rest) = query.strip_prefix("~/") {
        return completion_scoped(rest, home, "~/");
    }
    // The path itself, listed first when it names a directory with nothing left to match.
    if is_parent_only(query) {
        return CompletionSearch { directory: absolute_path(query, directory), prefix: format!("{query}/"), query: String::new() };
    }
    if let Some(rest) = query.strip_prefix('/') {
        let root = root(directory);
        return completion_scoped(rest, if root.is_empty() { "/" } else { &root }, "/");
    }
    completion_scoped(query, directory, "")
}

/// `directoryCompletionExact`: the typed path itself when it names a directory with nothing left
/// to match (`~`, `..`, `/usr/`).
pub fn completion_exact(value: &str, search: &CompletionSearch) -> Option<String> {
    (!value.is_empty() && !search.prefix.is_empty() && search.query.is_empty()).then(|| value.to_owned())
}

/// `directoryCompletionMatches`: a prefix match on the name; hidden directories wait for a typed
/// `.`.
pub fn completion_matches(name: &str, query: &str) -> bool {
    if query.is_empty() && name.starts_with('.') {
        return false;
    }
    // ASCII fast path: with both sides ASCII, `to_lowercase` is a byte-wise ASCII fold, so a
    // case-insensitive byte prefix compare gives the same answer without two allocations.
    // Non-ASCII input keeps the Unicode fold (e.g. U+212A KELVIN SIGN lowercases to ASCII `k`).
    if name.is_ascii() && query.is_ascii() {
        return name.as_bytes().get(..query.len()).is_some_and(|head| head.eq_ignore_ascii_case(query.as_bytes()));
    }
    name.to_lowercase().starts_with(&query.to_lowercase())
}

fn completion_scoped(query: &str, root: &str, prefix: &str) -> CompletionSearch {
    let Some(separator) = query.rfind('/') else {
        return CompletionSearch { directory: root.to_owned(), prefix: prefix.to_owned(), query: query.to_owned() };
    };
    let parent = &query[..=separator];
    CompletionSearch { directory: absolute_path(parent, root), prefix: [prefix, parent].concat(), query: query[separator + 1..].to_owned() }
}

/// `/^(?:\.\.\/)*\.\.$/`: `..`, `../..`, `../../..`.
fn is_parent_only(query: &str) -> bool {
    let mut rest = query;
    loop {
        if rest == ".." {
            return true;
        }
        let Some(next) = rest.strip_prefix("../") else { return false };
        rest = next;
    }
}
