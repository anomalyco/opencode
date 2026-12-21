//! The file panel frame Review and Files share (`SessionFilePanelV2`, `SessionReviewV2Sidebar`,
//! `session-review-v2.css`, `file-tree.css`): the tree toggle pinned at the panel's top left, the
//! 48 px sidebar header and toolbar, the borderless filter field, and 28 px tree rows.

use rune::{Color, El, Icon, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::diff::FileStatus;
use rune_theme_opencode::icons as ic;
use rune_theme_opencode::tree_icons::TreeIcon;
use crate::palette::{Pal, kit};
use crate::style::UI;

/// The header and toolbar height, and where their content starts past the toggle
/// (`data-sidebar-toggle-gap="10"`).
pub const BAR_H: f32 = 48.0;
pub const TOGGLE_INSET: f32 = 54.0;
pub const ROW_H: f32 = 28.0;
/// Each tree level's indent in Desktop's Pierre tree (`@pierre/trees@1.0.0-beta.6` `dist/style.js` +
/// `packages/gui-plugins/src/file/pierre-tree.tsx:54-67`):
/// `--trees-item-row-gap (6px) + (--trees-icon-width (16px) / 2 - 0.5px) + border (1px) + (--trees-level-gap (8px) - 1px) = 21.5px`.
pub const INDENT: f32 = 21.5;

pub static FILETREE: Icon = Icon {
    name: "panel-filetree",
    view: 16.0,
    body: r#"<path d="M2.5 1.5V12.2484H6.75M2.5 4.74838H6.75" stroke="currentColor" fill="none"/><rect x="8.5" y="3.2168" width="6" height="3" fill="none" stroke="currentColor"/><rect x="8.5" y="10.75" width="6" height="3" fill="none" stroke="currentColor"/>"#,
};
static SEARCH: Icon = Icon {
    name: "panel-filter-search",
    view: 14.0,
    body: r#"<path d="M12.25 12.25L10.0625 10.0625M11.0833 6.41667C11.0833 8.994 8.994 11.0833 6.41667 11.0833C3.83934 11.0833 1.75 8.994 1.75 6.41667C1.75 3.83934 3.83934 1.75 6.41667 1.75C8.994 1.75 11.0833 3.83934 11.0833 6.41667Z" stroke="currentColor" stroke-linecap="square" fill="none"/>"#,
};
static CHEVRON_DOWN: Icon = Icon {
    name: "panel-tree-chevron-down",
    view: 16.0,
    body: r#"<path d="M5 6.5L8 9.5L11 6.5" stroke="currentColor" fill="none"/>"#,
};
static CHEVRON_RIGHT: Icon = Icon {
    name: "panel-tree-chevron-right",
    view: 16.0,
    body: r#"<path d="M6.5 5L9.5 8L6.5 11" stroke="currentColor" fill="none"/>"#,
};

fn sidebar_toggle_shell(p: &Pal, key: &'static str, open: bool, disabled: bool, end: bool) -> El {
    // `session-review-v2-sidebar-toggle`: 8 from the inline start, or from the inline end with
    // the sidebar on the end edge (`data-sidebar-side="end"`).
    let b = if end { el().pin(None, Some(9.5), Some(8.0), None) } else { el().absolute(8.0, 9.5) };
    // Flatten disabled 50% opacity directly into fill + ink so neither unselected nor locked-open
    // toggles allocate an isolated GPU `Disposition::Render` layer: transparent fills scale ink
    // alpha directly, and filled toggles dim the fill and pre-blend `flat(icon, flat(fill, bg))`
    // over `p.bg_base` at 50% (matching container `.opacity(0.5)`, including translucent theme fills).
    let base_fill = if open { p.layer2 } else { Color::TRANSPARENT };
    let (fill, ink) = if !disabled {
        (base_fill, p.icon)
    } else if base_fill.a == 0.0 {
        (Color::TRANSPARENT, p.icon.alpha(p.icon.a * 0.5))
    } else {
        let flat_fill = crate::palette::flat(base_fill, p.bg_base);
        (
            base_fill.alpha(base_fill.a * 0.5),
            crate::palette::over(p.bg_base, crate::palette::flat(p.icon, flat_fill), 0.5),
        )
    };
    let b = b
        .key(key)
        .size(36.0, 28.0)
        .radius(6.0)
        .center()
        .fill(fill)
        .role("button")
        .label_static(opencode_i18n::t!("ui.sessionReviewV2.toggleSidebar"))
        .help(opencode_i18n::t!("ui.sessionReviewV2.toggleSidebar"))
        .help_keys(crate::keymap::Bind::TreeToggle.keycaps())
        .child(icon(&FILETREE, 16.0).color(ink));
    if disabled {
        return b.inert();
    }
    b
        .hover(if open { p.layer2 } else { p.hover })
        .press(p.pressed)
}

/// The tree toggle (`SessionReviewV2SidebarToggle`): 36 × 28 at 8, 9.5 from the panel's corner
/// at its start, or at its `end` with the sidebar there, on `layer-02` while the tree shows.
pub fn sidebar_toggle<S: 'static>(
    p: &Pal,
    key: &'static str,
    open: bool,
    disabled: bool,
    end: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let b = sidebar_toggle_shell(p, key, open, disabled, end);
    if disabled {
        return b;
    }
    b.on_press(press)
}

/// The sidebar's header: its title past the toggle, then whatever ends it (stats, actions).
pub fn sidebar_header(key: &'static str, title: El, end: Option<El>) -> El {
    row()
        .key(key)
        .w_full()
        .h(BAR_H)
        .pl(TOGGLE_INSET)
        .pr(16.0)
        .gap(8.0)
        .center_y()
        .child(title.shrink().min_w(0.0))
        .child(el().grow(1.0))
        .children(end)
}

