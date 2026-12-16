use emojis::Emoji;
use opencode_i18n::t;
use opencode_ui::popover::ViewportWindow;
use rune::{Cx, El, TextStyle, Transition, Tx, col, el, row, text};
use session_view::composer::composer_fill;
use session_view::palette::{Elevate as _, Pal};
use session_view::scroller::{Bar, scroller};
use session_view::style::UI;

use super::COLUMNS;
use crate::suggestions::{self, SuggestionsHost, boundary, max_height};

const GAP: f32 = 4.0;
const PAD: f32 = 8.0;
const FOOTER: f32 = 32.0;

fn cell<H: SuggestionsHost + 'static>(p: &Pal, e: &'static Emoji, selected: bool, w: f32, h: f32) -> El {
    let glyph = e.as_str();
    let size = (h * 0.56).min(w * 0.72).min(36.0);
    el().key(format!("emoji-{glyph}")).role("option").label_static(e.name())
        .focus_selected(selected).preserve_focus_on_press(true)
        .size(w, h).center().radius(8.0).instant_changes()
        .fill(if selected { p.pressed } else { p.layer2 })
        .border(1.0, if selected { p.v2.border_focus } else { rune::Color::TRANSPARENT })
        .child(text(glyph).font(TextStyle::new(size, 400.0).lh(size * 1.25)).color(p.text))
        .on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| suggestions::suggest_pointed(s, glyph, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| suggestions::suggest_pick(s, glyph, tx))
}

fn footer(p: &Pal, e: &Emoji, query: &str) -> El {
    let code = e.shortcodes().find(|s| s.eq_ignore_ascii_case(query)).or_else(|| e.shortcode());
    let mut info = row().key("emoji-info").h(FOOTER).w_full().px(6.0).pt(4.0).gap(8.0).center_y();
    if let Some(code) = code {
        info.push_child(text(format!(":{code}:")).font(UI).color(p.text).truncate().min_w(0.0).shrink());
    }
    if code != Some(e.name()) {
        info.push_child(text(e.name()).font(UI).color(p.muted).truncate().min_w(0.0).shrink());
    }
    info
}

pub fn view<H: SuggestionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    let picker = s.suggest().state.emoji()?;
    let active = picker.active()?;
    let width = cx.layout_with("composer", |r| r[2].round().to_bits()).map_or(0.0, f32::from_bits);
    let limit = max_height(boundary(cx).unwrap_or(640.0), false, true);
    // Eight columns like Switchblade's view_modes.blood. Fit the tiles to the composer
    // so resizing the pane never changes the cursor's row or column.
    let tile_w = ((width - 2.0 * PAD + GAP) / COLUMNS as f32 - GAP).clamp(1.0, 86.0);
    let tile_h = (tile_w * 0.78).round().clamp(38.0, 66.0);
    let stride = tile_h + GAP;
    let rows = picker.items.chunks(COLUMNS);
    let total = rows.len() as f32 * stride - GAP;
    let visible = ((limit - 2.0 * PAD - FOOTER + GAP) / stride).floor().max(1.0);
    let height = (visible * stride - GAP).min(total);
    let window = ViewportWindow::read("emoji-scroll", "emoji-list", height).clamped(total, height);
    let mut items = col().key("emoji-list").role("listbox").label_static(t!("rune.composer.emoji")).w_full();
    // Mount the active row even outside the viewport for keyboard reveal and accessibility.
    let mut bottom = 0.0;
    for (i, chunk) in rows.enumerate() {
        let top = i as f32 * stride;
        if !window.contains(top, tile_h) && !chunk.iter().any(|e| e.as_str() == active) {
            continue;
        }
        if top > bottom {
            items.push_child(el().h(top - bottom).w_full().instant_changes());
        }
        items.push_child(row().key(format!("emoji-line-{i}")).h(tile_h).w_full().gap(GAP).instant_changes()
            .children(chunk.iter().map(|e| cell::<H>(p, e, e.as_str() == active, tile_w, tile_h))));
        bottom = top + tile_h;
    }
    if total > bottom {
        items.push_child(el().h(total - bottom).w_full().instant_changes());
    }
    let viewport = col().w_full().h(height).on_scroll_offset(|_| {});
    Some(col().key("emoji").above("composer", 8.0).elevate(p.raised)
        .w(width).padding(PAD).radius(12.0).fill(composer_fill(p))
        .clip_soft(0.0).transition(Transition::none()).preserve_focus_on_press(true)
        .child(scroller("emoji-scroll").bar(Bar::MenuScroll).build::<()>(p, viewport, items))
        .child(footer(p, emojis::get(active)?, &picker.list.query))
        .on_press(|_: &mut H| {}))
}
