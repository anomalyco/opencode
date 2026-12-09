//! Strict hostile-input SVG sanitizer and viewBox normalizer for plugin-declared icons
//! (`icons/<name>.svg`).
//!
//! Treats every plugin SVG as untrusted input: enforces hard caps on byte length, nesting depth,
//! element count, shape count, path length/commands, and SMIL animation tracks; restricts markup
//! to safe plain-geometry vector elements and SMIL animation elements (`animate`,
//! `animateTransform`, `set`); forbids external references, `<script>`, `<foreignObject>`,
//! `<image>`, `<use>`, `<filter>`, `<mask>`, `<clipPath>`, `<style>`, arbitrary CSS, and event
//! handlers; and re-emits canonical escaped SVG body markup normalized onto a square
//! `0 0 view view` canvas with root presentation attributes preserved on an outer `<g>`.
//!
//! Every refusal returns a diagnostic naming the offending element, attribute, or CSS property so
//! rejected plugin icons are surfaced immediately in dev builds and the plugin console.

mod validate;

use std::fmt::Write as _;

use validate::{validate_anim, validate_group, validate_root, validate_shape};

/// Hard caps protecting the UI thread and `IconPool` from hostile or oversized plugin SVGs.
/// Numbers match Rune's backstop caps (`rune-text::icon::anim::parse`) 1:1; this validator
/// refuses first with plugin, icon, and attribute diagnostics.
pub const MAX_SVG_BYTES: usize = 32 * 1024;
pub const MAX_DEPTH: usize = 16;
pub const MAX_ELEMENTS: usize = 128;
pub const MAX_SHAPES: usize = 64;
pub const MAX_LAYERS: usize = 8;
pub const MAX_ANIMATIONS: usize = 16;
pub const MAX_PATH_BYTES: usize = 16 * 1024;
pub const MAX_PATH_COMMANDS: usize = 1024;
pub const MAX_POINTS_NUMBERS: usize = 1024;
pub const MAX_KEYFRAMES: usize = 64;
pub(super) const MAX_DASH_ENTRIES: usize = 32;
pub(super) const MIN_DASH_SUM: f32 = 0.5;
pub(super) const MAX_TRANSFORM_OPS: usize = 8;
pub(super) const MIN_VIEW_DIM: f32 = 1.0;
pub(super) const MAX_VIEW_DIM: f32 = 4096.0;
pub(super) const MIN_DUR_SECS: f32 = 0.016;
pub(super) const MAX_CLOCK_SECS: f32 = 3600.0;
pub(super) const MAX_REPEAT_COUNT: f32 = 10_000.0;
pub(super) const MAX_COORD: f32 = 4096.0;
pub(super) const MAX_STROKE_WIDTH: f32 = 256.0;
pub(super) const MAX_SCALE: f32 = 64.0;
pub(super) const MAX_SKEW_DEG: f32 = 85.0;
pub(super) const MIN_SPLINE_Y: f32 = -4.0;
pub(super) const MAX_SPLINE_Y: f32 = 5.0;

