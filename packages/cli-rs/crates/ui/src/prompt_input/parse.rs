//! Parses mention triggers, line ranges and slash commands.

use opentui::App;

use crate::path::Flavor;

/// The cursor offset at the end of `text` that no textarea holds, as Core's `measureEditText` with the renderer's
/// width method gives it. Text in a textarea is measured by its buffer ([`super::offset_at`]).
pub fn measure(app: &App, text: &str) -> u32 {
    // Fails only for a text over 4 GiB.
    app.session().context().measure_edit_text(text, app.width_method(), 0).unwrap_or_default()
}

/// `mentionTriggerIndex`: the byte index of the last `@` that starts a word with no whitespace after it.
pub fn mention_trigger(text: &str) -> Option<usize> {
    let index = text.rfind('@')?;
    let before = text[..index].chars().next_back();
    let open = before.is_none_or(char::is_whitespace) && !text[index..].contains(char::is_whitespace);
    open.then_some(index)
}

/// `slashTriggerIndex`: the byte index of a `/` that starts a word, with no whitespace or `/` after it.
pub fn slash_trigger(text: &str) -> Option<usize> {
    for (index, _) in text.match_indices('/').rev() {
        let before = text[..index].chars().next_back();
        if before.is_some_and(|before| !before.is_whitespace()) {
            continue;
        }
        let query = &text[index..];
        if query.contains(char::is_whitespace) || query[1..].contains('/') {
            return None;
        }
        return Some(index);
    }
    None
}

/// A `#12`, `#12-` or `#12-20` suffix on a file query. `end` is `None` when the range runs to the end of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub start: u32,
    pub end: Option<u32>,
}

impl LineRange {
    /// The suffix a file mention shows: `#7` for one line, `#7-` to the end of the file, `#7-9` for a span.
    pub fn suffix(self) -> String {
        match self.end {
            None => format!("#{}-", self.start),
            Some(end) if end == self.start => format!("#{end}"),
            Some(end) => format!("#{}-{end}", self.start),
        }
    }
}

/// `parseFileLineRange`: the query without its line range, and the range.
pub fn file_line_range(input: &str) -> (&str, Option<LineRange>) {
    let Some(hash) = input.rfind('#').filter(|&hash| hash > 0) else { return (input, None) };
    let suffix = &input[hash + 1..];
    let (start, end) = suffix.split_once('-').unwrap_or((suffix, ""));
    let digits = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    let ranged = suffix.contains('-');
    if start.is_empty() || !digits(start) || !digits(end) {
        return (input, None);
    }
    let start: u32 = start.parse().unwrap_or(u32::MAX);
    // `#7` is one line; `#7-` runs to the end of the file. An empty end is `Number("")`, 0, as in TS.
    let end = match ranged {
        false => Some(start),
        true => Some(end.parse().unwrap_or(if end.is_empty() { 0 } else { u32::MAX })).filter(|&end| end >= start),
    };
    (&input[..hash], Some(LineRange { start, end }))
}

/// `parseSlashHead(text, /\s/)`: the name after `/`, the text after the first whitespace, and the
/// byte index of that whitespace (the text's length without one).
pub fn slash_head(text: &str) -> Option<(&str, &str, usize)> {
    let rest = text.strip_prefix('/')?;
    let Some(end) = rest.find(char::is_whitespace) else { return Some((rest, "", text.len())) };
    let separator = rest[end..].chars().next().map_or(1, char::len_utf8);
    Some((&rest[..end], &rest[end + separator..], end + 1))
}

/// Where a directory query lists, what its values start with, and the name part it filters by
/// (`directoryAutocompleteSearch`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectorySearch {
    pub directory: String,
    pub prefix: String,
    pub query: String,
}

pub fn directory_search(flavor: Flavor, query: &str, directory: &str, home: &str) -> DirectorySearch {
    if query == "~" {
        return DirectorySearch { directory: home.to_owned(), prefix: "~/".to_owned(), query: String::new() };
    }
    if let Some(rest) = query.strip_prefix("~/") {
        return search_in(flavor, rest, home, "~/");
    }
    // `/^(?:\.\.\/)*\.\.$/`.
    if query.split('/').all(|part| part == "..") {
        return DirectorySearch {
            directory: resolve(flavor, directory, query),
            prefix: format!("{query}/"),
            query: String::new(),
        };
    }
    if let Some(rest) = query.strip_prefix('/') {
        return search_in(flavor, rest, &flavor.root(directory), "/");
    }
    search_in(flavor, query, directory, "")
}

