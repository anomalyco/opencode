//! Canonical page keys, bounds, and URL normalization for browser history
//! (`packages/gui-plugins/src/browser/history/page.ts`).

use std::borrow::Cow;

/// Maximum pages kept in `history.sqlite` and imported in one pass.
pub const MAX_PAGES: usize = 50_000;
/// Maximum hot pages kept in the in-memory omnibox `PageIndex` (~2 MiB vs ~10-15 MiB at 50k).
/// Older rows stay persisted in `history.sqlite` and are streamed on search when present.
pub const MAX_INDEX_PAGES: usize = 10_000;
/// Longer URLs are skipped from history & autocomplete.
pub const MAX_URL_LENGTH: usize = 2_048;
/// Stored titles are trimmed and capped at 200 UTF-8 characters.
pub const MAX_TITLE_LENGTH: usize = 200;
/// Maximum recursion depth when sanitizing nested `http(s)` URLs carried in query/fragment values.
const MAX_NESTED_URL_DEPTH: u8 = 3;

/// Case-insensitive OAuth, OIDC, SAML, and credential parameter keys stripped from query strings
/// and auth fragments before persisting URLs to `history.sqlite` or computing dedup keys.
const SENSITIVE_AUTH_PARAMS: &[&str] = &[
    "code",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "state",
    "samlrequest",
    "samlresponse",
    "samlart",
    "relaystate",
    "oauth_token",
    "oauth_token_secret",
    "oauth_verifier",
    "session_token",
    "session_state",
    "client_secret",
    "api_key",
    "apikey",
    "auth_token",
    "csrf_token",
    "xsrf_token",
    "code_verifier",
    "jwt",
    "password",
    "passwd",
    "secret",
    "x-amz-signature",
    "x-amz-security-token",
    "x-amz-credential",
];

/// One page visit row as stored in `history.sqlite` or read from another browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageVisit {
    pub url: String,
    pub title: String,
    /// Total visits (at least 1).
    pub visits: i64,
    /// Visits initiated from an address bar.
    pub typed: i64,
    /// Last visit timestamp in Unix milliseconds.
    pub visited: i64,
}

/// One ranked omnibox search result returned from [`crate::history::HistoryStore::search`].
#[derive(Clone, Debug, PartialEq)]
pub struct FoundPage {
    pub url: String,
    pub title: String,
    pub score: f64,
}

fn is_forbidden_control_or_bidi(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

fn has_http_scheme(s: &str) -> bool {
    s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
}

fn strip_http_scheme(url: &str) -> &str {
    if url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        &url[8..]
    } else if url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        &url[7..]
    } else {
        url
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&b'%') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

fn percent_encode_param_value(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + 16);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    out
}

fn is_sensitive_param_key(key: &str) -> bool {
    let decoded = percent_decode(key);
    let trimmed = decoded.trim();
    !trimmed.is_empty()
        && SENSITIVE_AUTH_PARAMS.iter().any(|k| trimmed.eq_ignore_ascii_case(k))
}

fn is_sensitive_pair(part: &str, require_equals: bool) -> bool {
    match part.split_once('=') {
        Some((k, _)) => is_sensitive_param_key(k),
        None => !require_equals && is_sensitive_param_key(part),
    }
}

fn has_query_or_frag_kv(s: &str) -> bool {
    let Some(pos) = s.find(['?', '#']) else {
        return false;
    };
    s[pos + 1..].contains('=')
}

fn is_nested_url(decoded: &str) -> bool {
    has_http_scheme(decoded) || has_query_or_frag_kv(decoded)
}

fn could_be_nested_url(val: &str) -> bool {
    val.as_bytes().contains(&b'%') || has_query_or_frag_kv(val)
}

fn sanitize_nested_value(val: &str, depth: u8) -> Option<String> {
    if depth >= MAX_NESTED_URL_DEPTH || !could_be_nested_url(val) {
        return None;
    }
    let decoded = percent_decode(val);
    if !is_nested_url(&decoded) {
        return None;
    }
    match sanitize_url_depth(&decoded, depth + 1) {
        Cow::Borrowed(_) => None,
        Cow::Owned(clean) => Some(if matches!(decoded, Cow::Owned(_)) {
            percent_encode_param_value(&clean)
        } else {
            clean
        }),
    }
}

