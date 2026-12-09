//! A line's comment boxes, as Desktop draws them.
//!
//! Files and the wide Changes preview use `LineCommentEditor`'s default layout and the
//! `LineComment` display card (`ui/src/data-display/line-comment/line-comment.tsx`,
//! `line-comment.css`), one under another up to 400 wide: `layer-01` on `--v2-elevation-raised`,
//! 6 round, 12 in. The editor is a four-line field (13 at 440 on 16) over Cancel (ghost) and
//! Comment, or Save for an edit (contrast); the card is the comment with a `...` menu (Edit,
//! Delete), and a click on it opens its edit.
//!
//! The narrow Changes list uses the older inline ones (`session-ui/src/components/line-comment.tsx`,
//! `line-comment-styles.ts`): the card says which lines it's on, and the editor is a bordered
//! three-line field over "Commenting on line N" and its two actions.
//!
//! The field is the composer quote editor's (`quote::comment`'s `Field` machine, its keys and
//! `@` list): Return comments (nothing when empty), Shift+Return breaks the line, Escape cancels.

use std::rc::Rc;

use opencode_ui::focus::{self, FocusExt};
use opencode_ui::popup::{Item, Menu, PopupHost, menu_button as ui_menu_button, open as ui_popup_open};
use rune::{Color, Cursor, Drag, El, Icon, KeyEvent, Phase, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use session_view::dock::{Variant, button};
use session_view::palette::{Elevate as _, Pal};
use session_view::style::INSTANT;

use super::machine::{Draft, Event, GripEvent};
use super::{CommentMenuPick, LineComment, LineCommentsHost, Range, Spot, Surface, line_comment, line_comment_config, line_comment_field};
use crate::quote::comment::{self as field, FieldEvent, FieldKey};

/// `line-comment-v2-textarea` and `-text`: 13 at 440 on `--line-height-compact`.
const V2_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
/// The v2 field's height: four 16 pt lines (`rows={4}`, `packages/ui/src/data-display/line-comment/line-comment.tsx:311`).
const V2_FIELD_H: f32 = 4.0 * 16.0;
/// `line-comment-text` (v1): `--font-size-base` on `--line-height-x-large`.
const V1_TEXT: TextStyle = TextStyle::new(14.0, 440.0).lh(25.2);
/// `line-comment-label`, `-editor-label`, `-action` and `-textarea` (v1): 13 on 19.5.
const V1_LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(19.5);
const V1_FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(19.5);
const V1_ACTION: TextStyle = TextStyle::new(13.0, 530.0).lh(24.0);
/// The v1 field's height: three 19.5 lines, 8 in and a 1 border each way (`rows={3}`).
const V1_FIELD_H: f32 = 3.0 * 19.5 + 2.0 * (8.0 + 1.0);

/// Chromium's textarea resizer corner (`ScrollableAreaPainter::DrawPlatformResizerImage`), inside
/// the border.
const GRIP: f32 = 15.0;
/// The shortest a dragged field gets: its padding, border and the corner.
const GRIP_MIN: f32 = 2.0 * (8.0 + 1.0) + GRIP;
/// The resizer's two diagonals as Chromium draws them, by offset from the inner bottom-right
/// pixel: its 60% black pixels, then its 60% white ones over them. Sampled from official's light
/// and dark narrow editors, whose aliased lines fall on different pixels.
const GRIP_LIGHT_B: &[(i8, i8)] = &[
    (-1, -7), (-2, -6), (-1, -6), (-3, -5), (-2, -5), (-4, -4), (-3, -4), (-5, -3), (-4, -3), (-1, -3),
    (-6, -2), (-5, -2), (-2, -2), (-1, -2), (-7, -1), (-6, -1), (-3, -1), (-2, -1), (-7, 0), (-3, 0),
];
const GRIP_LIGHT_W: &[(i8, i8)] = &[
    (-2, -5), (-1, -5), (-3, -4), (-2, -4), (-4, -3), (-3, -3), (-5, -2), (-4, -2), (-6, -1), (-5, -1), (-2, -1), (-1, -1),
];
const GRIP_DARK_B: &[(i8, i8)] = &[
    (-2, -6), (-1, -6), (-3, -5), (-2, -5), (-4, -4), (-3, -4), (-5, -3), (-4, -3), (-6, -2), (-5, -2),
    (-7, -1), (-6, -1), (-7, 0), (-2, -2), (-1, -2), (-3, -1), (-2, -1), (-3, 0),
];
const GRIP_DARK_W: &[(i8, i8)] = &[(-1, -5), (-2, -4), (-3, -3), (-4, -2), (-5, -1), (-6, 0), (-1, -1), (-2, 0)];

/// `LineCommentOverflowIcon`.
static OVERFLOW: Icon = Icon {
    name: "line-comment-overflow",
    view: 16.0,
    body: r#"<path d="M2.5 7.5H3.5V8.5H2.5V7.5Z" stroke="currentColor"/><path d="M7.5 7.5H8.5V8.5H7.5V7.5Z" stroke="currentColor"/><path d="M12.5 7.5H13.5V8.5H12.5V7.5Z" stroke="currentColor"/>"#,
};



/// Standard [`LineCommentsHost::wrap_comment_menu_button`] implementation for hosts that also
/// implement [`PopupHost`].
pub fn popup_menu_button<H: LineCommentsHost + PopupHost + 'static>(
    trigger: El,
    anchor: String,
    menu: Menu,
    on_pick: CommentMenuPick,
) -> El {
    let open_anchor = anchor.clone();
    ui_menu_button(trigger, anchor, move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        let on_pick = Rc::clone(&on_pick);
        ui_popup_open(s, menu.clone(), open_anchor.clone(), tx, move |s: &mut H, picked, tx| {
            on_pick(s, picked, tx);
        });
    })
}