fn search_in(flavor: Flavor, query: &str, root: &str, prefix: &str) -> DirectorySearch {
    let Some(separator) = query.rfind('/') else {
        return DirectorySearch { directory: root.to_owned(), prefix: prefix.to_owned(), query: query.to_owned() };
    };
    let parent = &query[..separator + 1];
    DirectorySearch {
        directory: resolve(flavor, root, parent),
        prefix: format!("{prefix}{parent}"),
        query: query[separator + 1..].to_owned(),
    }
}

pub fn directory_value(directory: &str, search: &DirectorySearch) -> String {
    format!("{}{}", search.prefix, directory.trim_start_matches(['/', '\\']))
}

/// `directoryAutocompleteExactValue`: the query itself, when it names a directory to list.
pub fn directory_exact(value: &str, search: &DirectorySearch) -> Option<String> {
    (!value.is_empty() && !search.prefix.is_empty() && search.query.is_empty()).then(|| value.to_owned())
}

/// `directoryAutocompleteMatches`: a case-insensitive prefix; hidden directories need a query.
pub fn directory_matches(directory: &str, query: &str) -> bool {
    let value = directory.trim_start_matches(['/', '\\']);
    if query.is_empty() && value.starts_with('.') {
        return false;
    }
    value.to_lowercase().starts_with(&query.to_lowercase())
}

/// `directoryRecentValue`: `~`-relative inside the home directory, else the directory as stored.
pub fn directory_recent_value(flavor: Flavor, directory: &str, home: &str) -> String {
    let relative = flavor.relative(home, directory);
    if relative.is_empty() {
        return "~".to_owned();
    }
    if flavor.outside(&relative) {
        return directory.to_owned();
    }
    format!("~/{}", slashes(flavor, &relative))
}

/// `path.resolve(base, path)`: absolute and lexically normalized.
pub fn resolve(flavor: Flavor, base: &str, path: &str) -> String {
    flavor.resolve(&[base, path])
}

/// `path.basename`.
pub fn basename(flavor: Flavor, path: &str) -> &str {
    flavor.basename(path)
}

/// `path.relative(base, path)` when `path` is inside `base`, else `path` resolved; with `/` separators
/// (`normalizeMentionPath`).
pub fn mention_path(flavor: Flavor, base: &str, path: &str) -> String {
    let absolute = resolve(flavor, base, path);
    let relative = flavor.relative(base, &absolute);
    if relative.is_empty() || flavor.outside(&relative) {
        return slashes(flavor, &absolute);
    }
    slashes(flavor, &relative)
}

// `path.split(path.sep).join("/")`.
fn slashes(flavor: Flavor, path: &str) -> String {
    path.replace(flavor.sep(), "/")
}

