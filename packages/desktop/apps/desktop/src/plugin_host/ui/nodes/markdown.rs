//! `ui.markdown` host node: body size/preset, line height, string/range highlights,
//! `selectable`, `onLink` interception, and native Mermaid diagram rendering via `session_view`.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::memo::PairHasher;
use rune::{Color, El, TextStyle, Tx};
use rune_kit::Highlight;
use rune_psychoscript::{Data, NodeArgs, Prop};
use session_view::TimelineHost;

use super::p;
use crate::palette::Pal;
use crate::App;

/// Domain tag (`b"plg_mdn1"`) isolating `ui.markdown` subtrees from sibling `rune::memo::cached` callers.
const MARKDOWN_DIGEST_TAG: u64 = 0x706c_675f_6d64_6e31;

fn resolve_body_font(a: &NodeArgs) -> Option<TextStyle> {
    let base = session_view::style::MD;
    let size_lh = match a.data("size") {
        Some(Data::String(s)) => match s.as_str() {
            "small" => Some((12.0_f32, 18.0_f32)),
            "normal" => Some((13.0_f32, 20.0_f32)),
            "large" => Some((14.0_f32, 22.0_f32)),
            _ => None,
        },
        Some(Data::Number(n)) if n.is_finite() && n > 0.0 => Some((n as f32, (n as f32) * 1.5)),
        Some(Data::Integer(n)) if n > 0 => Some((n as f32, (n as f32) * 1.5)),
        _ => None,
    };
    let explicit_lh = a.number("lineHeight").filter(|n| n.is_finite() && *n > 0.0).map(|n| n as f32);
    match (size_lh, explicit_lh) {
        (Some((sz, lh)), ov) => Some(TextStyle::new(sz, base.weight).lh(ov.unwrap_or(lh))),
        (None, Some(lh)) => Some(base.lh(lh)),
        (None, None) => None,
    }
}

fn as_usize(d: &Data) -> Option<usize> {
    d.as_i64()
        .and_then(|n| usize::try_from(n.max(0)).ok())
        .or_else(|| d.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as usize))
}

fn collect_highlights(source: &str, items: Option<&[Data]>) -> Vec<(Range<usize>, Highlight)> {
    let Some(items) = items else {
        return Vec::new();
    };
    let len = source.len();
    let mut out = Vec::new();
    for item in items {
        match item {
            Data::String(needle) if !needle.is_empty() => {
                let mut offset = 0;
                while let Some(pos) = source[offset..].find(needle.as_str()) {
                    let start = offset + pos;
                    let end = start + needle.len();
                    out.push((start..end, Highlight::new()));
                    offset = end;
                    if out.len() >= 256 {
                        return out;
                    }
                }
            }
            Data::Map(_) => {
                let (Some(raw_start), Some(raw_end)) = (as_usize(item.get("start")), as_usize(item.get("end"))) else {
                    continue;
                };
                let start = source.floor_char_boundary(raw_start.min(len));
                let end = source.ceil_char_boundary(raw_end.min(len));
                if start >= end {
                    continue;
                }
                let style = if item.get("kind").as_str() == Some("current") {
                    Highlight::current()
                } else {
                    Highlight::new()
                };
                out.push((start..end, style));
                if out.len() >= 256 {
                    return out;
                }
            }
            _ => {}
        }
    }
    out
}

type OnLink = Rc<dyn Fn(&mut App, &str, &mut Tx)>;

struct MarkdownInput<'a> {
    pal: &'a Pal,
    source: &'a str,
    width: f32,
    ink: Color,
    body_font: Option<TextStyle>,
    highlights: Option<&'a [Data]>,
    selectable: bool,
    streaming: bool,
}

fn f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

fn hash_str(s: &str, h: &mut PairHasher) {
    s.len().hash(h);
    h.write(s.as_bytes());
}

fn hash_highlights(items: Option<&[Data]>, h: &mut PairHasher) {
    let Some(items) = items else {
        0u8.hash(h);
        return;
    };
    (1u8, items.len()).hash(h);
    for item in items {
        match item {
            Data::String(needle) if !needle.is_empty() => {
                1u8.hash(h);
                hash_str(needle, h);
            }
            Data::Map(_) => (
                2u8,
                as_usize(item.get("start")),
                as_usize(item.get("end")),
                item.get("kind").as_str() == Some("current"),
            )
                .hash(h),
            _ => 0u8.hash(h),
        }
    }
}

/// Matches `rune_kit`'s `renderers::may_have_math_fence` escape guard for entity-encoded or
/// backslash-escaped fence language labels (e.g. ```` ```m&#97;th ```` or ```` ```\math ````)
/// that `rune_kit::math::may_have_math` does not scan for, while keeping plain fences whose
/// bodies contain `&` or `\` memoized.
fn fence_info_has_escape(src: &str) -> bool {
    for marker in ["```", "~~~"] {
        let fence_byte = marker.as_bytes()[0];
        let mut rem = src;
        while let Some(pos) = rem.find(marker) {
            let after = &rem[pos + 3..];
            let skip = after.bytes().take_while(|&b| b == fence_byte).count();
            let rest = &after[skip..];
            let line_end = rest.find('\n').unwrap_or(rest.len());
            let word = rest[..line_end]
                .trim()
                .split(|c: char| c.is_whitespace() || c == ',')
                .next()
                .unwrap_or("");
            if word.contains(['&', '\\']) {
                return true;
            }
            rem = &rest[line_end..];
        }
    }
    false
}

