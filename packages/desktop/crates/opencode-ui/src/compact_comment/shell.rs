//! Shared compact comment editor widgets: preview rule, growing input field, action button, and
//! `@` mention list.

use std::rc::Rc;

use rune::{Color, El, Icon, Spring, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{FieldEvent, Mention};
use crate::palette::{Elevate as _, Pal, kit};
use crate::toast::neutral_lift;
use crate::virtual_key::with_u64_key;
use crate::widgets::submit_button;

/// `line-comment-v2-mention-path`: 12/16.
const PATH: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// `quote-check.svg`, the compact action's tick.
pub static CHECK: Icon = Icon {
    name: "line-comment-check",
    view: 16.0,
    body: r#"<path d="M2.44444 8.22222L6 12.6667L13.5556 3.33333" stroke-linecap="square" stroke="currentColor"/>"#,
};

/// 2 pt `p.layer3` vertical quote/selector preview rule beside `body`.
pub fn preview_bar(p: &Pal, key: &'static str, body: El) -> El {
    row()
        .key(key)
        .w_full()
        .child(el().key("rule").w(2.0).h_full().fill(p.layer3))
        .child(body)
}

/// Shared compact comment text field styled for floating quote and browser comment editors.
#[allow(clippy::too_many_arguments)]
pub fn compact_input_field(
    draft: &TextEdit,
    style: TextStyle,
    key: &'static str,
    label: &'static str,
    placeholder: &'static str,
    min_h: f32,
    spellcheck: bool,
    p: &Pal,
) -> El {
    let subs = rune::spell::system_substitution_prefs();
    crate::style::field(draft, style)
        .key(key)
        .label_static(label)
        .color(p.text)
        .w_full()
        .min_h(min_h)
        .placeholder(placeholder, p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .spellcheck(spellcheck)
        .smart_period(subs.smart_period)
        .text_replacement(subs.text_replacement)
        // `dir="auto"` and `unicode-bidi: plaintext` (`line-comment.tsx`): each line in its own direction.
        .dir(rune::Direction::Auto)
        .dir_by_paragraph()
}

/// Growing scroller (`min_h..160 pt`) wrapping a compact comment text field (`line-comment.css:209-219`).
pub fn compact_field_scroller<H: 'static>(
    p: &Pal,
    key: &'static str,
    min_h: f32,
    stable_gutter: bool,
    field: El,
) -> El {
    let sc = crate::scroller::scroller(key);
    let sc = if stable_gutter {
        sc.stable_gutter()
    } else {
        sc
    };
    sc.build::<H>(p, col().w_full().min_h(min_h).max_h(160.0), field)
}

/// Configuration for [`compact_action_shell`] (20×20 check/arrow/loader button + 2-row tooltip).
pub struct CompactAction<'a> {
    pub key: &'static str,
    pub empty: bool,
    pub alternate: bool,
    pub sending: bool,
    pub available: bool,
    pub primary_label: &'a str,
    pub alt_label: &'a str,
    pub alt_keys: [String; 2],
}

/// The compact action (`line-comment-v2-submit`, a small `IconButton`): a tick in `ghost-muted`
/// over an empty draft or `neutral` over a written one; with Mod held, the send's arrow in the
/// `submit` look; a loader while the send settles. Its tooltip names the action and its keys.
pub fn compact_action_shell(p: &Pal, cfg: CompactAction<'_>) -> (El, bool) {
    compact_action_shell_send(p, cfg, false)
}

impl CompactAction<'_> {
    /// [`compact_action_shell`], where `primary_send` makes the plain action a send too: always
    /// the arrow in the `submit` look, off whenever `available` is, and one tooltip row when
    /// both actions read alike.
    ///
    /// A method, as `compact_comment` re-exports this module's free functions one by one.
    pub fn shell_send(self, p: &Pal, primary_send: bool) -> (El, bool) {
        compact_action_shell_send(p, self, primary_send)
    }
}