fn strip_sensitive_pairs(raw: &str, require_equals: bool, depth: u8) -> Cow<'_, str> {
    if raw.is_empty() {
        return Cow::Borrowed(raw);
    }
    let needs_work = raw.split('&').any(|p| {
        is_sensitive_pair(p, require_equals)
            || (depth < MAX_NESTED_URL_DEPTH
                && p.split_once('=').is_some_and(|(_, v)| could_be_nested_url(v)))
    });
    if !needs_work {
        return Cow::Borrowed(raw);
    }
    let mut changed = false;
    let mut out = String::with_capacity(raw.len());
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        if is_sensitive_pair(part, require_equals) {
            changed = true;
            continue;
        }
        if let Some((k, v)) = part.split_once('=')
            && let Some(clean_v) = sanitize_nested_value(v, depth)
        {
            changed = true;
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str(k);
            out.push('=');
            out.push_str(&clean_v);
            continue;
        }
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(part);
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(raw) }
}

fn sanitize_fragment(frag: &str, depth: u8) -> Cow<'_, str> {
    if let Some((before_q, after_q)) = frag.split_once('?')
        && !before_q.contains('=')
    {
        return match strip_sensitive_pairs(after_q, false, depth) {
            Cow::Borrowed(_) => Cow::Borrowed(frag),
            Cow::Owned(clean_q) if clean_q.is_empty() => Cow::Owned(before_q.to_owned()),
            Cow::Owned(clean_q) => {
                let mut out = String::with_capacity(before_q.len() + 1 + clean_q.len());
                out.push_str(before_q);
                out.push('?');
                out.push_str(&clean_q);
                Cow::Owned(out)
            }
        };
    }
    if !frag.contains('=') {
        return Cow::Borrowed(frag);
    }
    strip_sensitive_pairs(frag, true, depth)
}

fn sanitize_query_fragment(qf: &str, depth: u8) -> Cow<'_, str> {
    let (query, frag) = if let Some(after_q) = qf.strip_prefix('?') {
        match after_q.find('#') {
            Some(h) => (Some(&after_q[..h]), Some(&after_q[h + 1..])),
            None => (Some(after_q), None),
        }
    } else if let Some(after_h) = qf.strip_prefix('#') {
        (None, Some(after_h))
    } else {
        return Cow::Borrowed(qf);
    };
    let clean_q = query.map(|q| strip_sensitive_pairs(q, false, depth));
    let clean_f = frag.map(|f| sanitize_fragment(f, depth));
    let unchanged = clean_q.as_ref().is_none_or(|c| matches!(c, Cow::Borrowed(_)))
        && clean_f.as_ref().is_none_or(|c| matches!(c, Cow::Borrowed(_)));
    if unchanged {
        return Cow::Borrowed(qf);
    }
    let mut out = String::with_capacity(qf.len());
    if let Some(q) = clean_q
        && !q.is_empty()
    {
        out.push('?');
        out.push_str(&q);
    }
    if let Some(f) = clean_f
        && !f.is_empty()
    {
        out.push('#');
        out.push_str(&f);
    }
    Cow::Owned(out)
}

fn sanitize_url_depth(url: &str, depth: u8) -> Cow<'_, str> {
    let Some(qf_start) = url.find(['?', '#']) else {
        return Cow::Borrowed(url);
    };
    let (prefix, qf) = url.split_at(qf_start);
    match sanitize_query_fragment(qf, depth) {
        Cow::Borrowed(_) => Cow::Borrowed(url),
        Cow::Owned(clean_qf) => {
            let mut out = String::with_capacity(prefix.len() + clean_qf.len());
            out.push_str(prefix);
            out.push_str(&clean_qf);
            Cow::Owned(out)
        }
    }
}

/// Strips sensitive OAuth, OIDC, SAML, and credential query/fragment parameters (including
/// percent-encoded keys and nested redirect URLs up to depth 3) from `url` while preserving
/// non-sensitive URL components. Borrows `url` with zero heap allocations when clean.
pub fn sanitize_url(url: &str) -> Cow<'_, str> {
    sanitize_url_depth(url, 0)
}