/// 128-bit `RandomState`-seeded SipHash digest of every input read by [`build_markdown`].
///
/// Window environment inputs (`dark`, scale, reduced motion, contrast, sRGB blend) and active
/// `Provided` values are mixed separately by `rune::memo::cached`.
fn markdown_digest(
    input: &MarkdownInput<'_>,
    link_help_ver: u64,
    has_fence: bool,
    code_blocks_ver: u64,
) -> (u64, u64) {
    let mut h = PairHasher::new();
    MARKDOWN_DIGEST_TAG.hash(&mut h);
    (
        input.pal.theme,
        input.pal.generation,
        input.pal.dark,
        input.pal.forced,
        input.pal.readable,
        opencode_ui::themes::raised_contrast(),
        opencode_ui::readability::stamp(),
    )
        .hash(&mut h);
    opencode_i18n::locale().id().hash(&mut h);
    // Include `code_blocks_ver` and `syntax::web_ready_generation()` unconditionally because
    // indented code blocks have no fence markers yet still run `code_card` (which renders
    // language-independent plugin actions).
    (
        f32_bits(opencode_ui::scroller::device_scale()),
        rune::text::font_epoch(),
        opencode_ui::style::hover_none(),
        link_help_ver,
        code_blocks_ver,
        rune_kit::syntax::web_ready_generation(),
    )
        .hash(&mut h);
    (f32_bits(input.width), input.ink, input.body_font, input.selectable, input.streaming)
        .hash(&mut h);
    hash_str(input.source, &mut h);
    hash_highlights(input.highlights, &mut h);
    if has_fence {
        (
            1u8,
            session_view::diagram::shown_id(),
            rune_kit::mermaid::web_ready_generation(),
            rune_kit::markdown::renderer_generation(),
        )
            .hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    h.finish128()
}

fn build_markdown(input: &MarkdownInput<'_>, on_link: Option<OnLink>) -> El {
    let mut md = session_view::style::markdown_style(input.pal, input.ink, input.width);
    if let Some(font) = input.body_font {
        md = md.body_font(font);
    }
    let raw_highlights = collect_highlights(input.source, input.highlights);
    let highlights: Vec<_> = raw_highlights
        .iter()
        .map(|(r, hl)| (std::slice::from_ref(r), hl.clone()))
        .collect();
    let has_on_link = on_link.is_some();
    session_view::style::markdown_plugin::<App>(
        input.pal,
        input.source,
        input.streaming,
        md,
        &highlights,
        input.selectable,
        has_on_link,
        on_link,
    )
}

pub(super) fn markdown(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let source = a.string("source").unwrap_or_default();
    let width = a.number("w").map_or_else(session_view::style::content_w, |w| w as f32);
    let ink = a.color("color").unwrap_or(pal.text);
    let body_font = resolve_body_font(a);
    let highlights = match a.get("highlights") {
        Some(Prop::Data(Data::List(items))) => Some(items.as_slice()),
        _ => None,
    };
    let selectable = match a.get("selectable") {
        Some(Prop::Bool(b) | Prop::Data(Data::Bool(b))) => *b,
        _ => true,
    };
    let on_link_press = a.press_later("onLink");
    let streaming = a.flag("streaming");
    let input = MarkdownInput {
        pal: &pal,
        source,
        width,
        ink,
        body_font,
        highlights,
        selectable,
        streaming,
    };
    if let Some(press) = on_link_press {
        let on_link = Rc::new(move |app: &mut App, url: &str, tx: &mut Tx| {
            press.run(app, tx, vec![("href", Data::String(url.to_owned()))]);
        }) as OnLink;
        return Ok(build_markdown(&input, Some(on_link)));
    }
    let has_fence = source.contains("```") || source.contains("~~~");
    let may_have_math =
        rune_kit::math::may_have_math(source) || (has_fence && fence_info_has_escape(source));
    let link_help_ver = (!streaming && !may_have_math)
        .then(<App as TimelineHost>::reply_link_help_version)
        .flatten();
    // Skip whole-doc memoization while streaming (avoids churning `MemoCache` with one-shot
    // prefixes), when math may rasterize asynchronously (`rune_kit::math::poll_*`), when link
    // tooltips have no host version, or when a fenced block can invoke a plugin `AddCodeBlock`
    // surface (indented code blocks have `language == None` and never invoke `AddCodeBlock`).
    if let Some(link_help_ver) = link_help_ver
        && !(has_fence && <App as TimelineHost>::has_markdown_code_blocks())
    {
        let code_blocks_ver = <App as TimelineHost>::active_code_blocks_version();
        let digest = markdown_digest(&input, link_help_ver, has_fence, code_blocks_ver);
        return Ok(rune::memo::cached(digest, || build_markdown(&input, None)));
    }
    Ok(build_markdown(&input, None))
}