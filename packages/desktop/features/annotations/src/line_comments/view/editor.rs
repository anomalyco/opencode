//! Shared draft input and the default and narrow line-comment editors.

use std::rc::Rc;

use opencode_ui::focus::{self, FocusExt};
use rune::{Color, El, KeyEvent, TextEdit, TextStyle, Tx, col, el, row, text};
use session_view::dock::{Variant, button};
use session_view::palette::{Elevate as _, Pal};

use crate::line_comments::machine::Draft;
#[cfg(target_arch = "wasm32")]
use crate::line_comments::HostCast;
use crate::line_comments::{LineCommentsHost, Spot, line_comment_config, line_comment_field};
use crate::quote::comment::{self as field, FieldEvent, FieldKey};

#[cfg(not(target_arch = "wasm32"))]
use super::{V1_LABEL, V2_TEXT, grip, hex, v1_face};
#[cfg(target_arch = "wasm32")]
use super::{V1_LABEL, V2_TEXT, grip_with, hex, v1_face};

/// The v2 field's height: four 16 pt lines (`rows={4}`, `packages/ui/src/data-display/line-comment/line-comment.tsx:311`).
const V2_FIELD_H: f32 = 4.0 * 16.0;

const V1_FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(19.5);
const V1_ACTION: TextStyle = TextStyle::new(13.0, 530.0).lh(24.0);
/// The v1 field's height: three 19.5 lines, 8 in and a 1 border each way (`rows={3}`).
const V1_FIELD_H: f32 = 3.0 * 19.5 + 2.0 * (8.0 + 1.0);

fn on_edit_draft<'a>(host: &'a mut dyn LineCommentsHost, spot: &Spot) -> &'a mut TextEdit {
    host.line_comments_mut().draft_text_mut(spot)
}

fn on_input_change(host: &mut dyn LineCommentsHost, spot: &Spot, tx: &mut Tx) {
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

fn field_input_shell(host: &dyn LineCommentsHost, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
    let subs = rune::spell::system_substitution_prefs();
    session_view::style::field(&draft.text, style)
        .key(spot.field_key())
        .label_static(opencode_i18n::t!("ui.lineComment.submit"))
        .color(p.text)
        .w_full()
        .placeholder(placeholder.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .spellcheck(host.spellcheck())
        .smart_period(subs.smart_period)
        .text_replacement(subs.text_replacement)
        // `dir="auto"` and `unicode-bidi: plaintext` (`line-comment.tsx`): each line in its own direction.
        .dir(rune::Direction::Auto)
        .dir_by_paragraph()
}

/// The field both layouts share: the draft bound to the mode at `spot`, its keys stepping the
/// field's machine, and `@` searching workspace files across all line-comment surfaces (including
/// wide Review diffs; omitting it in the old web preview was a bug, `#57526`).
#[cfg(not(target_arch = "wasm32"))]
fn field_input<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
    let (edit, change, key) = (spot.clone(), spot.clone(), spot.clone());
    field_input_shell(s, p, spot, draft, style, placeholder)
        .on_edit(move |s: &mut H| on_edit_draft(s, &edit))
        .on_input_change(move |s: &mut H, tx: &mut Tx| on_input_change(s, &change, tx))
        .on_input_key(move |s: &mut H, ev, tx| on_input_key(s, &key, ev, tx))
}

#[cfg(target_arch = "wasm32")]
pub(super) struct HostRef<'a, H: 'static> {
    pub(super) host: &'a H,
    pub(super) cast: HostCast<H>,
}

#[cfg(target_arch = "wasm32")]
fn field_input_with<H: 'static>(r: &HostRef<'_, H>, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
    let (edit, change, key, cast) = (spot.clone(), spot.clone(), spot.clone(), r.cast);
    field_input_shell((cast.as_ref)(r.host), p, spot, draft, style, placeholder)
        .on_edit(move |s: &mut H| on_edit_draft((cast.as_mut)(s), &edit))
        .on_input_change(move |s: &mut H, tx: &mut Tx| on_input_change((cast.as_mut)(s), &change, tx))
        .on_input_key(move |s: &mut H, ev, tx| on_input_key((cast.as_mut)(s), &key, ev, tx))
}

