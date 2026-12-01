//! URL normalization, classification, and markdown/message link extraction for browser New tab
//! session links (`packages/gui-plugins/src/browser/session-links.ts`, `opencode#67580`).

use opencode_kit::model::{Message, Part, ToolStatus};
use url::Url;

const MAX_URL_LENGTH: usize = 2048;

const GENERIC_LABELS: &[&str] = &[
    "here",
    "link",
    "this link",
    "open",
    "view",
    "click here",
    "url",
    "page",
    "preview",
];

const GITHUB_CHROME_PATHS: &[&str] = &[
    "login",
    "signup",
    "logout",
    "settings",
    "notifications",
    "session",
    "sessions",
    "new",
    "marketplace",
    "explore",
    "sponsors",
    "features",
    "pricing",
    "enterprise",
    "topics",
    "trending",
    "collections",
    "events",
    "about",
    "site",
    "security",
    "contact",
    "customer-stories",
    "readme",
    "search",
];

const PREVIEW_SUFFIXES: &[&str] = &[
    ".trycloudflare.com",
    ".cfargotunnel.com",
    ".vercel.app",
    ".pages.dev",
    ".netlify.app",
    ".fly.dev",
    ".onrender.com",
    ".railway.app",
    ".workers.dev",
    ".ngrok-free.app",
    ".ngrok-free.dev",
    ".ngrok.io",
    ".ngrok.app",
    ".loca.lt",
    ".lhr.life",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkKind {
    Console,
    GitHub,
    Local,
    Preview,
}

impl LinkKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::GitHub => "github",
            Self::Local => "local",
            Self::Preview => "preview",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ClassifiedLink {
    pub(super) url: String,
    pub(super) key: String,
    pub(super) kind: LinkKind,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) origin: Option<String>,
    pub(super) fallback_icon: &'static str,
}

pub(super) struct Options<'a> {
    pub(super) session_id: &'a str,
    pub(super) server_url: Option<&'a str>,
    pub(super) builtin_server: bool,
}

pub(super) fn normalize_local_host(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    for prefix in ["http://0.0.0.0", "https://0.0.0.0"] {
        if lower.starts_with(prefix) {
            let rest = &url[prefix.len()..];
            if rest.is_empty() || matches!(rest.as_bytes()[0], b':' | b'/' | b'?' | b'#') {
                return format!("{}localhost{rest}", &url[..prefix.len() - "0.0.0.0".len()]);
            }
        }
    }
    url.to_owned()
}

pub(super) fn bare(url: &str) -> String {
    let mut s = url.trim();
    if let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("www.") {
        s = rest;
    }
    if let Some(stripped) = s.strip_suffix('/')
        && !stripped.contains('/')
    {
        return stripped.to_owned();
    }
    s.to_owned()
}

fn page_key(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    parsed.set_fragment(None);
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = parsed.path().trim_end_matches('/');
    let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port}{path}{query}"))
}

fn artifact_link(url: &str, server_url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let srv = Url::parse(server_url).ok()?;
    if parsed.origin() != srv.origin() {
        return None;
    }
    let path = parsed.path();
    let rest = path
        .strip_prefix("/api/artifact/")
        .or_else(|| path.strip_prefix("/artifact/"))?;
    (!rest.is_empty()).then(|| format!("artifact://{rest}"))
}

pub(super) fn session_link_key(url: &str, server_url: Option<&str>) -> String {
    if let Some(srv) = server_url
        && let Some(art) = artifact_link(url, srv)
    {
        return art;
    }
    let norm = normalize_local_host(url);
    page_key(&norm).unwrap_or(norm)
}

fn clean_raw_url(raw: &str) -> String {
    let mut value = raw.trim();
    while !value.is_empty() {
        let last = value.as_bytes()[value.len() - 1];
        if matches!(last, b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'"' | b']' | b'>' | b'`') {
            value = &value[..value.len() - 1];
            continue;
        }
        if last == b')' {
            let opens = value.bytes().filter(|&b| b == b'(').count();
            let closes = value.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                value = &value[..value.len() - 1];
                continue;
            }
        }
        break;
    }
    value.to_owned()
}

fn file_name_from_path(value: &str) -> String {
    let cut = value.split(['?', '#']).next().unwrap_or(value).trim_end_matches('/');
    let seg = cut.rsplit('/').next().unwrap_or(cut);
    decode_uri_safe(seg)
}

