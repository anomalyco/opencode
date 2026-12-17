//! The floating Quote button over a settled timeline selection, and the bar a terminal shares.

use rune::{Cx, El, TextStyle, Transition, Tx, el, icon, row, text};
use session_view::composer::composer_fill;
use session_view::palette::{Elevate as _, Pal};

use super::{OUTLINE_QUOTE, QuoteHost, add, comment};

/// A selection under this many lines (and a half) is short: the button goes above it.
const SHORT_LINES: f32 = 3.0;
const GAP: f32 = 8.0;

const BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const TOO_LONG: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

struct ToolbarMeasure {
    origin: [f32; 2],
    rects: Vec<[f32; 4]>,
    view: [f32; 4],
    size: Option<(f32, f32)>,
    first_path: Option<String>,
    first_origin: Option<[f32; 4]>,
    hover_none: bool,
}

struct ToolbarPlacement {
    x: f32,
    y: f32,
    opacity: f32,
    truncated: bool,
}

fn place_toolbar(host: &dyn QuoteHost, m: ToolbarMeasure) -> Option<ToolbarPlacement> {
    let q = host.quotes();
    let offer = q.offer()?;
    let [ox, oy] = m.origin;
    let shell = |r: [f32; 4]| [r[0] - ox, r[1] - oy, r[2], r[3]];
    let rects: Vec<[f32; 4]> = m.rects.into_iter().map(shell).collect();
    let view = shell(m.view);
    let (b_top, b_bottom, b_left, b_right) = (view[1], view[1] + view[3], view[0], view[0] + view[2]);
    let unseen = || {
        m.size.is_none().then_some(ToolbarPlacement {
            x: 0.0,
            y: 0.0,
            opacity: 0.0,
            truncated: offer.truncated,
        })
    };
    let (Some(&first), Some(&last)) = (rects.first(), rects.last()) else { return unseen() };
    let (top, bottom) = (first[1], last[1] + last[3]);
    let visible: Vec<&[f32; 4]> = rects.iter().filter(|r| r[1] + r[3] > b_top.max(top) && r[1] < b_bottom.min(bottom)).collect();
    if visible.is_empty() {
        return unseen();
    }
    let left = visible.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let right = visible.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    let short = bottom - top < first[3] * (SHORT_LINES + 0.5);
    let (w, h) = m.size.unwrap_or((0.0, 0.0));
    let above = top - h - GAP;
    let below = bottom + GAP;
    let fits_above = above >= b_top + GAP && top <= b_bottom;
    let fits_below = below + h <= b_bottom - GAP && bottom >= b_top;
    let sides = if short || offer.backward { [(fits_above, above), (fits_below, below)] } else { [(fits_below, below), (fits_above, above)] };
    let y = sides.iter().find(|(fits, _)| *fits).map_or(b_bottom - h - GAP, |(_, y)| *y);
    // Where the quoted lines stand from their first text, for an editor that replaces the bar.
    if let (Some(path), Some(origin)) = (m.first_path, m.first_origin.map(shell)) {
        let rel_rects = rects.iter().map(|r| [r[0] - origin[0], r[1] - origin[1], r[2], r[3]]).collect();
        let bounds = match &offer.origin {
            super::Origin::Timeline => comment::Bounds::Timeline(offer.session.clone()),
            super::Origin::MarkdownFile { scroll_key, .. } => comment::Bounds::Element(scroll_key.clone()),
        };
        *q.placed.borrow_mut() = Some(comment::Anchor {
            bounds,
            path,
            rects: rel_rects,
            short,
            backward: offer.backward,
        });
    }
    let x = ((left + right - w) / 2.0).max(b_left + GAP).min((b_left + GAP).max(b_right - w - GAP));
    let (x, y) = if m.hover_none { ((b_left + b_right - w) / 2.0, b_bottom - h - GAP) } else { (x, y) };
    Some(ToolbarPlacement {
        x,
        y,
        opacity: if m.size.is_some() { 1.0 } else { 0.0 },
        truncated: offer.truncated,
    })
}