/// The boxes under line `line` on `side` of `spot`'s file: its saved comments in the order they
/// were written (one being edited as its editor), then the new comment's editor.
pub fn annotations<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, side: rune_kit::diff::Side, line: u32) -> Vec<El> {
    let Some(session) = s.line_comments().session(&spot.session) else {
        return draft_box::<H>(s, p, spot, side, line).into_iter().collect();
    };
    let mode = session.mode(spot.surface, &spot.path);
    let narrow = spot.surface == Surface::Narrow;
    let mut out: Vec<El> = session
        .on_file(&spot.path)
        .filter(|c| c.selection.anchor_side() == side && c.selection.anchor_line() == line)
        .map(|c| match mode.editing(&c.id) {
            Some(draft) if narrow => editor_v1::<H>(s, p, spot, draft, c.selection.label(), opencode_i18n::t!("common.save"), Some(&c.id)),
            Some(draft) => editor_v2::<H>(s, p, spot, draft, opencode_i18n::t!("common.save"), Some(&c.id)),
            None if narrow => card_v1::<H>(s, p, spot, c),
            None => card_v2::<H>(s, p, spot, c),
        })
        .collect();
    out.extend(draft_box::<H>(s, p, spot, side, line));
    out
}

fn draft_box<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, side: rune_kit::diff::Side, line: u32) -> Option<El> {
    let mode = s.line_comments().mode(spot);
    let range = mode.draft_range().filter(|r| r.anchor_side() == side && r.anchor_line() == line)?;
    let draft = mode.draft()?;
    Some(if spot.surface == Surface::Narrow {
        editor_v1::<H>(s, p, spot, draft, range.label(), opencode_i18n::t!("ui.lineComment.submit"), None)
    } else {
        editor_v2::<H>(s, p, spot, draft, opencode_i18n::t!("ui.lineComment.submit"), None)
    })
}

fn on_edit_draft<'a>(host: &'a mut dyn LineCommentsHost, spot: &Spot) -> &'a mut TextEdit {
    host.line_comments_mut().draft_text_mut(spot)
}

fn on_input_change(host: &mut dyn LineCommentsHost, spot: &Spot, mention: bool, tx: &mut Tx) {
    if !mention {
        return;
    }
    let token = host.line_comments().mode(spot).draft().and_then(|d| field::token(&d.text));
    let now = tx.clock();
    line_comment_field(host, spot, FieldEvent::Synced { token, now }, tx);
}

