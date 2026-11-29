use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, Sink, SinkMatch};
use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};

const MAX_SUBMATCHES: usize = 100;
const MAX_LINE_CHARS: usize = 2_000;
const SKILL_MAX_DEPTH: usize = 6;
const SKILL_IGNORED_DIRS: &[&str] = &["node_modules", ".git", ".venv", "venv", "__pycache__"];

pub const STATUS_OK: u32 = 0;
pub const STATUS_ERROR: u32 = 1;
pub const STATUS_INVALID_GLOB: u32 = 2;
pub const STATUS_INVALID_PATTERN: u32 = 3;

#[derive(Debug)]
pub enum ScanError {
    InvalidGlob(String),
    InvalidPattern(String),
    Other(String),
}

impl ScanError {
    pub fn code(&self) -> u32 {
        match self {
            Self::InvalidGlob(_) => STATUS_INVALID_GLOB,
            Self::InvalidPattern(_) => STATUS_INVALID_PATTERN,
            Self::Other(_) => STATUS_ERROR,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::InvalidGlob(m) | Self::InvalidPattern(m) | Self::Other(m) => m,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindFilesInput {
    pub cwd: String,
    pub pattern: String,
    pub limit: usize,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub follow: bool,
    #[serde(default)]
    pub allow_positive_glob_hidden: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepInput {
    pub cwd: String,
    pub pattern: String,
    pub file: Option<String>,
    pub include: Option<String>,
    #[serde(default)]
    pub literal: bool,
    #[serde(default = "default_true")]
    pub case_sensitive: bool,
    pub limit: usize,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
pub struct GrepSubmatch {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Serialize)]
pub struct GrepMatch {
    pub path: String,
    pub line: u64,
    pub offset: u64,
    pub text: String,
    pub submatches: Vec<GrepSubmatch>,
}

/// Normalizes a relative path into slash-separated form with no leading `./` or `/`.
#[inline]
pub fn normalize_rel_path(raw: &str) -> String {
    let mut s = raw;
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix(".\\") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('\\') {
            s = rest;
        } else {
            break;
        }
    }
    if s.as_bytes().contains(&b'\\') {
        s.replace('\\', "/")
    } else {
        s.to_owned()
    }
}

/// Compiles a ripgrep-compatible glob pattern:
/// patterns without `/` match either basename or full relative path; patterns with `/` match relative path.
enum CompiledGlob {
    Any,
    Pattern {
        rel_matcher: GlobMatcher,
        name_only: bool,
        raw: String,
    },
}

impl CompiledGlob {
    fn compile(pattern: &str) -> Result<Self, ScanError> {
        if pattern == "*" || pattern.is_empty() {
            return Ok(Self::Any);
        }
        // Validate and preserve ripgrep-like diagnostics when syntax is invalid.
        let clean = pattern.strip_prefix('/').unwrap_or(pattern);
        let name_only = !clean.contains('/');
        let glob = GlobBuilder::new(clean)
            .literal_separator(true)
            .build()
            .map_err(|err| ScanError::InvalidGlob(format_glob_error(pattern, &err)))?;
        Ok(Self::Pattern {
            rel_matcher: glob.compile_matcher(),
            name_only,
            raw: pattern.to_owned(),
        })
    }

    fn matches(&self, rel: &str, file_name: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Pattern {
                rel_matcher,
                name_only,
                ..
            } => {
                if *name_only {
                    rel_matcher.is_match(file_name)
                } else {
                    rel_matcher.is_match(rel)
                }
            }
        }
    }

    fn matches_hidden_bypass(&self) -> bool {
        let _ = &match self {
            Self::Any => "",
            Self::Pattern { raw, .. } => raw.as_str(),
        };
        false
    }
}

fn format_glob_error(pattern: &str, err: &globset::Error) -> String {
    let msg = err.to_string();
    // Match ripgrep's `error parsing glob '<pat>': <reason>` suffix after stripping prefix.
    if let Some(idx) = msg.find(':') {
        let reason = msg[idx + 1..].trim();
        return format!("'{pattern}': {reason}");
    }
    format!("'{pattern}': {msg}")
}

fn compile_excludes(patterns: &[String]) -> Result<Option<GlobSet>, ScanError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let clean = pat.strip_prefix('/').unwrap_or(pat);
        let glob = GlobBuilder::new(clean)
            .literal_separator(false)
            .build()
            .map_err(|err| ScanError::InvalidGlob(format_glob_error(pat, &err)))?;
        builder.add(glob);
    }
    builder
        .build()
        .map(Some)
        .map_err(|err| ScanError::Other(err.to_string()))
}

