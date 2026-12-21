use base64::Engine as _;

use super::{EmbedTarget, MAX_INLINE_HTML_BYTES};

/// Validates an inline HTML document for `Embeds:CreateAsync({ html = ... })`.
pub fn validate_inline_html(html: &str) -> Result<EmbedTarget, String> {
    if html.len() > MAX_INLINE_HTML_BYTES {
        return Err(format!("Inline HTML exceeds maximum size of {MAX_INLINE_HTML_BYTES} bytes"));
    }
    Ok(EmbedTarget::Html { display_url: "about:srcdoc".to_owned(), html: html.to_owned() })
}

/// Enforces `browser-policy` URL safety for plugin embeds.
pub fn validate_embed_url(raw: &str) -> Result<EmbedTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(EmbedTarget::Url("about:blank".to_owned()));
    }
    if let Some(html) = parse_data_html(trimmed)? {
        return Ok(EmbedTarget::Html { display_url: "data:text/html".to_owned(), html });
    }
    if browser_policy::is_file_scheme(trimmed) {
        return Err("Embeds cannot load file:// URLs.".to_owned());
    }
    if browser_policy::is_http_with_credentials(trimmed) {
        return Err("Embeds do not allow URLs with embedded credentials.".to_owned());
    }
    let Some(origin) = browser_policy::destination_origin(trimmed) else {
        return Err(
            "Embed URLs must use https://, loopback http:// (localhost / 127.0.0.1), about:blank, or data:text/html."
                .to_owned(),
        );
    };
    if origin.starts_with("https://") {
        return Ok(EmbedTarget::Url(trimmed.to_owned()));
    }
    if let Some(authority) = origin.strip_prefix("http://") {
        let host = if let Some(rest) = authority.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        if browser_policy::loopback_host(host) {
            return Ok(EmbedTarget::Url(trimmed.to_owned()));
        }
        return Err(
            "Plain http:// embed URLs are only permitted for localhost / 127.0.0.1 loopback hosts; use https://."
                .to_owned(),
        );
    }
    Err("Unsupported embed URL scheme.".to_owned())
}

fn parse_data_html(trimmed: &str) -> Result<Option<String>, String> {
    if trimmed.len() < 5 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return Ok(None);
    }
    let Some((meta, payload)) = trimmed[5..].split_once(',') else {
        return Err("Malformed data:text/html URL.".to_owned());
    };
    let parts: Vec<&str> = meta.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
    if !parts.first().is_some_and(|mime| mime.eq_ignore_ascii_case("text/html")) {
        return Err("Only data:text/html data URLs are allowed in embeds.".to_owned());
    }
    let is_base64 = parts.iter().skip(1).any(|p| p.eq_ignore_ascii_case("base64"));
    let decoded = if is_base64 {
        let compact: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if compact.len() > MAX_INLINE_HTML_BYTES * 2 {
            return Err("data:text/html payload exceeds maximum size.".to_owned());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|e| format!("Invalid base64 in data:text/html URL: {e}"))?;
        String::from_utf8(bytes).map_err(|_| "data:text/html payload must be valid UTF-8.".to_owned())?
    } else {
        if payload.len() > MAX_INLINE_HTML_BYTES * 3 {
            return Err("data:text/html payload exceeds maximum size.".to_owned());
        }
        percent_decode_utf8(payload)?
    };
    if decoded.len() > MAX_INLINE_HTML_BYTES {
        return Err(format!("data:text/html payload exceeds maximum size of {MAX_INLINE_HTML_BYTES} bytes"));
    }
    Ok(Some(decoded))
}

fn percent_decode_utf8(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| "data:text/html payload must be valid UTF-8.".to_owned())
}