fn on_input_key(host: &mut dyn LineCommentsHost, spot: &Spot, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let k = crate::quote::editor::key_of(ev, tx);
    if k == FieldKey::Other {
        return false;
    }
    let config = line_comment_config(host, spot);
    line_comment_field(host, spot, FieldEvent::Key { key: k, config }, tx)
}

fn on_field_event(host: &mut dyn LineCommentsHost, spot: &Spot, event: FieldEvent, tx: &mut Tx) {
    line_comment_field(host, spot, event, tx);
}

fn on_cancel(host: &mut dyn LineCommentsHost, spot: &Spot, tx: &mut Tx) {
    line_comment_field(host, spot, FieldEvent::CancelRequested, tx);
}

fn is_mod_only(mods: rune::Mods) -> bool {
    (mods.ctrl || mods.cmd) && !mods.alt && !mods.shift
}

fn delivery_label(host: &dyn LineCommentsHost) -> &'static str {
    match (host.quote_session_busy(), host.quote_follow_up()) {
        (false, _) => opencode_i18n::t!("rune.browser.comment.send"),
        (true, crate::quote::FollowUp::Steer) => opencode_i18n::t!("rune.browser.comment.steer"),
        (true, crate::quote::FollowUp::Queue) => opencode_i18n::t!("rune.browser.comment.queue"),
    }
}

fn mod_enter_keys() -> [String; 2] {
    let mod_key = if cfg!(target_os = "macos") { "⌘".to_owned() } else { opencode_i18n::t!("common.key.ctrl").to_owned() };
    [mod_key, "⏎".to_owned()]
}

fn on_submit(host: &mut dyn LineCommentsHost, spot: &Spot, tx: &mut Tx) {
    let config = line_comment_config(host, spot);
    let modified = is_mod_only(tx.mods());
    line_comment_field(host, spot, FieldEvent::Clicked { modified, config }, tx);
}

fn on_submit_hover(host: &mut dyn LineCommentsHost, spot: &Spot, tx: &mut Tx) {
    let config = line_comment_config(host, spot);
    let held = is_mod_only(tx.mods());
    if host.line_comments().mode(spot).draft().is_some_and(|d| d.field.alternate != held) {
        line_comment_field(host, spot, FieldEvent::Modifier { held, config }, tx);
        tx.instant();
    } else {
        tx.live_only();
    }
}

fn on_card_hover(host: &mut dyn LineCommentsHost, spot: &Spot, range: Range, inside: bool, tx: &mut Tx) {
    if inside {
        line_comment(host, spot, Event::CommentHovered(range), tx);
    } else {
        tx.live_only();
    }
}

fn on_card_press(host: &mut dyn LineCommentsHost, spot: &Spot, event: Event, tx: &mut Tx) {
    line_comment(host, spot, event, tx);
}

fn on_menu_pick(host: &mut dyn LineCommentsHost, spot: &Spot, id: &str, range: Range, saved: &str, picked: Option<&str>, tx: &mut Tx) {
    match picked {
        Some("edit") => line_comment(host, spot, Event::EditOpened { id: id.to_owned(), range, text: saved.to_owned() }, tx),
        Some("delete") => line_comment(host, spot, Event::CommentDeleted { id: id.to_owned() }, tx),
        _ => {}
    }
}

fn on_grip_drag(host: &mut dyn LineCommentsHost, spot: &Spot, height: f32, d: &Drag, tx: &mut Tx) {
    tx.instant();
    let event = match d.phase {
        Phase::Down => GripEvent::Down { height },
        Phase::Move => GripEvent::Move { dy: d.dy / host.zoom() },
        Phase::Up => GripEvent::Up,
    };
    if let Some(draft) = host.line_comments_mut().draft_mut(spot) {
        draft.grip(event, GRIP_MIN);
    }
}