/// Canonicalized safe icon ready for [`crate::icons::intern_icon`].
#[derive(Clone, Debug)]
pub struct SanitizedIcon {
    pub view: f32,
    pub body: String,
    pub animated: bool,
    /// True when the body paints explicit hex colours (`fill="#..."` / `stroke="#..."`);
    /// Rune renders multi-colour icons statically even if they declare SMIL tags.
    pub is_color: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
    Svg,
    Group,
    Shape(ShapeKind),
    Anim(AnimKind),
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ShapeKind {
    Path,
    Circle,
    Ellipse,
    Rect,
    Line,
    Polyline,
    Polygon,
}

impl ShapeKind {
    pub(super) const fn tag(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
            Self::Rect => "rect",
            Self::Line => "line",
            Self::Polyline => "polyline",
            Self::Polygon => "polygon",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnimKind {
    Animate,
    AnimateTransform,
    Set,
}

impl AnimKind {
    pub(super) const fn tag(self) -> &'static str {
        match self {
            Self::Animate => "animate",
            Self::AnimateTransform => "animateTransform",
            Self::Set => "set",
        }
    }
}

/// Intentional plain-geometry presentation attributes allowed on `<svg>`, `<g>`, shapes, and
/// inside validated `style="..."` declarations. Each entry has an explicit value validator in
/// [`validate::validate_presentation`]; nothing referencing external resources or unvalidated
/// local IDs (`filter`, `mask`, `clip-path`, `marker-*`, `href`, `url(...)`) is permitted here.
pub(super) const PRESENTATION_ATTRS: [&str; 19] = [
    "fill",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "fill-rule",
    "clip-rule",
    "opacity",
    "fill-opacity",
    "stroke-opacity",
    "paint-order",
    "shape-rendering",
    "vector-effect",
    "visibility",
    "display",
    "color",
];

/// Validates and canonicalizes a plugin-supplied SVG document.
/// Returns `Err(reason)` naming the offending element/attribute when malformed, oversized, or
/// using disallowed constructs.
pub fn sanitize(svg: &str) -> Result<SanitizedIcon, String> {
    if svg.is_empty() {
        return Err("empty SVG".into());
    }
    if svg.len() > MAX_SVG_BYTES {
        return Err(format!("SVG size {} bytes exceeds {} byte limit", svg.len(), MAX_SVG_BYTES));
    }
    if svg.as_bytes().contains(&0) {
        return Err("SVG contains NUL byte".into());
    }
    let cleaned = strip_comments_and_prolog(svg)?;
    let mut parser = Scanner::new(&cleaned);
    let mut stack: Vec<(&str, TagKind)> = Vec::new();
    let mut elements = 0usize;
    let mut shapes = 0usize;
    let mut layers = 0usize;
    let mut animations = 0usize;
    let mut saw_root = false;
    let mut view_side = 16.0f32;
    let mut wrap_open = false;
    let mut body = String::with_capacity(cleaned.len().min(4096));

    while let Some(tok) = parser.next_token()? {
        match tok {
            Token::Text(txt) => {
                if !matches!(stack.last(), Some((_, TagKind::Skip))) && !txt.trim().is_empty() {
                    return Err("unexpected text content in SVG".into());
                }
            }
            Token::Close(name) => {
                let Some((open_name, kind)) = stack.pop() else {
                    return Err(format!("unmatched closing tag </{name}>"));
                };
                if open_name != name {
                    return Err(format!("mismatched closing tag </{name}> (expected </{open_name}>)"));
                }
                match kind {
                    TagKind::Svg => {
                        if wrap_open {
                            body.push_str("</g>");
                            wrap_open = false;
                        }
                    }
                    TagKind::Skip => {}
                    TagKind::Group | TagKind::Shape(_) | TagKind::Anim(_) => {
                        write!(body, "</{name}>").ok();
                    }
                }
            }
            Token::Open { name, attrs, self_closing } => {
                if matches!(stack.last(), Some((_, TagKind::Skip))) {
                    return Err(format!("nested element <{name}> inside metadata tag"));
                }
                let kind = classify_tag(name)?;
                if !saw_root {
                    if kind != TagKind::Svg {
                        return Err(format!("root element must be <svg>, got <{name}>"));
                    }
                    saw_root = true;
                } else if stack.is_empty() {
                    return Err(format!("trailing element <{name}> after </svg>"));
                } else if kind == TagKind::Svg {
                    return Err("nested <svg> is not allowed".into());
                }

                elements += 1;
                if elements > MAX_ELEMENTS {
                    return Err(format!("SVG exceeds element limit ({MAX_ELEMENTS})"));
                }
                if stack.len() + usize::from(!self_closing) > MAX_DEPTH {
                    return Err(format!("SVG exceeds nesting depth limit ({MAX_DEPTH})"));
                }

                match kind {
                    TagKind::Svg => {
                        let (side, tx, ty, root_pres) = validate_root(&attrs)?;
                        view_side = side;
                        if !self_closing {
                            let need_wrap = tx.abs() > 1e-4 || ty.abs() > 1e-4 || !root_pres.is_empty();
                            if need_wrap {
                                body.push_str("<g");
                                if tx.abs() > 1e-4 || ty.abs() > 1e-4 {
                                    write!(body, r#" transform="translate({tx} {ty})""#).ok();
                                }
                                emit_attrs(&mut body, &root_pres);
                                body.push('>');
                                wrap_open = true;
                            }
                            stack.push((name, kind));
                        }
                    }
                    TagKind::Skip => {
                        if !self_closing {
                            stack.push((name, kind));
                        }
                    }
                    TagKind::Group => {
                        let kept = validate_group(&attrs)?;
                        if kept.iter().any(|(k, v)| *k == "opacity" && v.parse::<f32>().is_ok_and(|o| o < 1.0)) {
                            layers += 1;
                            if layers > MAX_LAYERS {
                                return Err(format!("SVG exceeds opacity layer limit ({MAX_LAYERS})"));
                            }
                        }
                        body.push_str("<g");
                        emit_attrs(&mut body, &kept);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push((name, kind));
                        }
                    }
                    TagKind::Shape(sk) => {
                        shapes += 1;
                        if shapes > MAX_SHAPES {
                            return Err(format!("SVG exceeds shape limit ({MAX_SHAPES})"));
                        }
                        let kept = validate_shape(sk, &attrs)?;
                        write!(body, "<{name}").ok();
                        emit_attrs(&mut body, &kept);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push((name, kind));
                        }
                    }
                    TagKind::Anim(ak) => {
                        if !matches!(stack.last(), Some((_, TagKind::Group | TagKind::Shape(_)))) {
                            return Err(format!("animation <{name}> must sit inside a shape or group"));
                        }
                        animations += 1;
                        if animations > MAX_ANIMATIONS {
                            return Err(format!("SVG exceeds animation limit ({MAX_ANIMATIONS})"));
                        }
                        let kept = validate_anim(ak, &attrs)?;
                        write!(body, "<{name}").ok();
                        emit_attrs(&mut body, &kept);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push((name, kind));
                        }
                    }
                }
            }
        }
    }

