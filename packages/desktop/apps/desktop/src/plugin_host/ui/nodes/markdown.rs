//! `ui.markdown` host node: body size/preset, line height, string/range highlights,
//! `selectable`, `onLink` interception, and native Mermaid diagram rendering via `session_view`.

use std::ops::Range;
use std::rc::Rc;

use rune::{El, TextStyle, Tx};
use rune_kit::Highlight;
use rune_psychoscript::{Data, NodeArgs};

use super::p;
use crate::App;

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

fn collect_highlights(source: &str, a: &NodeArgs) -> Vec<(Range<usize>, Highlight)> {
    let Some(Data::List(items)) = a.data("highlights") else {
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
                let (Some(raw_start), Some(raw_end)) = (as_usize(&item.get("start")), as_usize(&item.get("end"))) else {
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

pub(super) fn markdown(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let source = a.string("source").unwrap_or_default().to_owned();
    let width = a.number("w").map_or_else(session_view::style::content_w, |w| w as f32);
    let ink = a.color("color").unwrap_or(pal.text);
    let mut md = session_view::style::markdown_style(&pal, ink, width);
    if let Some(font) = resolve_body_font(a) {
        md = md.body_font(font);
    }
    let raw_highlights = collect_highlights(&source, a);
    let highlights: Vec<_> = raw_highlights
        .iter()
        .map(|(r, hl)| (std::slice::from_ref(r), hl.clone()))
        .collect();
    let selectable = match a.data("selectable") {
        Some(Data::Bool(b)) => b,
        _ => true,
    };
    let on_link_press = a.press_later("onLink");
    let has_on_link = on_link_press.is_some();
    let on_link: Option<Rc<dyn Fn(&mut App, &str, &mut Tx)>> = on_link_press.map(|press| {
        Rc::new(move |app: &mut App, url: &str, tx: &mut Tx| {
            press.run(app, tx, vec![("href", Data::String(url.to_owned()))]);
        }) as Rc<dyn Fn(&mut App, &str, &mut Tx)>
    });
    Ok(session_view::style::markdown_plugin::<App>(
        &pal,
        &source,
        a.flag("streaming"),
        md,
        &highlights,
        selectable,
        has_on_link,
        on_link,
    ))
}