fn field_input_shell(host: &dyn LineCommentsHost, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
    session_view::style::field(&draft.text, style)
        .key(spot.field_key())
        .label_static(opencode_i18n::t!("ui.lineComment.submit"))
        .color(p.text)
        .w_full()
        .placeholder(placeholder.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .spellcheck(host.spellcheck())
        // `dir="auto"` and `unicode-bidi: plaintext` (`line-comment.tsx`): each line in its own direction.
        .dir(rune::Direction::Auto)
        .dir_by_paragraph()
}

/// The field both layouts share: the draft bound to the mode at `spot`, its keys stepping the
/// field's machine, and `@` searching files where the view offers it (Files and the narrow list;
/// the wide preview doesn't).
fn field_input<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
    let mention = spot.surface != Surface::Review;
    let (edit, change, key) = (spot.clone(), spot.clone(), spot.clone());
    field_input_shell(s, p, spot, draft, style, placeholder)
        .on_edit(move |s: &mut H| on_edit_draft(s, &edit))
        .on_input_change(move |s: &mut H, tx: &mut Tx| on_input_change(s, &change, mention, tx))
        .on_input_key(move |s: &mut H, ev, tx| on_input_key(s, &key, ev, tx))
}

fn mention_list<H: LineCommentsHost + 'static>(p: &Pal, spot: &Spot, draft: &Draft) -> Option<El> {
    let spot = spot.clone();
    crate::quote::editor::mention_rows::<H>(
        p,
        &draft.field.mention,
        Rc::new(move |s: &mut H, e: FieldEvent, tx: &mut Tx| on_field_event(s, &spot, e, tx)),
    )
}

/// `button-v2` small: 24 tall, 9 in, 4 round.
fn small_button<H: 'static>(p: &Pal, key: &str, label: &str, variant: Variant, live: bool, press: impl Fn(&mut H, &mut Tx) + 'static) -> El {
    let b = button(p, key, label, variant, None, live).h(24.0).px(9.0).radius(4.0);
    if live { b.on_press(press) } else { b }
}

/// `LineCommentEditor`, default layout.
fn editor_v2<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, draft: &Draft, submit: &str, editing: Option<&str>) -> El {
    // Scrollable four-line textarea (`packages/ui/src/data-display/line-comment/line-comment.tsx:311`,
    // `line-comment.css:131-147`): clips and scrolls inside 64 pt so long drafts never cover the footer.
    let field = field_input::<H>(s, p, spot, draft, V2_TEXT, opencode_i18n::t!("ui.lineComment.contextPlaceholder")).min_h(V2_FIELD_H);
    let input = session_view::scroller::scroller("line-comment-v2-scroll").build::<H>(p, col().w_full().h(V2_FIELD_H), field);
    let can = !draft.text.text.trim().is_empty();
    let alt = draft.field.alternate;
    let can_send = s.can_send_comment();
    let delivery = delivery_label(s);
    let submit_label = if alt { delivery } else { submit };
    let submit_live = can && (!alt || can_send);
    let (cancel, send, hover) = (spot.clone(), spot.clone(), spot.clone());
    let submit_btn = small_button::<H>(p, "line-comment-submit", submit_label, Variant::Contrast, submit_live, move |s, tx| {
        on_submit(s, &send, tx);
    })
    .help(submit)
    .help_keys(["⏎".to_owned()])
    .help_row(delivery)
    .help_keys(mod_enter_keys())
    .help_above()
    .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
        if inside {
            on_submit_hover(s, &hover, tx);
        } else {
            tx.live_only();
        }
    });
    let actions = row()
        .key("actions")
        .gap(8.0)
        .center_y()
        .child(small_button::<H>(p, "line-comment-cancel", opencode_i18n::t!("ui.lineComment.cancel"), Variant::Ghost, true, move |s, tx| {
            on_cancel(s, &cancel, tx);
        }))
        .child(submit_btn);
    col()
        .key(editing.map_or_else(|| "line-comment-draft".to_owned(), |id| format!("line-comment-edit-{id}")))
        .w_full()
        .max_w(400.0)
        .padding(12.0)
        .gap(12.0)
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.raised)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut H| {})
        .child(col().key("line-comment-field-col").w_full().gap(8.0).child(input).children(mention_list::<H>(p, spot, draft)))
        .child(row().key("footer").w_full().gap(4.0).center_y().child(el().grow(1.0)).child(actions))
}