fn compact_action_shell_send(p: &Pal, cfg: CompactAction<'_>, primary_send: bool) -> (El, bool) {
    let label = if cfg.alternate {
        cfg.alt_label
    } else {
        cfg.primary_label
    };
    let sends = cfg.alternate || primary_send;
    let distinct = !primary_send || cfg.alt_label != cfg.primary_label;
    let glyph = if cfg.sending {
        crate::widgets::loader().size(16.0).color(p.q.submit_text).build(&kit(p))
    } else if sends {
        icon(&ic::ARROW_UP, 16.0).color(p.q.submit_text)
    } else {
        icon(&CHECK, 16.0).color(if cfg.empty { p.icon_muted } else { p.text })
    };
    let face = if sends || cfg.sending {
        submit_button(p, true)
            .key(cfg.key)
            .size(20.0, 20.0)
            .radius(4.0)
    } else {
        let base = el()
            .key(cfg.key)
            .role("button")
            .size(20.0, 20.0)
            .radius(4.0)
            .center()
            .hover(p.hover)
            .press(p.pressed);
        if cfg.empty {
            base
        } else {
            base.fill(if !crate::glass::is_active() && p.dark && p.theme == 0 {
                Color::WHITE.alpha(0.06)
            } else {
                p.q.neutral
            })
            .elevate(neutral_lift(p))
        }
    };
    let disabled = cfg.sending || (sends && !cfg.available);
    // While the tick shows, the send sits on a row of its own under it (`line-comment.tsx`).
    let tip = if !distinct {
        face.help(cfg.primary_label).help_keys(["⏎".to_owned()])
    } else if cfg.alternate {
        face.help(label).help_keys(cfg.alt_keys)
    } else {
        face.help(label)
            .help_keys(["⏎".to_owned()])
            .help_row(cfg.alt_label)
            .help_keys(cfg.alt_keys)
    };
    let b = tip
        .label(label)
        .help_above()
        .motion(Spring::NONE)
        .child(glyph);
    if disabled {
        (
            b.opacity(if cfg.sending { 1.0 } else { 0.5 })
                .focusable(false),
            false,
        )
    } else {
        (b, true)
    }
}

fn mention_row_shell(p: &Pal, i: usize, path: &str, active: bool) -> El {
    let (dir, name) = match path.strip_suffix('/') {
        Some(_) => (path, ""),
        None => path
            .rfind(['/', '\\'])
            .map_or(("", path), |at| (&path[..=at], &path[at + 1..])),
    };
    with_u64_key("mention-", i as u64, |k| row().key(k))
        .role("option")
        .label(path.to_owned())
        .w_full()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(4.0)
        .center_y()
        .fill(if active { p.layer3 } else { Color::TRANSPARENT })
        .child(icon(rune_theme_opencode::file_icons::file(path), 16.0).color(p.text))
        .child(
            row()
                .key("path")
                .shrink()
                .min_w(0.0)
                .center_y()
                .child(
                    text(dir.to_owned())
                        .font(PATH)
                        .color(p.muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .children(
                    (!name.is_empty()).then(|| text(name.to_owned()).font(PATH).color(p.text)),
                ),
        )
}

pub type FieldAct<H> = Rc<dyn Fn(&mut H, FieldEvent, &mut Tx)>;

/// `line-comment-v2-mention-list`: up to ten paths under the field (`line-comment.css:294-296`).
#[inline]
pub fn mention_rows<H: 'static>(p: &Pal, mention: &Mention, act: FieldAct<H>) -> Option<El> {
    mention_rows_inner(p, mention, &|item, i| {
        let (hover, pick) = (Rc::clone(&act), Rc::clone(&act));
        item.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| {
            tx.instant();
            hover(s, FieldEvent::Hovered(i), tx);
        })
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            pick(s, FieldEvent::Picked(i), tx);
        })
    })
}

#[inline(never)]
fn mention_rows_inner(
    p: &Pal,
    mention: &Mention,
    wire: &dyn Fn(El, usize) -> El,
) -> Option<El> {
    let items = mention.items();
    if items.is_empty() {
        return None;
    }
    let active = mention.active();
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, path)| wire(mention_row_shell(p, i, path, active == Some(path.as_str())), i));
    Some(
        crate::scroller::scroller("line-comment-mentions").build::<()>(
            p,
            col()
                .w_full()
                .mt(8.0)
                .padding(4.0)
                .max_h(180.0)
                .radius(6.0)
                .fill(p.layer2)
                .border(0.5, p.border_muted)
                .border_layout(),
            col().w_full().gap(4.0).children(rows),
        ),
    )
}