/// `pathToFileURL(path).href`: the path resolved, keeping a trailing separator, then the URL path percent-encode
/// set, plus `%` and `\`, as Node encodes it. On Windows `\` separates segments, a drive path starts `file:///C:/`,
/// and a UNC path names its server as the host.
pub fn file_url(flavor: Flavor, path: &str) -> String {
    let mut resolved = flavor.resolve(&[path]);
    if path.ends_with(|c| flavor.is_sep(c)) && !resolved.ends_with(|c| flavor.is_sep(c)) {
        resolved.push(flavor.sep());
    }
    let path = resolved.as_str();
    let (mut url, path) = match flavor {
        Flavor::Posix => (String::from("file://"), path.to_owned()),
        Flavor::Windows => {
            let path = path.replace('\\', "/");
            match path.strip_prefix("//") {
                Some(unc) => (String::from("file://"), unc.to_owned()),
                None if path.starts_with('/') => (String::from("file://"), path),
                None => (String::from("file:///"), path),
            }
        }
    };
    for byte in path.bytes() {
        let encode = byte <= 0x20 || byte >= 0x7f || b"\"#%<>?`{}\\".contains(&byte);
        if !encode {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use opencode_util::rng::SplitMix64;

    use super::*;

    // `parseFileLineRange` and the suffix the mention shows: `#7` is one line, `#7-` and a backward range run to
    // the end, and parsing the suffix again gives the same range.
    #[test]
    fn line_ranges_round_trip_through_their_suffix() {
        let mut rng = SplitMix64(17);
        for _ in 0..2000 {
            let start = rng.below(40) as u32;
            let end = rng.below(40) as u32;
            let one = format!("src/a.ts#{start}");
            assert_eq!(file_line_range(&one), ("src/a.ts", Some(LineRange { start, end: Some(start) })));
            let open = format!("src/a.ts#{start}-");
            let expected = Some(LineRange { start, end: (start == 0).then_some(0) });
            assert_eq!(file_line_range(&open), ("src/a.ts", expected));
            let span = format!("src/a.ts#{start}-{end}");
            let range = LineRange { start, end: (end >= start).then_some(end) };
            assert_eq!(file_line_range(&span), ("src/a.ts", Some(range)));
            assert_eq!(file_line_range(&format!("src/a.ts{}", range.suffix())), ("src/a.ts", Some(range)));
            assert_eq!(range.suffix() == format!("#{start}"), end == start);
        }
    }

    // A recent directory under the home shows as `~`; no test writes recents under the real home.
    #[test]
    fn recent_directories_under_the_home_start_with_a_tilde() {
        let recent = |directory| directory_recent_value(Flavor::Posix, directory, "/home/u");
        assert_eq!(recent("/home/u"), "~");
        assert_eq!(recent("/home/u/src/x"), "~/src/x");
        assert_eq!(recent("/srv/x"), "/srv/x");
        assert_eq!(recent("/home/user"), "/home/user");
    }

    #[test]
    fn windows_directory_searches_follow_path_win32() {
        let w = Flavor::Windows;
        let search = |query| directory_search(w, query, "C:\\p\\app", "C:\\Users\\u");
        let dir = |directory: &str, prefix: &str, query: &str| DirectorySearch {
            directory: directory.into(),
            prefix: prefix.into(),
            query: query.into(),
        };
        assert_eq!(search("~/src/o"), dir("C:\\Users\\u\\src", "~/src/", "o"));
        assert_eq!(search("../.."), dir("C:\\", "../../", ""));
        assert_eq!(search("/Windows/Sy"), dir("C:\\Windows", "/Windows/", "Sy"));
        assert_eq!(search("/"), dir("C:\\", "/", ""));
        assert_eq!(search("packages/t"), dir("C:\\p\\app\\packages", "packages/", "t"));
        assert_eq!(directory_search(w, "/x", "\\\\srv\\share\\p", "").directory, "\\\\srv\\share\\");
        let recent = |directory| directory_recent_value(w, directory, "C:\\Users\\u");
        assert_eq!(recent("c:\\users\\U"), "~");
        assert_eq!(recent("C:\\Users\\u\\src/x"), "~/src/x");
        assert_eq!(recent("D:\\x"), "D:\\x");
        // Outside home the stored spelling shows unchanged, as TS returns `directory` itself.
        assert_eq!(recent("/new-dir"), "/new-dir");
        assert_eq!(recent("D:/x/../y"), "D:/x/../y");
    }

    // Characters a URL escapes and Windows paths, which no fixture path has.
    #[test]
    fn paths_and_urls() {
        let p = Flavor::Posix;
        assert_eq!(file_url(p, "/p/a b#1.ts"), "file:///p/a%20b%231.ts");
        assert_eq!(file_url(p, "/p/a\\b"), "file:///p/a%5Cb");
        let w = Flavor::Windows;
        assert_eq!(resolve(w, "C:\\p", "a/../b"), "C:\\p\\b");
        assert_eq!(mention_path(w, "C:\\p", "src\\a.ts"), "src/a.ts");
        assert_eq!(mention_path(w, "C:\\p", "D:\\q\\a.ts"), "D:/q/a.ts");
        assert_eq!(basename(w, "C:\\p\\src\\"), "src");
        assert_eq!(file_url(w, "C:\\p\\a b#1.ts"), "file:///C:/p/a%20b%231.ts");
        assert_eq!(file_url(w, "\\\\srv\\share\\a.ts"), "file://srv/share/a.ts");
        // `pathToFileURL` resolves first and keeps a trailing separator.
        assert_eq!(file_url(p, "/p/./x/../a/"), "file:///p/a/");
        assert_eq!(file_url(w, "C:/p/x/../a/"), "file:///C:/p/a/");
    }
}