/// The floating Quote button, over the settled selection: above a short or backward one, else
/// under it, whichever fits in the timeline's viewport, centred on its visible lines.
pub fn toolbar<H: QuoteHost + 'static>(s: &H, p: &Pal, cx: &mut Cx<H>) -> Option<El> {
    let offer = s.quotes().offer()?;
    // Rune reads rects in layout points, before the zoomed shell's `El::scale`, and the shell
    // sits centred in the window-sized root: take off its corner to get the shell's points.
    let origin = cx.layout_with("zoomed", |r| [r[0], r[1]]).unwrap_or([0.0, 0.0]);
    // The selection's boxes first, so a pass before the timeline's layout still re-runs when
    // they arrive.
    let rects = cx.selection_rects();
    let view = match &offer.origin {
        super::Origin::Timeline => cx.window_layout(&format!("scroll-{}", offer.session))?,
        super::Origin::MarkdownFile { scroll_key, .. } => cx.window_layout(scroll_key)?,
    };
    // Its own size, from the last layout. Unmeasured, it lays out unseen in the same pass the
    // selection's boxes first arrive in, so the next pass has both.
    let size = cx.layout_size("quote-toolbar").map(|[w, h]| (w, h));
    // Prefer the first logical row's key, falling back to any mounted endpoint/mark key when the
    // start of a multi-viewport virtualized selection scrolled offscreen before release.
    let (first_path, first_origin) = s
        .quotes()
        .selection
        .as_ref()
        .and_then(|h| {
            h.ident
                .iter()
                .map(|(p, _)| p.as_str())
                .chain(h.source.iter().map(rune::TextMark::path))
                .filter_map(|p| anchor_key(p, &offer.session, &offer.origin))
                .find_map(|key| cx.window_layout(&key).map(|origin| (key, origin)))
        })
        .unzip();
    let placed = place_toolbar(
        s,
        ToolbarMeasure {
            origin,
            rects,
            view,
            size,
            first_path,
            first_origin,
            hover_none: cx.hover_none(),
        },
    )?;
    let mut bar = bar_with::<H>(p, placed.truncated, |s: &mut H, tx: &mut Tx| add(s, !tx.mods().alt, tx));
    if matches!(offer.origin, super::Origin::Timeline)
        && s.quotes().selection.as_ref().is_some_and(|h| !h.truncated)
    {
        let label = opencode_i18n::t!("ui.message.copy");
        let copy = el()
            .key("selection-copy")
            .role("button")
            .label_static(label)
            .help(label)
            .size(24.0, 24.0)
            .radius(4.0)
            .center()
            .hover(p.hover)
            .press(p.pressed)
            .child(icon(&rune_theme_opencode::icons::OUTLINE_COPY, 16.0).color(p.text))
            .on_press(|s: &mut H, tx: &mut Tx| {
                // Quote normalizes whitespace and caps length. Copy the original selection.
                if let Some(h) = &s.quotes().selection
                    && h.origin == super::Origin::Timeline
                    && !h.truncated
                    && super::origin_valid(s, &h.session, &h.origin)
                {
                    tx.copy(h.text.clone());
                }
            });
        bar = bar.child(copy);
    }
    Some(bar.absolute(placed.x, placed.y).unmirrored().paint_contained_self().opacity(placed.opacity))
}

/// The element the quoted lines are measured from, which moves with them: the timeline row the
/// selected text lies in (`scroll-{session}/timeline/{row}`, a key path naming it alone), or a
/// rendered Markdown file's pane-scoped row (`mdr-`) / document (`mdf-`) key.
/// Its own last segment can't be: a table cell's or a code block's text is unkeyed (`…/c0/#0`),
/// so nothing answered to it and the editor lost its place by the text, and a paragraph's
/// `b0` names the first such block in any message.
fn anchor_key(path: &str, session: &str, origin: &super::Origin) -> Option<String> {
    if matches!(origin, super::Origin::MarkdownFile { .. }) {
        return path
            .rsplit('/')
            .find(|s| (s.starts_with("mdr-") && !s.ends_with("-inner")) || s.starts_with("mdf-"))
            .map(str::to_owned);
    }
    let scroll = format!("scroll-{session}");
    let mut segments = path.split('/').skip_while(|s| *s != scroll);
    Some(match (segments.next(), segments.next(), segments.next()) {
        (Some(_), Some("timeline"), Some(row)) if !row.starts_with('#') => format!("{scroll}/timeline/{row}"),
        _ => path.rsplit('/').next().unwrap_or(path).to_owned(),
    })
}

fn bar_button_shell(p: &Pal) -> El {
    row()
        .key("quote-add")
        .role("button")
        .label_static(opencode_i18n::t!("session.quote.add"))
        .help(opencode_i18n::t!("session.quote.addWithoutComment"))
        .help_keys([opencode_ui::keymap::modifier_label(rune::ChordMod::Alt)])
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .child(icon(&OUTLINE_QUOTE, 16.0).color(p.text))
        .child(text(opencode_i18n::t!("session.quote.add")).font(BUTTON).color(p.text))
}

fn bar_frame_shell(p: &Pal, truncated: bool, button: El) -> El {
    row()
        .key("quote-toolbar")
        .role("toolbar")
        .label_static(opencode_i18n::t!("session.quote.actions"))
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(composer_fill(p))
        // --v2-elevation-raised.
        .elevate(p.raised)
        // It comes, goes and moves at once.
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .opacity_motion(rune::Anim::INSTANT)
        // Pressing it leaves the selection, and the prompt's focus, where they are.
        .keeps_text_selection()
        .children(truncated.then(|| text(opencode_i18n::t!("session.quote.tooLong")).font(TOO_LONG).color(p.muted).px(8.0)))
        .child(button)
}

/// The Quote toolbar with `on` as its button's press: the timeline's, or a terminal's.
pub fn bar_with<S: 'static>(p: &Pal, truncated: bool, on: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    let mut button = bar_button_shell(p);
    button = if truncated {
        button.opacity(0.5)
    } else {
        button.hover(p.hover).press(p.pressed).on_press(on)
    };
    bar_frame_shell(p, truncated, button)
}