/// Canonical `(key, host)` for an `http(s)` web URL without credentials and within [`MAX_URL_LENGTH`].
///
/// Key = lowercased authority without `www.` + pathname without trailing `/` + sanitized query +
/// sanitized fragment, so `http`, `https`, `www.`, trailing slash, and rotating OAuth/SAML params
/// collapse onto one row.
/// Returns `None` for non-web schemes (`file:`, `workspace:`, `artifact:`, `oc-preview:`, `about:`,
/// `data:`, `chrome-extension:`, etc.), malformed hosts, C0/C1/bidi controls, or URLs carrying `user:pass@`.
pub fn web_page(url: &str) -> Option<(String, String)> {
    if url.len() > MAX_URL_LENGTH || url.is_empty() {
        return None;
    }
    let rest = if let Some(r) = url.get(..7).filter(|s| s.eq_ignore_ascii_case("http://")).map(|_| &url[7..]) {
        r
    } else {
        url.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")).map(|_| &url[8..])?
    };
    if rest.chars().any(|c| c == ' ' || is_forbidden_control_or_bidi(c)) {
        return None;
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host_lower, port_suffix) = split_authority(authority)?;
    let canon_host = host_lower.strip_prefix("www.").unwrap_or(&host_lower);
    let tail = &rest[auth_end..];
    let (path_part, qf_part) = match tail.find(['?', '#']) {
        Some(idx) => (&tail[..idx], &tail[idx..]),
        None => (tail, ""),
    };
    let clean_path = path_part.trim_end_matches('/');
    let clean_qf = sanitize_query_fragment(qf_part, 0);
    let key = format!("{canon_host}{port_suffix}{clean_path}{clean_qf}");
    Some((key, host_lower))
}

/// Canonical key of `web_page`; `None` for URLs history never keeps.
pub fn page_key(url: &str) -> Option<String> {
    web_page(url).map(|(k, _)| k)
}

/// Strips C0/C1 controls and Unicode bidi overrides, sanitizes `http(s)://` URL-shaped titles,
/// trims, and bounds a page title to [`MAX_TITLE_LENGTH`] Unicode scalar values.
pub fn page_title(title: &str) -> String {
    sanitize_page_title(title, "")
}

/// Sanitizes a page title against both `http(s)://` URL-shaped titles and bare-URL fallback titles
/// that Chromium emits from `raw_url` when a document has no `<title>`, then strips C0/C1/bidi
/// controls and bounds to [`MAX_TITLE_LENGTH`] Unicode scalar values.
pub fn sanitize_page_title(title: &str, raw_url: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .filter(|&c| !is_forbidden_control_or_bidi(c))
        .collect();
    if cleaned.is_empty() {
        return cleaned;
    }
    let looks_like_url = has_http_scheme(&cleaned)
        || (!raw_url.is_empty()
            && cleaned.contains(['?', '#'])
            && (raw_url.starts_with(cleaned.as_str())
                || strip_http_scheme(raw_url).starts_with(cleaned.as_str())
                || bare(raw_url).starts_with(cleaned.as_str())));
    let sanitized = if looks_like_url { sanitize_url(&cleaned) } else { Cow::Borrowed(cleaned.as_str()) };
    if sanitized.chars().count() <= MAX_TITLE_LENGTH {
        sanitized.into_owned()
    } else {
        sanitized.chars().take(MAX_TITLE_LENGTH).collect()
    }
}

/// Strips `http://` / `https://` and a leading `www.` (ASCII case-insensitive).
pub fn bare(url: &str) -> &str {
    let no_scheme = strip_http_scheme(url);
    if no_scheme.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("www.")) {
        &no_scheme[4..]
    } else {
        no_scheme
    }
}

/// Extracts `scheme://authority` origin from an `http(s)` URL.
pub(crate) fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = if url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        ("https://", &url[8..])
    } else if url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        ("http://", &url[7..])
    } else {
        return None;
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let mut out = String::with_capacity(scheme.len() + authority.len());
    out.push_str(scheme);
    out.push_str(authority);
    out[scheme.len()..].make_ascii_lowercase();
    Some(out)
}

fn split_authority(authority: &str) -> Option<(String, String)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = authority[..=close].to_ascii_lowercase();
        let after = &authority[close + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            format!(":{p}")
        } else if after.is_empty() {
            String::new()
        } else {
            return None;
        };
        return Some((host, port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some((h.to_ascii_lowercase(), format!(":{p}")))
        }
        Some(_) => None,
        None => Some((authority.to_ascii_lowercase(), String::new())),
    }
}