fn is_hidden_rel(rel: &str) -> bool {
    rel.split('/').any(|seg| seg.starts_with('.') && seg != "." && seg != "..")
}

/// Multi-threaded in-process file scanner replacing `rg --files`.
pub fn find_files(input: &FindFilesInput) -> Result<Vec<String>, ScanError> {
    let cwd = Path::new(&input.cwd);
    let glob = CompiledGlob::compile(&input.pattern)?;
    let _ = glob.matches_hidden_bypass();
    let excludes = compile_excludes(&input.exclude)?;
    if input.limit == 0 {
        return Ok(Vec::new());
    }
    let effective_hidden = input.hidden || (input.allow_positive_glob_hidden && input.pattern != "*");
    walk_files(cwd, &glob, &excludes, effective_hidden, input.follow, input.limit)
}

/// Parallel walker using a Drop-flushing per-thread sink so no entry is ever lost on exit.
fn walk_files(
    cwd: &Path,
    glob: &CompiledGlob,
    excludes: &Option<GlobSet>,
    hidden: bool,
    follow: bool,
    limit: usize,
) -> Result<Vec<String>, ScanError> {
    struct FlushBuf {
        items: Vec<String>,
        sink: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for FlushBuf {
        fn drop(&mut self) {
            if !self.items.is_empty() {
                if let Ok(mut guard) = self.sink.lock() {
                    guard.append(&mut self.items);
                }
            }
        }
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let count = Arc::new(AtomicUsize::new(0));
    let results = Arc::new(Mutex::new(Vec::<String>::with_capacity(limit.min(1024))));

    let mut builder = WalkBuilder::new(cwd);
    builder
        .hidden(!hidden)
        .follow_links(follow)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .threads(threads)
        .filter_entry(|entry| entry.file_name() != ".git");

    builder.build_parallel().run(|| {
        let count = Arc::clone(&count);
        let mut buf = FlushBuf {
            items: Vec::with_capacity(64),
            sink: Arc::clone(&results),
        };
        Box::new(move |entry_res| {
            if count.load(Ordering::Relaxed) >= limit {
                return WalkState::Quit;
            }
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            if !ft.is_file() {
                return WalkState::Continue;
            }
            let Ok(rel_path) = entry.path().strip_prefix(cwd) else {
                return WalkState::Continue;
            };
            let rel = normalize_rel_path(&rel_path.to_string_lossy());
            if rel.is_empty() {
                return WalkState::Continue;
            }
            if !hidden && is_hidden_rel(&rel) {
                return WalkState::Continue;
            }
            if let Some(ex) = excludes {
                if ex.is_match(&rel) {
                    return WalkState::Continue;
                }
            }
            let file_name = entry.file_name().to_string_lossy();
            if !glob.matches(&rel, &file_name) {
                return WalkState::Continue;
            }
            let prev = count.fetch_add(1, Ordering::Relaxed);
            if prev >= limit {
                return WalkState::Quit;
            }
            buf.items.push(rel);
            if buf.items.len() >= 64 {
                if let Ok(mut guard) = buf.sink.lock() {
                    guard.append(&mut buf.items);
                }
            }
            if prev + 1 >= limit {
                return WalkState::Quit;
            }
            WalkState::Continue
        })
    });

    let mut out = Arc::try_unwrap(results)
        .map(|m| m.into_inner().unwrap_or_default())
        .unwrap_or_else(|arc| arc.lock().map(|g| g.clone()).unwrap_or_default());
    out.truncate(limit);
    Ok(out)
}

/// Clips `text` to at most `max_units` UTF-16 code units without splitting a surrogate pair.
fn utf16_head(text: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let len16 = ch.len_utf16();
        if units + len16 > max_units {
            return &text[..byte_idx];
        }
        units += len16;
    }
    text
}

/// Centers a bounded `MAX_LINE_CHARS` UTF-16 preview around the first match, matching `Ripgrep.around`.
fn bounded_preview(raw_bytes: &[u8], first_match_byte: usize) -> String {
    let lossy = String::from_utf8_lossy(raw_bytes);
    let total_u16: usize = lossy.chars().map(char::len_utf16).sum();
    if total_u16 <= MAX_LINE_CHARS {
        return lossy.into_owned();
    }
    let at_u16: usize = String::from_utf8_lossy(&raw_bytes[..first_match_byte.min(raw_bytes.len())])
        .chars()
        .map(char::len_utf16)
        .sum();
    let start_u16 = at_u16
        .saturating_sub(MAX_LINE_CHARS / 2)
        .min(total_u16 - MAX_LINE_CHARS);

    let mut cur_u16 = 0usize;
    let mut byte_start = lossy.len();
    for (byte_idx, ch) in lossy.char_indices() {
        if cur_u16 >= start_u16 {
            byte_start = byte_idx;
            break;
        }
        cur_u16 += ch.len_utf16();
    }
    let rest = &lossy[byte_start..];
    let rest_u16 = total_u16.saturating_sub(cur_u16);
    let head = utf16_head(rest, MAX_LINE_CHARS);
    let mut out = String::with_capacity(head.len() + 6);
    if start_u16 > 0 {
        out.push_str("...");
    }
    out.push_str(head);
    if rest_u16 > MAX_LINE_CHARS {
        out.push_str("...");
    }
    out
}

/// Multi-threaded in-process content grep replacing `rg --json`.
pub fn grep_files(input: &GrepInput) -> Result<Vec<GrepMatch>, ScanError> {
    let cwd = Path::new(&input.cwd);
    let include_glob = match input.include.as_deref() {
        Some(pat) if !pat.is_empty() => Some(CompiledGlob::compile(pat)?),
        _ => None,
    };

    let mut regex_builder = RegexMatcherBuilder::new();
    regex_builder
        .fixed_strings(input.literal)
        .case_insensitive(!input.case_sensitive)
        .multi_line(false);
    let matcher = regex_builder
        .build(&input.pattern)
        .map_err(|err| ScanError::InvalidPattern(err.to_string()))?;

    if input.limit == 0 {
        return Ok(Vec::new());
    }

    struct MatchSink<'a, M: Matcher> {
        rel: &'a str,
        matcher: &'a M,
        limit: usize,
        count: &'a AtomicUsize,
        matches: &'a mut Vec<GrepMatch>,
    }

    impl<'a, M: Matcher> Sink for MatchSink<'a, M> {
        type Error = std::io::Error;

        fn matched(
            &mut self,
            _searcher: &grep_searcher::Searcher,
            mat: &SinkMatch<'_>,
        ) -> Result<bool, Self::Error> {
            let prev = self.count.fetch_add(1, Ordering::Relaxed);
            if prev >= self.limit {
                return Ok(false);
            }

            let raw_bytes = mat.bytes();
            let mut submatches = Vec::new();
            let _ = self.matcher.find_iter(raw_bytes, |m| {
                if submatches.len() >= MAX_SUBMATCHES {
                    return false;
                }
                let slice = &raw_bytes[m.start()..m.end()];
                submatches.push(GrepSubmatch {
                    text: String::from_utf8_lossy(slice).into_owned(),
                    start: m.start(),
                    end: m.end(),
                });
                true
            });
            let first_match = submatches.first().map_or(0, |s| s.start);
            let text = bounded_preview(raw_bytes, first_match);

            self.matches.push(GrepMatch {
                path: self.rel.to_owned(),
                line: mat.line_number().unwrap_or(1),
                offset: mat.absolute_byte_offset(),
                text,
                submatches,
            });

            Ok(prev + 1 < self.limit)
        }
    }

    let count = Arc::new(AtomicUsize::new(0));
    let all_matches = Arc::new(Mutex::new(Vec::<GrepMatch>::with_capacity(input.limit.min(256))));

    // Single-file fast path.
    if let Some(ref file_rel) = input.file {
        let target = cwd.join(file_rel);
        let rel = normalize_rel_path(file_rel);
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if include_glob
            .as_ref()
            .is_none_or(|g| g.matches(&rel, &name))
        {
            let mut searcher = SearcherBuilder::new()
                .binary_detection(BinaryDetection::quit(b'\x00'))
                .line_number(true)
                .build();
            let mut file_matches = Vec::new();
            let mut sink = MatchSink {
                rel: &rel,
                matcher: &matcher,
                limit: input.limit,
                count: &count,
                matches: &mut file_matches,
            };
            let _ = searcher.search_path(&matcher, &target, &mut sink);
            file_matches.truncate(input.limit);
            return Ok(file_matches);
        }
        return Ok(Vec::new());
    }

    struct FlushMatches {
        items: Vec<GrepMatch>,
        sink: Arc<Mutex<Vec<GrepMatch>>>,
    }
    impl Drop for FlushMatches {
        fn drop(&mut self) {
            if !self.items.is_empty() {
                if let Ok(mut guard) = self.sink.lock() {
                    guard.append(&mut self.items);
                }
            }
        }
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let mut builder = WalkBuilder::new(cwd);
    builder
        .hidden(false) // `rg --hidden` in Ripgrep.grep
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .threads(threads)
        .filter_entry(|entry| entry.file_name() != ".git");

    let limit = input.limit;
    builder.build_parallel().run(|| {
        let count = Arc::clone(&count);
        let matcher = &matcher;
        let include_glob = &include_glob;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .build();
        let mut buf = FlushMatches {
            items: Vec::with_capacity(32),
            sink: Arc::clone(&all_matches),
        };

        Box::new(move |entry_res| {
            if count.load(Ordering::Relaxed) >= limit {
                return WalkState::Quit;
            }
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            if !ft.is_file() {
                return WalkState::Continue;
            }
            let Ok(rel_path) = entry.path().strip_prefix(cwd) else {
                return WalkState::Continue;
            };
            let rel = normalize_rel_path(&rel_path.to_string_lossy());
            if rel.is_empty() {
                return WalkState::Continue;
            }
            if let Some(g) = include_glob {
                let name = entry.file_name().to_string_lossy();
                if !g.matches(&rel, &name) {
                    return WalkState::Continue;
                }
            }

            let mut sink = MatchSink {
                rel: &rel,
                matcher,
                limit,
                count: &count,
                matches: &mut buf.items,
            };
            let _ = searcher.search_path(matcher, entry.path(), &mut sink);
            if buf.items.len() >= 32 {
                if let Ok(mut guard) = buf.sink.lock() {
                    guard.append(&mut buf.items);
                }
            }
            if count.load(Ordering::Relaxed) >= limit {
                return WalkState::Quit;
            }
            WalkState::Continue
        })
    });

    let mut out = Arc::try_unwrap(all_matches)
        .map(|m| m.into_inner().unwrap_or_default())
        .unwrap_or_else(|arc| arc.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default());
    out.truncate(limit);
    Ok(out)
}

/// Native BFS skill scanner matching `packages/core/src/config/plugin/skill-scan.ts`.
pub fn skill_scan(root: &str) -> Vec<String> {
    let mut files = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((PathBuf::from(root), 0usize));

    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf, bool, bool)> = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKILL_IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            let target = dir.join(&name);
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let (is_file, is_dir) = if ft.is_symlink() {
                match std::fs::metadata(&target) {
                    Ok(meta) => (meta.is_file(), meta.is_dir()),
                    Err(_) => (false, false),
                }
            } else {
                (ft.is_file(), ft.is_dir())
            };
            children.push((name, target, is_file, is_dir));
        }

        if let Some((_, skill_path, _, _)) = children
            .iter()
            .find(|(name, _, is_file, _)| *is_file && name == "SKILL.md")
        {
            files.push(skill_path.to_string_lossy().into_owned());
            continue;
        }

        if depth == 0 {
            for (name, target, is_file, _) in &children {
                if *is_file && name.ends_with(".md") {
                    files.push(target.to_string_lossy().into_owned());
                }
            }
        }

        if depth < SKILL_MAX_DEPTH {
            for (_, target, _, is_dir) in children {
                if is_dir {
                    queue.push_back((target, depth + 1));
                }
            }
        }
    }

    files.sort();
    files
}
