//! The find bar over a file or a diff (`240 × 28 pt`, `r6` surface, `13 pt` UI input, `11 pt`
//! tabular count hidden while empty, and `20 × 20 r4` step/close buttons), unified with the
//! session timeline and terminal Find bars.

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate, Pal};
use opencode_ui::style::{INSTANT, UI};
use rune::{El, Key, Shadow, TextEdit, TextStyle, Transition, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;

const COUNT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).features("\"tnum\"");

/// What the bar does to the view it searches.
pub struct FindBar<S: 'static> {
    pub key: &'static str,
    /// Where its top sits in the view: 8 pt inside a plain scroll view, or under a sticky header.
    pub top: f32,
    pub edit: for<'a, 'b> fn(&'a mut S, &'b str) -> &'a mut TextEdit,
    /// The field's text changed: find it now, in the keystroke's own frame.
    pub changed: fn(&mut S, &str, &mut Tx),
    pub step: fn(&mut S, &str, bool, &mut Tx),
    pub close: fn(&mut S, &str, &mut Tx),
    /// Which view's: handed back to `edit`, `changed`, `step` and `close`.
    pub target: String,
}

fn step_button_shell(p: &Pal, up: bool, enabled: bool) -> El {
    let (key, label, bind) = if up {
        ("find-prev", opencode_i18n::t!("ui.fileSearch.previousMatch"), Bind::FindPrev)
    } else {
        ("find-next", opencode_i18n::t!("ui.fileSearch.nextMatch"), Bind::FindNext)
    };
    let glyph = icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted);
    let glyph = if up { glyph.icon_rotation(std::f32::consts::PI) } else { glyph };
    let b = row()
        .key(key)
        .role("button")
        .label_static(label)
        .help(label)
        .help_keys(bind.keycaps())
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .preserve_focus_on_press(true)
        .child(glyph);
    if enabled {
        b.focus_inset(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
    } else {
        b.opacity(0.4).disabled(true).focusable(false)
    }
}

fn close_button_shell(p: &Pal) -> El {
    let close_label = opencode_i18n::t!("ui.common.close");
    row()
        .key("find-close")
        .role("button")
        .label_static(close_label)
        .help(close_label)
        .help_keys([opencode_i18n::t!("common.key.esc")])
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
}

fn find_input_base(p: &Pal, input: &TextEdit, spellcheck: bool) -> El {
    opencode_ui::style::field(input, UI.lh(20.0))
        .key("find-input")
        .single_line()
        .truncate_fade()
        .spellcheck(spellcheck)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(opencode_i18n::t!("ui.fileSearch.placeholder"), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .label(opencode_i18n::t!("ui.fileSearch.placeholder"))
}

#[allow(clippy::too_many_arguments)]
fn find_bar_chrome(
    p: &Pal,
    key: &'static str,
    top: f32,
    focused: bool,
    has_query: bool,
    count: usize,
    index: usize,
    field: El,
    prev: El,
    next: El,
    close: El,
) -> El {
    let count_el = has_query.then(|| {
        let shown = if count > 0 { index + 1 } else { 0 };
        text(format!("{shown}/{count}")).key("find-count").font(COUNT).color(p.muted)
    });
    let top_inset = if top < 0.0 { 8.0 } else { top };
    let bar = row().key(key);
    let bar = match opencode_ui::palette::kit(p).forced {
        Some(highlight) => {
            let bar = bar.box_shadow(Shadow { spread: 1.0, color: p.text, ..Shadow::default() });
            if focused { bar.outline(2.0, 2.0, highlight) } else { bar }
        }
        None if focused => bar
            .elevate(p.floating)
            .box_shadow(Shadow { spread: 1.0, color: p.v2.border_focus, ..Shadow::default() }),
        None => bar.elevate(p.floating),
    };
    bar.transition(Transition::none())
        .pin(None, Some(top_inset), Some(8.0), None)
        .h(28.0)
        .w(240.0)
        .pl(8.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .child(
            row()
                .key("find-value")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
                .child(field),
        )
        .children(count_el)
        .child(row().key("find-actions").center_y().child(prev).child(next).child(close))
}

/// The bar, pinned in the view it searches: `count` matches with `index` lit.
pub fn find_bar<S: 'static>(p: &Pal, input: &TextEdit, count: usize, index: usize, spellcheck: bool, bar: FindBar<S>) -> El {
    let FindBar { key, top, edit, changed, step, close, target } = bar;
    let enabled = count > 0;
    let focused = input.focused;
    let has_query = !input.text.is_empty();
    let (t_edit, t_prev, t_next, t_close, t_submit, t_changed) = (
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        target,
    );
    let t_key = t_close.clone();
    let field = find_input_base(p, input, spellcheck)
        .on_edit(move |s: &mut S| edit(s, &t_edit))
        .on_input_change(move |s: &mut S, tx: &mut Tx| changed(s, &t_changed, tx))
        // The editor receives Escape and ⌘G/⇧⌘G before a pane shortcut. Unless an IME is using
        // it, dismiss or step the owning bar directly.
        .on_input_key(move |s: &mut S, ev, tx| {
            if edit(s, &t_key).is_composing() {
                return false;
            }
            if Bind::FindNext.matches_tx(ev, tx) {
                step(s, &t_key, true, tx);
                return true;
            }
            if Bind::FindPrev.matches_tx(ev, tx) {
                step(s, &t_key, false, tx);
                return true;
            }
            if !matches!(ev.key, Key::Enter | Key::Escape) {
                return false;
            }
            if ev.key == Key::Escape {
                close(s, &t_key, tx);
            } else {
                step(s, &t_key, !ev.mods.shift, tx);
            }
            true
        })
        .on_submit(move |s: &mut S, tx: &mut Tx| step(s, &t_submit, true, tx));
    let prev = {
        let b = step_button_shell(p, true, enabled);
        if enabled {
            b.on_press_tx(move |s: &mut S, tx: &mut Tx| {
                edit(s, &t_prev).focused = true;
                tx.focus("find-input", false);
                step(s, &t_prev, false, tx);
            })
        } else {
            b
        }
    };
    let next = {
        let b = step_button_shell(p, false, enabled);
        if enabled {
            b.on_press_tx(move |s: &mut S, tx: &mut Tx| {
                edit(s, &t_next).focused = true;
                tx.focus("find-input", false);
                step(s, &t_next, true, tx);
            })
        } else {
            b
        }
    };
    let close_btn = close_button_shell(p).on_press_tx(move |s: &mut S, tx: &mut Tx| close(s, &t_close, tx));
    find_bar_chrome(p, key, top, focused, has_query, count, index, field, prev, next, close_btn)
}

/// `content` with the find bar over its top right.
pub fn over(content: El, bar: Option<El>) -> El {
    match bar {
        Some(bar) => col().key("find-host").w_full().grow(1.0).min_h(0.0).child(content).child(bar),
        None => content,
    }
}