#[cfg(not(target_arch = "wasm32"))]
fn mention_list<H: LineCommentsHost + 'static>(p: &Pal, spot: &Spot, draft: &Draft) -> Option<El> {
    let spot = spot.clone();
    crate::quote::editor::mention_rows::<H>(
        p,
        &draft.field.mention,
        Rc::new(move |s: &mut H, e: FieldEvent, tx: &mut Tx| on_field_event(s, &spot, e, tx)),
    )
}

#[cfg(target_arch = "wasm32")]
fn mention_list_with<H: 'static>(cast: HostCast<H>, p: &Pal, spot: &Spot, draft: &Draft) -> Option<El> {
    let spot = spot.clone();
    crate::quote::editor::mention_rows::<H>(
        p,
        &draft.field.mention,
        Rc::new(move |s: &mut H, e: FieldEvent, tx: &mut Tx| on_field_event((cast.as_mut)(s), &spot, e, tx)),
    )
}

struct EditorInput<'a> {
    spot: &'a Spot,
    draft: &'a Draft,
    submit: &'a str,
    editing: Option<&'a str>,
}

trait EditorOps {
    fn field_input(&self, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El;
    fn scroll(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El;
    fn grip(&self, p: &Pal, spot: &Spot, height: f32) -> El;
    fn mention_list(&self, p: &Pal, spot: &Spot, draft: &Draft) -> Option<El>;
    fn wire_cancel(&self, el: El, spot: Spot) -> El;
    fn wire_submit_hover(&self, el: El, spot: Spot) -> El;
    fn wire_submit_press(&self, el: El, spot: Spot) -> El;
    fn swallow_press(&self, el: El) -> El;
}

const _: Option<&dyn EditorOps> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<H: LineCommentsHost + 'static> EditorOps for H {
    fn field_input(&self, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
        field_input::<H>(self, p, spot, draft, style, placeholder)
    }

    fn scroll(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller(key).build::<H>(p, viewport, content)
    }

    fn grip(&self, p: &Pal, spot: &Spot, height: f32) -> El {
        grip::<H>(p, spot, height)
    }

    fn mention_list(&self, p: &Pal, spot: &Spot, draft: &Draft) -> Option<El> {
        mention_list::<H>(p, spot, draft)
    }

    fn wire_cancel(&self, el: El, spot: Spot) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| on_cancel(s, &spot, tx))
    }

    fn wire_submit_hover(&self, el: El, spot: Spot) -> El {
        el.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
            if inside {
                on_submit_hover(s, &spot, tx);
            } else {
                tx.live_only();
            }
        })
    }

    fn wire_submit_press(&self, el: El, spot: Spot) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| on_submit(s, &spot, tx))
    }

    fn swallow_press(&self, el: El) -> El {
        el.on_background_press(|_: &mut H| {})
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> EditorOps for HostRef<'_, H> {
    fn field_input(&self, p: &Pal, spot: &Spot, draft: &Draft, style: TextStyle, placeholder: &str) -> El {
        field_input_with::<H>(self, p, spot, draft, style, placeholder)
    }

    fn scroll(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller(key).build::<H>(p, viewport, content)
    }

    fn grip(&self, p: &Pal, spot: &Spot, height: f32) -> El {
        grip_with::<H>(self.cast, p, spot, height)
    }

    fn mention_list(&self, p: &Pal, spot: &Spot, draft: &Draft) -> Option<El> {
        mention_list_with::<H>(self.cast, p, spot, draft)
    }

    fn wire_cancel(&self, el: El, spot: Spot) -> El {
        let cast = self.cast;
        el.on_press(move |s: &mut H, tx: &mut Tx| on_cancel((cast.as_mut)(s), &spot, tx))
    }

    fn wire_submit_hover(&self, el: El, spot: Spot) -> El {
        let cast = self.cast;
        el.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
            if inside {
                on_submit_hover((cast.as_mut)(s), &spot, tx);
            } else {
                tx.live_only();
            }
        })
    }

    fn wire_submit_press(&self, el: El, spot: Spot) -> El {
        let cast = self.cast;
        el.on_press(move |s: &mut H, tx: &mut Tx| on_submit((cast.as_mut)(s), &spot, tx))
    }

    fn swallow_press(&self, el: El) -> El {
        el.on_background_press(|_: &mut H| {})
    }
}

