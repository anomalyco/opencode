//! Multiline and code-editor `ui.field` rendering (`multiline`, `mono`, `lineNumbers`), kept in
//! its own module so `ui/nodes.rs` stays concise and focused.

use std::cell::RefCell;

use opencode_plugin_runtime::ui_nodes::dir;
use rune::{El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_psychoscript::NodeArgs;
use rustc_hash::FxHashMap;

use super::nodes::field::{
    AuxSeed, HandedKey, edit_target, find_handed_key, notify_aux_or_changed, notify_aux_or_key,
    notify_aux_or_submit, paste_fields,
};
use crate::App;
use crate::palette::{kit, pal};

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

/// Renders a multiline `ui.field`. Plain `multiline` (without `lineNumbers`) uses
/// `rune_kit::TextArea` with `auto_grow` and `return_inserts_newline(true)` (Enter inserts `\n`,
/// `Mod+Enter` submits). `lineNumbers` renders a scrollable monospace field with a synchronized gutter.
pub(super) fn build(
    a: &NodeArgs,
    edit: &TextEdit,
    plugin: String,
    index: usize,
    handed: Vec<HandedKey>,
    seed: Option<AuxSeed>,
) -> El {
    let p = *pal(a.dark());
    let line_numbers = a.flag("lineNumbers");
    let mono = a.flag("mono") || line_numbers;
    let disabled = a.flag("disabled");
    let read_only = a.flag("readOnly");
    let invalid = a.flag("invalid");
    let described_by = a
        .string("describedBy")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let error = a
        .string("error")
        .filter(|s| invalid && !s.is_empty())
        .map(str::to_owned);
    let line_height = 20.0;
    let text_dir = dir(a).unwrap_or(if mono { rune::Direction::Ltr } else { rune::Direction::Auto });

    if !mono && !line_numbers {
        let is_aux = seed.is_some();
        let min_rows = a.number("minRows").map_or(2, |n| (n.max(1.0)) as usize).min(24);
        let max_rows = a.number("maxRows").map_or(10, |n| (n.max(min_rows as f64)) as usize).min(48);
        let mut area = rune_kit::TextArea::new(edit)
            .placeholder(a.string("placeholder").unwrap_or_default().to_owned())
            .selection_style(p.field_selection)
            .invalid(invalid)
            .disabled(disabled)
            .read_only(read_only)
            .spellcheck(!mono)
            .line_home_end(true)
            .return_inserts_newline(true)
            .auto_grow(min_rows, max_rows);
        if let Some(msg) = error {
            area = area.description(msg);
        }
        if let Some(h) = a.number("h").filter(|h| h.is_finite() && *h > 0.0) {
            area = area.max_height(h as f32);
        }
        if let Some(w) = a.number("w").filter(|w| w.is_finite() && *w > 0.0) {
            area = area.width(Some(w as f32));
        } else if a.string("w") == Some("full") {
            area = area.width(None);
        }
        if !disabled && !read_only {
            if let Some(on_paste) = a.press_later("onPaste") {
                area = area.on_input_paste(move |app: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| {
                    on_paste.run(app, tx, paste_fields(content));
                    false
                });
            }
            let edit_plugin = plugin.clone();
            let change_plugin = plugin.clone();
            let submit_plugin = plugin.clone();
            let on_submit_cb = a.press_later("onSubmit");
            area = area
                .on_edit(move |app: &mut App| edit_target(app, &edit_plugin, index, seed.as_ref()))
                .on_change(move |app: &mut App, tx: &mut Tx| notify_aux_or_changed(app, &change_plugin, index, tx))
                .on_submit(move |app: &mut App, tx: &mut Tx| {
                    notify_aux_or_submit(app, &submit_plugin, index, on_submit_cb.as_ref(), tx);
                });
        }
        if !handed.is_empty() && !disabled {
            let key_plugin = plugin;
            area = area.on_key_preview(move |app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| {
                if !is_aux && super::editors::is_composing(app, &key_plugin, index) {
                    return false;
                }
                let Some(name) = find_handed_key(&handed, ev) else { return false };
                notify_aux_or_key(app, &key_plugin, index, name, tx);
                true
            });
        }
        let mut built = area.build(&kit(&p)).dir(text_dir);
        if let Some(target) = described_by {
            built = built.described_by(target);
        }
        return built;
    }

    let font = TextStyle::new(13.0, 440.0).mono().lh(line_height);
    let is_aux = seed.is_some();
    let mut input = session_view::style::field(edit, font)
        .spellcheck(false)
        .placeholder(a.string("placeholder").unwrap_or_default().to_owned(), p.faint)
        .selection_style(p.field_selection)
        .color(if disabled { p.faint } else { p.text })
        .line_home_end(true)
        .return_inserts_newline(true)
        .read_only(read_only || disabled)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .dir(text_dir)
        ;
    if invalid {
        input = input.invalid(true);
    }
    if let Some(msg) = error {
        input = input.description(msg);
    }
    if let Some(target) = described_by {
        input = input.described_by(target);
    }
    if line_numbers {
        input = input.nowrap();
    }

    let gutter_key = format!("code-field-gutter-{plugin}-{index}");
    let scroll_key = format!("code-field-scroll-{plugin}-{index}");

    if !disabled && !read_only {
        let edit_plugin = plugin.clone();
        let change_plugin = plugin.clone();
        let submit_plugin = plugin.clone();
        let on_submit_cb = a.press_later("onSubmit");
        input = input
            .on_edit(move |app: &mut App| edit_target(app, &edit_plugin, index, seed.as_ref()))
            .on_input_change(move |app: &mut App, tx: &mut Tx| notify_aux_or_changed(app, &change_plugin, index, tx))
            .on_submit(move |app: &mut App, tx: &mut Tx| {
                notify_aux_or_submit(app, &submit_plugin, index, on_submit_cb.as_ref(), tx);
            });
    }

    if !disabled && !read_only
        && let Some(on_paste) = a.press_later("onPaste")
    {
        input = input.on_input_paste(move |app: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| {
            on_paste.run(app, tx, paste_fields(content));
            false
        });
    }
    if !handed.is_empty() && !disabled {
        let key_plugin = plugin;
        input = input.on_input_key(move |app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| {
            if !is_aux && super::editors::is_composing(app, &key_plugin, index) {
                return false;
            }
            let Some(name) = find_handed_key(&handed, ev) else { return false };
            notify_aux_or_key(app, &key_plugin, index, name, tx);
            true
        });
    }

    let content = if line_numbers {
        let lines = edit.text.bytes().filter(|&b| b == b'\n').count() + 1;
        let (nums, digits) = gutter_numbers(lines);
        let gutter_w = (digits as f32 * 8.0 + 16.0).max(36.0);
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

    let mut box_el = col()
        .key(scroll_key)
        .px(10.0)
        .py(8.0)
        .radius(6.0)
        .fill(p.standard.surface)
        .border(1.0, border_color)
        .min_h(80.0);
    box_el = if line_numbers { box_el.scroll_xy() } else { box_el.scroll(ScrollSpec { stick_bottom: false }) }.child(content);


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