fn card_v2_shell(host: &dyn LineCommentsHost, p: &Pal, spot: &Spot, c: &LineComment) -> El {
    let tools = col().key("tools").h(25.33).child(menu_button(host, p, spot, c, false));
    row()
        .key(format!("line-comment-{}", c.id))
        .role("button")
        .label(c.comment.clone())
        .w_full()
        .max_w(400.0)
        .padding(12.0)
        .gap(8.0)
        .items_start()
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.raised)
        .focus_default(p)
        .hover(p.hover)
        .hover_motion(INSTANT, INSTANT)
        .child(
            col()
                .key("column")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(8.0)
                .child(text(c.comment.clone()).key("text").font(V2_TEXT).color(p.text).w_full().wrap_anywhere()),
        )
        .child(tools)
}

/// `LineComment`, display: the comment, and its `...` menu; a click anywhere on it opens its
/// edit, and the pointer over it lights its lines (`comment.hovered`).
fn card_v2<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, c: &LineComment) -> El {
    let (open, hover) = (spot.clone(), spot.clone());
    let range = c.selection;
    let edit_click = Event::EditOpened { id: c.id.clone(), range, text: c.comment.clone() };
    card_v2_shell(s, p, spot, c)
        .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_card_hover(s, &hover, range, inside, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| on_card_press(s, &open, edit_click.clone(), tx))
}

/// The card's `...`: Edit and Delete (`FileCommentMenu`, `ReviewCommentMenu`).
fn menu_button(host: &dyn LineCommentsHost, p: &Pal, spot: &Spot, c: &LineComment, v1: bool) -> El {
    let anchor = format!("line-comment-menu-{}", c.id);
    let (spot, id, range, saved) = (spot.clone(), c.id.clone(), c.selection, c.comment.clone());
    let label = opencode_i18n::t!("common.moreOptions");
    let b = if v1 {
        // A ghost small IconButton whose glyph `[data-slot=icon-svg] { color: var(--white) }`
        // whitens (`line-comment-styles.ts:39-41`).
        // `ReviewCommentMenu` switched from `dot-grid` to `outline-dots` (`packages/session-ui/src/components/session-review.tsx:145`, `opencode#67967`).
        el().key(anchor.clone()).size(24.0, 24.0).radius(6.0).center().child(icon(&rune_theme_opencode::icons::OUTLINE_DOTS, 16.0).color(Color::WHITE))
    } else {
        el().key(anchor.clone()).size(20.0, 20.0).padding(2.0).radius(4.0).center().child(icon(&OVERFLOW, 16.0).color(p.icon_muted))
    };
    let trigger = b
        .role("button")
        .label(label)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT);
    // `menu-v2` at its 160 floor, its end under the trigger's.
    let menu = Menu::new(label)
        .min_width(160.0)
        .align(rune::Align::End)
        .item(Item::new("edit", opencode_i18n::t!("common.edit")))
        .item(Item::new("delete", opencode_i18n::t!("common.delete")));
    let on_pick: CommentMenuPick = Rc::new(move |host, picked, tx| {
        on_menu_pick(host, &spot, &id, range, &saved, picked, tx);
    });
    host.wrap_comment_menu_button(trigger, anchor, menu, on_pick)
}

/// `--surface-raised-stronger-non-alpha` and `--border-weak-base`, the inline boxes' face and
/// their 0.5 ring (`--shadow-xxs-border`).
fn v1_face(p: &Pal) -> (Color, Color) {
    if p.dark { (hex("#191919"), hex("#282828")) } else { (Color::WHITE, hex("#dbdbdb")) }
}