    if !saw_root || !stack.is_empty() {
        return Err("incomplete SVG document".into());
    }
    if shapes == 0 {
        return Err("SVG draws no geometry".into());
    }
    let is_color = ["fill=\"#", "stroke=\"#", "stop-color=\"#"].iter().any(|p| body.contains(p));
    Ok(SanitizedIcon { view: view_side, body, animated: animations > 0, is_color })
}

fn classify_tag(name: &str) -> Result<TagKind, String> {
    match name {
        "svg" => Ok(TagKind::Svg),
        "g" => Ok(TagKind::Group),
        "path" => Ok(TagKind::Shape(ShapeKind::Path)),
        "circle" => Ok(TagKind::Shape(ShapeKind::Circle)),
        "ellipse" => Ok(TagKind::Shape(ShapeKind::Ellipse)),
        "rect" => Ok(TagKind::Shape(ShapeKind::Rect)),
        "line" => Ok(TagKind::Shape(ShapeKind::Line)),
        "polyline" => Ok(TagKind::Shape(ShapeKind::Polyline)),
        "polygon" => Ok(TagKind::Shape(ShapeKind::Polygon)),
        "animate" => Ok(TagKind::Anim(AnimKind::Animate)),
        "animateTransform" => Ok(TagKind::Anim(AnimKind::AnimateTransform)),
        "set" => Ok(TagKind::Anim(AnimKind::Set)),
        "title" | "desc" => Ok(TagKind::Skip),
        _ => Err(format!("disallowed element <{name}>")),
    }
}