fn decode_uri_safe(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

fn is_local_host(host: &str) -> bool {
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]" | "0.0.0.0")
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".ts.net")
    {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let Ok(a) = parts[0].parse::<u8>() else { return false };
    let Ok(b) = parts[1].parse::<u8>() else { return false };
    let Ok(_) = parts[2].parse::<u8>() else { return false };
    let Ok(_) = parts[3].parse::<u8>() else { return false };
    (a == 100 && (64..=127).contains(&b))
        || a == 10
        || (a == 192 && b == 168)
        || (a == 172 && (16..=31).contains(&b))
}

fn is_preview_host(host: &str) -> bool {
    PREVIEW_SUFFIXES.iter().any(|s| host.ends_with(s) && host.len() > s.len())
}

fn github_title(repo: &str, segments: &[&str]) -> String {
    let section = segments.get(2).copied();
    let id = segments.get(3).copied();
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match (section, id) {
        (Some("pull"), Some(n)) if all_digits(n) => format!("PR #{n} \u{00b7} {repo}"),
        (Some("issues"), Some(n)) if all_digits(n) => format!("Issue #{n} \u{00b7} {repo}"),
        (Some("discussions"), Some(n)) if all_digits(n) => format!("Discussion #{n} \u{00b7} {repo}"),
        (Some("actions"), Some("runs")) => format!("Actions run \u{00b7} {repo}"),
        (Some("actions"), _) => format!("Actions \u{00b7} {repo}"),
        (Some("commit"), Some(sha)) if !sha.is_empty() => format!("Commit {} \u{00b7} {repo}", &sha[..sha.len().min(7)]),
        (Some("releases"), Some("tag")) if segments.get(4).is_some_and(|t| !t.is_empty()) => {
            format!("Release {} \u{00b7} {repo}", decode_uri_safe(segments[4]))
        }
        (Some("compare"), _) => format!("Compare \u{00b7} {repo}"),
        (Some("blob" | "tree"), _) if segments.len() > 4 => {
            format!("{} \u{00b7} {repo}", decode_uri_safe(segments[segments.len() - 1]))
        }
        _ => repo.to_owned(),
    }
}

pub(super) fn classify_session_link(raw: &str, opts: &Options<'_>) -> Option<ClassifiedLink> {
    let cleaned = clean_raw_url(raw);
    if cleaned.is_empty() || cleaned.len() > MAX_URL_LENGTH {
        return None;
    }
    let address = opts
        .server_url
        .and_then(|srv| artifact_link(&cleaned, srv))
        .unwrap_or(cleaned);
    if let Some(rest) = address.strip_prefix("artifact://") {
        let name = file_name_from_path(rest);
        return Some(ClassifiedLink {
            key: address.clone(),
            url: address.clone(),
            kind: LinkKind::Console,
            title: if name.is_empty() { "Artifact".into() } else { name },
            detail: address,
            origin: None,
            fallback_icon: "file-document",
        });
    }
    if let Some(rest) = address.strip_prefix("workspace://") {
        let prefix = format!("workspace://{}/", opts.session_id);
        if !opts.session_id.is_empty() && !address.starts_with(&prefix) {
            return None;
        }
        return Some(ClassifiedLink {
            key: address.clone(),
            url: address.clone(),
            kind: LinkKind::Local,
            title: file_name_from_path(rest),
            detail: address,
            origin: None,
            fallback_icon: "file-document",
        });
    }
    if let Some(rest) = address.strip_prefix("file://") {
        if !opts.builtin_server {
            return None;
        }
        return Some(ClassifiedLink {
            key: address.clone(),
            url: address.clone(),
            kind: LinkKind::Local,
            title: file_name_from_path(rest),
            detail: address,
            origin: None,
            fallback_icon: "file-document",
        });
    }
    let normalized = normalize_local_host(&address);
    let parsed = Url::parse(&normalized).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let key = page_key(&normalized)?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let detail = bare(&normalized);
    let segments: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
    if (host == "opncd.ai" || host.ends_with(".opncd.ai")) && !segments.is_empty() {
        return Some(ClassifiedLink {
            url: normalized,
            key,
            kind: LinkKind::Console,
            title: "Artifact".into(),
            detail,
            origin: None,
            fallback_icon: "file-document",
        });
    }
    if (host == "github.com" || host == "www.github.com")
        && segments.len() >= 2
        && !GITHUB_CHROME_PATHS.contains(&segments[0].to_ascii_lowercase().as_str())
    {
        let repo = format!("{}/{}", segments[0], segments[1]);
        let title = github_title(&repo, &segments);
        return Some(ClassifiedLink {
            url: normalized,
            key,
            kind: LinkKind::GitHub,
            title,
            detail,
            origin: None,
            fallback_icon: "github",
        });
    }
    let origin = Some(parsed.origin().ascii_serialization());
    if is_local_host(&host) {
        return Some(ClassifiedLink {
            url: normalized,
            key,
            kind: LinkKind::Local,
            title: String::new(),
            detail,
            origin,
            fallback_icon: "outline-globe",
        });
    }
    if is_preview_host(&host) {
        return Some(ClassifiedLink {
            url: normalized,
            key,
            kind: LinkKind::Preview,
            title: String::new(),
            detail,
            origin,
            fallback_icon: "outline-globe",
        });
    }
    None
}