fn card_v1_shell(host: &dyn LineCommentsHost, p: &Pal, spot: &Spot, c: &LineComment) -> El {
    let (face, ring) = v1_face(p);
    let label = format!(
        "{}{}{}",
        opencode_i18n::t!("ui.lineComment.label.prefix"),
        c.selection.label(),
        opencode_i18n::t!("ui.lineComment.label.suffix"),
    );
    col()
        .key(format!("line-comment-{}", c.id))
        .role("button")
        .label(c.comment.clone())
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(8.0)
        .fill(face)
        .box_shadow(Pal::ring_out(ring))
        .focus_default(p)
        .hover(p.hover)
        .hover_motion(INSTANT, INSTANT)
        .child(
            row()
                .key("head")
                .w_full()
                .gap(8.0)
                .items_start()
                .child(text(c.comment.clone()).key("text").font(V1_TEXT).color(p.text).grow(1.0).shrink().min_w(0.0).wrap_anywhere())
                .child(col().key("tools").h(27.33).child(menu_button(host, p, spot, c, true))),
        )
        .child(text(label).key("label").font(V1_LABEL).color(p.faint).w_full().wrap_anywhere())
}

/// The inline `LineComment`: the comment, its menu, and "Comment on line N"; a click opens it
/// (`comment.toggled`), the pointer over it lights its lines.
fn card_v1<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, c: &LineComment) -> El {
    let (toggle, hover) = (spot.clone(), spot.clone());
    let (id, range) = (c.id.clone(), c.selection);
    card_v1_shell(s, p, spot, c)
        .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_card_hover(s, &hover, range, inside, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| on_card_press(s, &toggle, Event::CommentToggled { id: id.clone(), range }, tx))
}

fn v1_action_shell(p: &Pal, border: Color, key: &str, label: &str, primary: bool, live: bool) -> El {
    let (fill, fg, edge) = if primary { (p.contrast, p.q.contrast_text, p.contrast) } else { (Color::TRANSPARENT, p.text, border) };
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(28.0)
        .px(10.0)
        .center_y()
        .radius(6.0)
        .fill(fill)
        .box_shadow(Pal::ring_in(edge))
        .child(text(label.to_owned()).font(V1_ACTION).color(fg));
    if live {
        let (hover_fill, press_fill) = if primary {
            (p.v2.contrast_hover, p.v2.contrast_pressed)
        } else {
            (p.hover, p.pressed)
        };
        b.focus_default(p).hover(hover_fill).press(press_fill).hover_motion(INSTANT, INSTANT)
    } else {
        b.opacity(0.5).disabled(true).focusable(false)
    }
}

