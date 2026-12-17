//! Multiline and code-editor `ui.field` rendering (`multiline`, `mono`, `lineNumbers`), kept in
//! its own module so `ui/nodes.rs` stays concise and focused.

use std::cell::RefCell;

use opencode_plugin_runtime::ui_nodes::dir;
use rune::{El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_psychoscript::NodeArgs;
use rustc_hash::FxHashMap;

use crate::App;
use crate::palette::{kit, pal};
use crate::plugin_host::{input_changed, key_pressed};

thread_local! {
    /// Small bounded cache mapping logical line count -> formatted gutter string.
    static GUTTER_CACHE: RefCell<FxHashMap<usize, String>> = RefCell::new(FxHashMap::default());
}

/// Approximate UI-thread heap bytes retained in `GUTTER_CACHE`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    GUTTER_CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |map| {
            let table = map
                .capacity()
                .saturating_mul(std::mem::size_of::<(usize, String)>() + 1);
            map.values()
                .fold(table, |acc, s| acc.saturating_add(s.capacity()))
        })
    })
}

fn gutter_numbers(lines: usize) -> (String, usize) {
    // Decimal digit count without formatting `lines` into a throwaway `String`.
    let digits = (lines.max(1).ilog10() as usize + 1).max(2);
    let cached = GUTTER_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(s) = map.get(&lines) {
            return s.clone();
        }
        if map.len() >= 16 {
            map.clear();
        }
        let mut nums = String::with_capacity(lines * (digits + 1));
        for i in 1..=lines {
            if i > 1 {
                nums.push('\n');
            }
            use std::fmt::Write as _;
            write!(&mut nums, "{i:>digits$}").ok();
        }
        map.insert(lines, nums.clone());
        nums
    });
    (cached, digits)
}

/// Renders a scrollable multiline `ui.field` with optional monospace code font (`mono`) and
/// synchronized line-number gutter (`lineNumbers`).
pub(super) fn build(
    a: &NodeArgs,
    edit: &TextEdit,
    plugin: String,
    index: usize,
    handed: Vec<(rune::Key, bool, &'static str)>,
) -> El {
    let p = *pal(a.dark());
    let mono = a.flag("mono") || a.flag("lineNumbers");
    let line_numbers = a.flag("lineNumbers");
    let in_aux = crate::plugin_host::aux_windows::aux_render_context().is_some();
    let disabled = a.flag("disabled");
    let read_only = a.flag("readOnly") || in_aux;
    let invalid = a.flag("invalid");
    let line_height = 20.0;
    let mut font = TextStyle::new(13.0, 440.0).lh(line_height);
    if mono {
        font = font.mono();
    }

    let mut input = session_view::style::field(edit, font)
        .spellcheck(!mono)
        .placeholder(a.string("placeholder").unwrap_or_default().to_owned(), p.faint)
        .selection_style(p.field_selection)
        .color(if disabled { p.faint } else { p.text })
        .line_home_end(true)
        .read_only(read_only || disabled)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .dir(dir(a).unwrap_or(if mono { rune::Direction::Ltr } else { rune::Direction::Auto }));

    // Disable soft-wrapping when line numbers are enabled so every logical line stays 1:1 with the gutter.
    if line_numbers {
        input = input.nowrap();
    }

    let gutter_key = format!("code-field-gutter-{plugin}-{index}");
    let scroll_key = format!("code-field-scroll-{plugin}-{index}");

    if !disabled && !in_aux {
        let edit_plugin = plugin.clone();
        let change_plugin = plugin.clone();
        let submit_plugin = plugin.clone();
        let on_submit_cb = a.press_later("onSubmit");
        input = input
            .on_edit(move |app: &mut App| {
                super::editors::note_side_field(app, &edit_plugin);
                super::editors::get_mut(app, &edit_plugin, index)
            })
            .on_input_change(move |app: &mut App, tx: &mut Tx| input_changed(app, &change_plugin, index, tx))
            .on_submit(move |app: &mut App, tx: &mut Tx| {
                super::nodes::fire_submit(app, &submit_plugin, index, on_submit_cb.as_ref(), tx);
            });
    }

    if !handed.is_empty() && !disabled && !in_aux {
        let key_plugin = plugin;
        input = input.on_input_key(move |app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| {
            if super::editors::is_composing(app, &key_plugin, index) {
                return false;
            }
            let Some(&(_, _, name)) = handed.iter().find(|(key, shift, _)| {
                ev.key == *key && ev.mods.shift == *shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt
            }) else {
                return false;
            };
            tx.instant();
            key_pressed(app, &key_plugin, index, name, tx);
            true
        });
    }

    let content = if line_numbers {
        let lines = edit.text.bytes().filter(|&b| b == b'\n').count() + 1;
        let (nums, digits) = gutter_numbers(lines);
        let gutter_w = (digits as f32 * 8.0 + 16.0).max(36.0);
        // Match the input font size (13.0) and line height (20.0) identically.
        let gutter_font = TextStyle::new(13.0, 440.0).mono().lh(line_height).features("'tnum' 1");
        let gutter = col()
            .key(gutter_key)
            .w(gutter_w)
            .pr(8.0)
            .child(text(nums).font(gutter_font).color(p.faint).a11y_hidden());
        let divider = el().w(1.0).fill(p.border_muted);
        row().w_full().gap(10.0).child(gutter).child(divider).child(input)
    } else {
        row().w_full().child(input)
    };

    let k = kit(&p);
    let border_color = if invalid {
        k.c.danger.border
    } else if edit.focused {
        p.v2.border_focus
    } else {
        p.border
    };

    // Do not set `.role("textbox")` on the outer wrapper: the inner `text_input` already exposes it.
    let mut box_el = col()
        .key(scroll_key)
        .px(10.0)
        .py(8.0)
        .radius(6.0)
        .fill(p.standard.surface)
        .border(1.0, border_color)
        .min_h(80.0);
    box_el = if line_numbers {
        box_el.scroll_xy()
    } else {
        box_el.scroll(ScrollSpec { stick_bottom: false })
    };
    box_el = box_el.child(content);

    if let Some(w) = a.number("w").filter(|w| *w > 0.0) {
        box_el = box_el.w(w as f32);
    } else if a.string("w") == Some("full") {
        box_el = box_el.w_full();
    }
    if let Some(h) = a.number("h").filter(|h| *h > 0.0) {
        box_el = box_el.h(h as f32);
    }
    if disabled {
        box_el = box_el.layer_opacity(0.5);
    }
    box_el
}