fn strip_comments_and_prolog(src: &str) -> Result<String, String> {
    let mut out = String::with_capacity(src.len());
    let mut rest = src.strip_prefix('\u{feff}').unwrap_or(src);
    if let Some(pi_rest) = rest.strip_prefix("<?") {
        let Some(end) = pi_rest.find("?>") else {
            return Err("unterminated processing instruction".into());
        };
        validate_xml_decl(&pi_rest[..end])?;
        rest = &pi_rest[end + 2..];
    }
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        if let Some(comment) = after.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                return Err("unterminated XML comment".into());
            };
            rest = &comment[end + 3..];
            continue;
        }
        if after.starts_with("<!") {
            return Err("XML DTD or CDATA is not allowed".into());
        }
        if let Some(pi_rest) = after.strip_prefix("<?") {
            if !pi_rest.contains("?>") {
                return Err("unterminated processing instruction".into());
            }
            return Err("XML processing instruction is not allowed".into());
        }
        out.push('<');
        rest = &after[1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// XML 1.0 production `[3]`: `S ::= (#x20 | #x9 | #xD | #xA)+`.
const fn is_xml_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Validates the body of an XML 1.0 declaration (`XMLDecl`, production `[23]`):
/// `xml S 'version' Eq VersionNum (S 'encoding' Eq EncName)? (S 'standalone' Eq ('yes'|'no'))? S?`.
/// Rejects case variants, non-`XMLDecl` targets (`xml-stylesheet`, `xml-model`), non-XML
/// whitespace, missing/out-of-order/duplicate/unknown pseudo-attributes, and invalid values.
fn validate_xml_decl(pi: &str) -> Result<(), String> {
    let Some(mut rest) = pi.strip_prefix("xml") else {
        return Err("XML processing instruction is not allowed".into());
    };
    if !rest.as_bytes().first().is_some_and(|&b| is_xml_whitespace(b)) {
        return Err("XML processing instruction is not allowed".into());
    }

    // 0: expect `version`, 1: expect `encoding` or `standalone`, 2: expect `standalone`, 3: done.
    let mut stage = 0u8;
    loop {
        let ws_len = rest.bytes().take_while(|&b| is_xml_whitespace(b)).count();
        rest = &rest[ws_len..];
        if rest.is_empty() {
            break;
        }
        if ws_len == 0 {
            return Err("malformed XML declaration: missing whitespace between attributes".into());
        }
        let name_len = rest.bytes().take_while(|&b| !is_xml_whitespace(b) && b != b'=').count();
        if name_len == 0 {
            return Err("malformed XML declaration".into());
        }
        let name = &rest[..name_len];
        rest = &rest[name_len..];

        let pre_eq = rest.bytes().take_while(|&b| is_xml_whitespace(b)).count();
        rest = &rest[pre_eq..];
        let Some(after_eq) = rest.strip_prefix('=') else {
            return Err(format!("malformed XML declaration near {name:?}"));
        };
        let post_eq = after_eq.bytes().take_while(|&b| is_xml_whitespace(b)).count();
        rest = &after_eq[post_eq..];

        let Some(&quote) = rest.as_bytes().first().filter(|&&b| b == b'"' || b == b'\'') else {
            return Err(format!("XML declaration attribute {name:?} must be quoted"));
        };
        let after_quote = &rest[1..];
        let Some(val_end) = after_quote.bytes().position(|b| b == quote) else {
            return Err(format!("unterminated XML declaration attribute {name:?}"));
        };
        let val = &after_quote[..val_end];
        rest = &after_quote[val_end + 1..];

        match name {
            "version" if stage == 0 => {
                if !matches!(val, "1.0" | "1.1") {
                    return Err(format!("invalid XML declaration version {val:?}"));
                }
                stage = 1;
            }
            "encoding" if stage == 1 => {
                if !is_valid_xml_encoding(val) {
                    return Err(format!("invalid XML declaration encoding {val:?}"));
                }
                stage = 2;
            }
            "standalone" if stage == 1 || stage == 2 => {
                if !matches!(val, "yes" | "no") {
                    return Err(format!("invalid XML declaration standalone {val:?}"));
                }
                stage = 3;
            }
            _ => return Err(format!("disallowed XML declaration attribute {name:?}")),
        }
    }

    if stage == 0 {
        return Err("XML declaration missing version attribute".into());
    }
    Ok(())
}

/// XML 1.0 production `[81]`: `EncName ::= [A-Za-z] ([A-Za-z0-9._] | '-')*`.
fn is_valid_xml_encoding(val: &str) -> bool {
    let mut bytes = val.bytes();
    let Some(first) = bytes.next() else { return false };
    first.is_ascii_alphabetic()
        && val.len() <= 64
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

enum Token<'a> {
    Open { name: &'a str, attrs: Vec<(&'a str, String)>, self_closing: bool },
    Close(&'a str),
    Text(&'a str),
}

struct Scanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn next_token(&mut self) -> Result<Option<Token<'a>>, String> {
        if self.pos >= self.src.len() {
            return Ok(None);
        }
        let rem = &self.src[self.pos..];
        if !rem.starts_with('<') {
            let end = rem.find('<').unwrap_or(rem.len());
            self.pos += end;
            return Ok(Some(Token::Text(&rem[..end])));
        }
        if rem.starts_with("</") {
            let Some(close) = rem.find('>') else {
                return Err("unterminated closing tag".into());
            };
            let name = rem[2..close].trim();
            if !is_xml_name(name) {
                return Err(format!("invalid closing tag name {name:?}"));
            }
            self.pos += close + 1;
            return Ok(Some(Token::Close(name)));
        }
        // Scan opening tag respecting quoted attribute values.
        let bytes = rem.as_bytes();
        let mut i = 1usize;
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &rem[name_start..i];
        if !is_xml_name(name) {
            return Err(format!("invalid opening tag name {name:?}"));
        }
        let mut attrs = Vec::new();
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(format!("unterminated opening tag <{name}>"));
            }
            if bytes[i] == b'>' {
                self.pos += i + 1;
                return Ok(Some(Token::Open { name, attrs, self_closing: false }));
            }
            if bytes[i] == b'/' {
                if bytes.get(i + 1) != Some(&b'>') {
                    return Err(format!("malformed self-closing tag <{name}/>"));
                }
                self.pos += i + 2;
                return Ok(Some(Token::Open { name, attrs, self_closing: true }));
            }
            let attr_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' && bytes[i] != b'/' {
                i += 1;
            }
            let attr_name = &rem[attr_start..i];
            if !is_xml_name(attr_name) {
                return Err(format!("invalid attribute name {attr_name:?} on <{name}>"));
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'=') {
                return Err(format!("expected '=' after attribute {attr_name:?} on <{name}>"));
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
                return Err(format!("attribute {attr_name:?} on <{name}> must be quoted"));
            };
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(format!("unterminated attribute {attr_name:?} on <{name}>"));
            }
            let raw_val = &rem[val_start..i];
            i += 1;
            if attrs.len() >= 32 {
                return Err(format!("too many attributes on <{name}>"));
            }
            if attrs.iter().any(|(k, _)| *k == attr_name) {
                return Err(format!("duplicate attribute {attr_name:?} on <{name}>"));
            }
            attrs.push((attr_name, decode_entities(raw_val)?));
        }
    }
}

fn is_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

fn decode_entities(raw: &str) -> Result<String, String> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return Err("malformed XML entity".into());
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => return Err(format!("disallowed XML entity &{ent};")),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn emit_attrs(out: &mut String, attrs: &[(&str, String)]) {
    for (k, v) in attrs {
        write!(out, r#" {k}="{v}""#).ok();
    }
}