/// The inline `LineCommentEditor`: a bordered field on `surface-base`, ringed in the focus blue
/// while it has the keyboard, over "Commenting on line N", Cancel and the submit.
fn editor_v1<H: LineCommentsHost + 'static>(
    s: &H,
    p: &Pal,
    spot: &Spot,
    draft: &Draft,
    lines: String,
    submit: &str,
    editing: Option<&str>,
) -> El {
    let (face, ring) = v1_face(p);
    let focused = draft.text.focused;
    // `--surface-base` under a 1 px `--v2-border-border-base`.
    let field_bg = if p.dark { hex("#1c1c1c") } else { hex("#f8f8f8") };
    let border = if p.dark { Color::WHITE.alpha(0.1) } else { Color::BLACK.alpha(0.1) };
    let height = draft.height.unwrap_or(V1_FIELD_H);
    // Scrollable textarea inside `field-box` (`packages/session-ui/src/components/line-comment.tsx:287`,
    // `line-comment-styles.ts:154-166`): clips and scrolls within the resizable box above the actions row.
    let inner_h = (height - 16.0).max(0.0);
    let field = field_input::<H>(s, p, spot, draft, V1_FIELD, opencode_i18n::t!("ui.lineComment.placeholder")).min_h(inner_h);
    let scroll = session_view::scroller::scroller("line-comment-v1-scroll")
        .build::<H>(p, col().w_full().grow(1.0).shrink().min_h(0.0), field);
    let mut input = col()
        .key("field-box")
        .w_full()
        .h(height)
        .padding(8.0)
        .radius(6.0)
        .fill(field_bg)
        // Focused, the border turns `focus::color(p)` with a forced-color-aware outer focus ring.
        .box_shadow(rune::Shadow { spread: 1.0, color: if focused { focus::color(p) } else { border }, inset: true, ..rune::Shadow::default() })
        .child(scroll)
        .child(grip::<H>(p, spot, height));
    if focused {
        input = match opencode_ui::palette::kit(p).forced {
            Some(highlight) => input.outline(focus::WIDTH, focus::OFFSET, highlight),
            None => input.box_shadow(Pal::ring_out(focus::color(p))),
        };
    }
    let can = !draft.text.text.trim().is_empty();
    let alt = draft.field.alternate;
    let can_send = s.can_send_comment();
    let delivery = delivery_label(s);
    let submit_label = if alt { delivery } else { submit };
    let submit_live = can && (!alt || can_send);
    let (cancel, send, hover) = (spot.clone(), spot.clone(), spot.clone());
    let cancel_btn = v1_action_shell(p, border, "line-comment-cancel", opencode_i18n::t!("ui.common.cancel"), false, true)
        .on_press(move |s: &mut H, tx: &mut Tx| on_cancel(s, &cancel, tx));
    let submit_shell = v1_action_shell(p, border, "line-comment-submit", submit_label, true, submit_live)
        .help(submit)
        .help_keys(["⏎".to_owned()])
        .help_row(delivery)
        .help_keys(mod_enter_keys())
        .help_above()
        .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
            if inside {
                on_submit_hover(s, &hover, tx);
            } else {
                tx.live_only();
            }
        });
    let submit_btn = if submit_live {
        submit_shell.on_press(move |s: &mut H, tx: &mut Tx| on_submit(s, &send, tx))
    } else {
        submit_shell
    };
    let label = format!("{}{}{}", opencode_i18n::t!("ui.lineComment.editorLabel.prefix"), lines, opencode_i18n::t!("ui.lineComment.editorLabel.suffix"));
    col()
        .key(editing.map_or_else(|| "line-comment-draft".to_owned(), |id| format!("line-comment-edit-{id}")))
        .w_full()
        .padding(8.0)
        .radius(14.0)
        .fill(face)
        .box_shadow(Pal::ring_out(ring))
        .preserve_focus_on_press(true)
        .on_press(|_: &mut H| {})
        .child(
            col()
                .key("editor")
                .w_full()
                .gap(8.0)
                .child(input)
                .children(mention_list::<H>(p, spot, draft))
                .child(
                    row()
                        .key("actions")
                        .w_full()
                        .h(28.0)
                        .pl(8.0)
                        .gap(8.0)
                        .center_y()
                        .child(text(label).key("label").font(V1_LABEL).color(p.faint).grow(1.0).shrink().min_w(0.0).truncate())
                        .child(cancel_btn)
                        .child(submit_btn),
                ),
        )
}

fn grip_shell(p: &Pal) -> El {
    let (black, white) = if p.dark { (GRIP_DARK_B, GRIP_DARK_W) } else { (GRIP_LIGHT_B, GRIP_LIGHT_W) };
    let px = |&(dx, dy): &(i8, i8), c: Color| el().absolute(GRIP - 1.0 + f32::from(dx), GRIP - 1.0 + f32::from(dy)).size(1.0, 1.0).fill(c);
    el().key("grip")
        .pin(None, None, Some(1.0), Some(1.0))
        .size(GRIP, GRIP)
        .cursor(Cursor::ResizeRow)
        .children(black.iter().map(|o| px(o, Color::BLACK.alpha(0.6))))
        .children(white.iter().map(|o| px(o, Color::WHITE.alpha(0.6))))
}

/// The v1 field's `resize: vertical` grip in its bottom-right corner: a drag there sets the
/// field's height.
fn grip<H: LineCommentsHost + 'static>(p: &Pal, spot: &Spot, height: f32) -> El {
    let spot = spot.clone();
    grip_shell(p).on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_grip_drag(s, &spot, height, d, tx))
}

fn hex(s: &str) -> Color {
    rune::color::hex(s).unwrap_or(Color::BLACK)
}