fn filter_field_input(p: &Pal, key: &str, edit: &TextEdit, placeholder: &str, spellcheck: bool) -> El {
    crate::style::field(edit, UI)
        .key(key.to_owned())
        // Named by its placeholder, which goes once a letter is typed.
        .label(placeholder.to_owned())
        .single_line()
        .spellcheck(spellcheck)
        .placeholder(placeholder.to_owned(), p.faint)
        .selection_style(p.field_selection)
        .color(p.text)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
}

fn filter_clear_shell(p: &Pal) -> El {
    el().key("filter-clear")
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .hover(p.hover)
        .role("button")
        .label_static(opencode_i18n::t!("ui.list.clearFilter"))
        .child(icon(&ic::CLOSE, 16.0).color(p.icon_muted))
}

/// The whole 28 pt box focuses `input_key`, not just the 16 pt line of text inside it: a press
/// on the magnifier or the padding lands on the frame, which the input itself never sees.
fn filter_field_frame<S: 'static>(p: &Pal, hovered_key: &str, input_key: &str, focused: bool, input: El, clear: Option<El>) -> El {
    let input_key = input_key.to_owned();
    let field = row()
        .key(hovered_key.to_owned())
        // A press target only: not a control of its own in Tab order or the a11y tree.
        .role("none")
        .tab_index(-1)
        .on_press(move |_: &mut S, tx: &mut Tx| {
            if tx.focused() != Some(input_key.as_str()) {
                tx.focus(input_key.clone(), false);
            }
        })
        .w_full()
        .h(28.0)
        .mt(3.0)
        .pl(8.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if focused { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .border(1.0, if focused { kit(p).c.border_focus } else { Color::TRANSPARENT })
        .motion(rune::Spring::NONE)
        .child(icon(&SEARCH, 14.0).color(p.icon_muted))
        .child(input)
        .children(clear);
    col().w_full().px(8.0).pb(4.0).child(field)
}

/// The sidebar's filter (`TextInput` on the invisible surface): 28 px, no fill until hovered or
/// focused, then the hover overlay and, focused, a 1 px focus ring. It marks misspelled words
/// as Desktop's `TextInput` does, when `spellcheck` (Settings › General › Spellcheck).
#[allow(clippy::too_many_arguments)]
pub fn filter_field<S: 'static>(
    p: &Pal,
    key: &str,
    edit: &TextEdit,
    hovered_key: &str,
    placeholder: &str,
    on_edit: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
    on_submit: impl Fn(&mut S, &mut Tx) + 'static,
    clear: impl Fn(&mut S, &mut Tx) + 'static,
    spellcheck: bool,
    on_key: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
) -> El {
    let input = filter_field_input(p, key, edit, placeholder, spellcheck)
        .on_edit(on_edit)
        .on_submit(on_submit)
        .on_input_key(on_key);
    let clear_btn = (!edit.text.is_empty()).then(|| filter_clear_shell(p).on_press(clear));
    filter_field_frame::<S>(p, hovered_key, key, edit.focused, input, clear_btn)
}

/// Files' workspace tree (`@pierre/trees` as Desktop styles it): 12 at 500.
pub const PIERRE: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

/// A tree row (`file-tree-v2-row`) with its name in `font`: a folder shows only its chevron,
/// 1 px low, a file its `@pierre/trees` icon, in its type's colour on the selected row; the
/// selected row takes the pressed overlay and the base text colour.
pub fn tree_row_in(p: &Pal, name: &str, depth: u32, expanded: Option<bool>, file_glyph: Option<TreeIcon>, selected: bool, font: TextStyle) -> El {
    let lead = match (expanded, file_glyph) {
        (Some(open), _) => icon(if open { &CHEVRON_DOWN } else { &CHEVRON_RIGHT }, 16.0)
            .color(if selected { p.text } else { p.icon_muted })
            .offset(0.0, 1.0),
        (None, Some(t)) => icon(t.icon(), 16.0).color(if selected { t.color(p.dark) } else { p.icon_muted }),
        (None, None) => el().size(16.0, 16.0),
    };
    let base = match expanded {
        Some(open) => row().expanded(open),
        None => row(),
    };
    // Official `packages/gui-plugins/src/file/pierre-tree.tsx:50,86`: long labels keep their
    // natural unwrapped width (`flex: 1 0 auto; max-width: none; overflow: visible; white-space: nowrap`)
    // so deeply nested rows scroll sideways instead of clipping to zero width.
    base.w_full()
        .h(ROW_H)
        .pl(8.0 + depth as f32 * INDENT)
        .pr(8.0)
        .center_y()
        .radius(6.0)
        .fill(if selected { p.pressed } else { Color::TRANSPARENT })
        .hover(if selected { p.pressed } else { p.hover })
        .role("treeitem")
        .label(name.to_owned())
        .level(depth + 1)
        .focus_selected(selected)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(lead)
                .child(text(crate::one_line::one_line(name).into_owned()).font(font).color(if selected { p.text } else { p.muted })),
        )
        .child(el().grow(1.0))
}

/// A file's change letter at a row's end (`file-tree-v2-change`).
pub fn change_letter(p: &Pal, status: FileStatus) -> El {
    let (letter, color) = match status {
        FileStatus::Added => ("A", p.success),
        FileStatus::Deleted => ("D", p.danger),
        _ => ("M", p.info),
    };
    el().w(16.0).center().child(text(letter).font(CHANGE).color(color))
}

const CHANGE: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).features("'tnum' 1, 'lnum' 1");