/// `button-v2` small: 24 tall, 9 in, 4 round.
fn small_button_shell(p: &Pal, key: &str, label: &str, variant: Variant, live: bool) -> El {
    button(p, key, label, variant, None, live).h(24.0).px(9.0).radius(4.0)
}

/// `LineCommentEditor`, default layout.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn editor_v2<H: LineCommentsHost + 'static>(s: &H, p: &Pal, spot: &Spot, draft: &Draft, submit: &str, editing: Option<&str>) -> El {
    editor_v2_inner(s, p, EditorInput { spot, draft, submit, editing }, s)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn editor_v2_with<H: 'static>(r: HostRef<'_, H>, p: &Pal, spot: &Spot, draft: &Draft, submit: &str, editing: Option<&str>) -> El {
    editor_v2_inner((r.cast.as_ref)(r.host), p, EditorInput { spot, draft, submit, editing }, &r)
}

#[inline(never)]
fn editor_v2_inner(s: &dyn LineCommentsHost, p: &Pal, input: EditorInput<'_>, ops: &dyn EditorOps) -> El {
    let EditorInput { spot, draft, submit, editing } = input;
    // Scrollable four-line textarea (`packages/ui/src/data-display/line-comment/line-comment.tsx:311`,
    // `line-comment.css:131-147`): clips and scrolls inside 64 pt so long drafts never cover the footer.
    let field = ops.field_input(p, spot, draft, V2_TEXT, opencode_i18n::t!("ui.lineComment.contextPlaceholder")).min_h(V2_FIELD_H);
    let input = ops.scroll("line-comment-v2-scroll", p, col().w_full().h(V2_FIELD_H), field);
    let can = !draft.text.text.trim().is_empty();
    let alt = draft.field.alternate;
    let can_send = s.can_send_comment();
    let delivery = delivery_label(s);
    let submit_label = if alt { delivery } else { submit };
    let submit_live = can && (!alt || can_send);
    let submit_shell = small_button_shell(p, "line-comment-submit", submit_label, Variant::Contrast, submit_live);
    let submit_btn = if submit_live { ops.wire_submit_press(submit_shell, spot.clone()) } else { submit_shell };
    let submit_btn = ops.wire_submit_hover(
        submit_btn
            .help(submit)
            .help_keys(["⏎".to_owned()])
            .help_row(delivery)
            .help_keys(mod_enter_keys())
            .help_above(),
        spot.clone(),
    );
    let cancel_btn = ops.wire_cancel(
        small_button_shell(p, "line-comment-cancel", opencode_i18n::t!("ui.lineComment.cancel"), Variant::Ghost, true),
        spot.clone(),
    );
    let actions = row()
        .key("actions")
        .gap(8.0)
        .center_y()
        .child(cancel_btn)
        .child(submit_btn);
    ops.swallow_press(
        col()
            .key(editing.map_or_else(|| "line-comment-draft".to_owned(), |id| format!("line-comment-edit-{id}")))
            .w_full()
            .max_w(400.0)
            .padding(12.0)
            .gap(12.0)
            .radius(6.0)
            .fill(p.layer1)
            .elevate(p.raised)
            .preserve_focus_on_press(true),
    )
    .child(col().key("line-comment-field-col").w_full().gap(8.0).child(input).children(ops.mention_list(p, spot, draft)))
    .child(row().key("footer").w_full().gap(4.0).center_y().child(el().grow(1.0)).child(actions))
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
        b.focus_default(p).hover(hover_fill).press(press_fill)
    } else {
        b.opacity(0.5).disabled(true).focusable(false)
    }
}