fn strip_fenced_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<char> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(ch) = fence {
            if (ch == '`' && trimmed.starts_with("```")) || (ch == '~' && trimmed.starts_with("~~~")) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some('~');
            continue;
        }
        out.push_str(line);
    }
    out
}

fn clean_label(label: &str, url: &str) -> Option<String> {
    let trimmed: String = label.chars().filter(|&c| !matches!(c, '`' | '*' | '_' | '~')).collect();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() || GENERIC_LABELS.contains(&trimmed.to_ascii_lowercase().as_str()) {
        return None;
    }
    let stripped = bare(trimmed).trim_end_matches('/').to_ascii_lowercase();
    let target = bare(&clean_raw_url(url)).trim_end_matches('/').to_ascii_lowercase();
    (stripped != target).then(|| trimmed.to_owned())
}

fn extract_text_links(text: &str) -> Vec<(String, Option<String>)> {
    if text.is_empty() {
        return Vec::new();
    }
    let stripped = strip_fenced_code(text);
    let bytes = stripped.as_bytes();
    let mut found: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut covered: Vec<(usize, usize)> = Vec::new();
    // 1. Markdown links: [label](scheme://...)
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_br) = stripped[i + 1..].find(']') {
                let label_end = i + 1 + close_br;
                let label = &stripped[i + 1..label_end];
                if label.len() <= 200
                    && !label.contains('\n')
                    && bytes.get(label_end + 1) == Some(&b'(')
                {
                    let url_start = label_end + 2;
                    let mut depth = 0usize;
                    let mut end = url_start;
                    while end < bytes.len() {
                        let b = bytes[end];
                        if b.is_ascii_whitespace() || matches!(b, b'<' | b'>') {
                            break;
                        }
                        if b == b'(' {
                            depth += 1;
                        } else if b == b')' {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        end += 1;
                    }
                    if bytes.get(end) == Some(&b')') {
                        let url = &stripped[url_start..end];
                        let lower = url.to_ascii_lowercase();
                        if lower.starts_with("http://")
                            || lower.starts_with("https://")
                            || lower.starts_with("artifact://")
                            || lower.starts_with("workspace://")
                            || lower.starts_with("file://")
                        {
                            covered.push((i, end + 1));
                            found.push((i, url.to_owned(), clean_label(label, url)));
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    // 2. Bare URLs
    let schemes = ["https://", "http://", "artifact://", "workspace://", "file://"];
    let mut pos = 0;
    while pos < bytes.len() {
        let Some(next) = schemes
            .iter()
            .filter_map(|sc| stripped[pos..].find(sc).map(|off| pos + off))
            .min()
        else {
            break;
        };
        let prev_ok = next == 0 || !matches!(bytes[next - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'@');
        let mut end = next;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'`' | b'"' | b'\'' | b']' | b'\\') {
                break;
            }
            end += 1;
        }
        if prev_ok && !covered.iter().any(|&(a, b)| next >= a && next < b) {
            found.push((next, stripped[next..end].to_owned(), None));
        }
        pos = end.max(next + 1);
    }
    found.sort_by_key(|(idx, _, _)| *idx);
    found.into_iter().map(|(_, u, l)| (u, l)).collect()
}

pub(super) fn extract_message_links(m: &Message) -> Vec<(String, Option<String>)> {
    match m {
        Message::User { text, .. } => extract_text_links(text),
        Message::Assistant(a) => {
            let mut out = Vec::new();
            for part in &a.parts {
                match part {
                    Part::Text { text } => out.extend(extract_text_links(text)),
                    Part::Tool { status, input, .. }
                        if !matches!(status, ToolStatus::Pending | ToolStatus::Error) =>
                    {
                        if let Some(url) = input.get("url").and_then(serde_json::Value::as_str) {
                            out.push((url.to_owned(), None));
                        }
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

pub(super) fn message_tail_len(m: Option<&Message>) -> usize {
    match m {
        Some(Message::User { text, .. }) => text.len(),
        Some(Message::Assistant(a)) => a
            .parts
            .iter()
            .map(|p| match p {
                Part::Text { text } => text.len(),
                _ => 0,
            })
            .sum(),
        _ => 0,
    }
}