/// The inline `LineCommentEditor`: a bordered field on `surface-base`, ringed in the focus blue
/// while it has the keyboard, over "Commenting on line N", Cancel and the submit.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn editor_v1<H: LineCommentsHost + 'static>(
    s: &H,
    p: &Pal,
    spot: &Spot,
    draft: &Draft,
    lines: String,
    submit: &str,
    editing: Option<&str>,
) -> El {
    editor_v1_inner(s, p, EditorInput { spot, draft, submit, editing }, lines, s)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn editor_v1_with<H: 'static>(
    r: HostRef<'_, H>,
    p: &Pal,
    spot: &Spot,
    draft: &Draft,
    lines: String,
    submit: &str,
    editing: Option<&str>,
) -> El {
    editor_v1_inner((r.cast.as_ref)(r.host), p, EditorInput { spot, draft, submit, editing }, lines, &r)
}

#[inline(never)]
fn editor_v1_inner(
    s: &dyn LineCommentsHost,
    p: &Pal,
    input: EditorInput<'_>,
    lines: String,
    ops: &dyn EditorOps,
) -> El {
    let EditorInput { spot, draft, submit, editing } = input;
    let (face, ring) = v1_face(p);
    let focused = draft.text.focused;
    // `--surface-base` under a 1 px `--v2-border-border-base`.
    let field_bg = if p.dark { hex("#1c1c1c") } else { hex("#f8f8f8") };
    let border = if p.dark { Color::WHITE.alpha(0.1) } else { Color::BLACK.alpha(0.1) };
    let height = draft.height.unwrap_or(V1_FIELD_H);
    // Scrollable textarea inside `field-box` (`packages/session-ui/src/components/line-comment.tsx:287`,
    // `line-comment-styles.ts:154-166`): clips and scrolls within the resizable box above the actions row.
    let inner_h = (height - 16.0).max(0.0);
    let field = ops.field_input(p, spot, draft, V1_FIELD, opencode_i18n::t!("ui.lineComment.placeholder")).min_h(inner_h);
    let scroll = ops.scroll("line-comment-v1-scroll", p, col().w_full().grow(1.0).shrink().min_h(0.0), field);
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
        .child(ops.grip(p, spot, height));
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
    let cancel_btn = ops.wire_cancel(
        v1_action_shell(p, border, "line-comment-cancel", opencode_i18n::t!("ui.common.cancel"), false, true),
        spot.clone(),
    );
    let submit_shell = ops.wire_submit_hover(
        v1_action_shell(p, border, "line-comment-submit", submit_label, true, submit_live)
            .help(submit)
            .help_keys(["⏎".to_owned()])
            .help_row(delivery)
            .help_keys(mod_enter_keys())
            .help_above(),
        spot.clone(),
    );
    let submit_btn = if submit_live {
        ops.wire_submit_press(submit_shell, spot.clone())
    } else {
        submit_shell
    };
    let label = format!("{}{}{}", opencode_i18n::t!("ui.lineComment.editorLabel.prefix"), lines, opencode_i18n::t!("ui.lineComment.editorLabel.suffix"));
    ops.swallow_press(
        col()
            .key(editing.map_or_else(|| "line-comment-draft".to_owned(), |id| format!("line-comment-edit-{id}")))
            .w_full()
            .padding(8.0)
            .radius(14.0)
            .fill(face)
            .box_shadow(Pal::ring_out(ring))
            .preserve_focus_on_press(true),
    )
        .child(
            col()
                .key("editor")
                .w_full()
                .gap(8.0)
                .child(input)
                .children(ops.mention_list(p, spot, draft))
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
