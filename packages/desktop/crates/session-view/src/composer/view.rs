use std::borrow::Cow;

use rune::{El, TextStyle, col, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::{
    COMPOSER_MAX_H, ComposerHost, RADIUS, SHELL_PROMPT, attachments, composer_fill, field_menu,
    ready, record_send_click, stop_from_click, stop_glyph_swap, stopping, submit_button,
    submit_ink,
};
use crate::palette::{Elevate as _, Pal};
use crate::user_parts::composer_pill_style;

/// The room a scroll bar takes from layout where a scroll box reserves it (`scrollbar.css`).
const SCROLLBAR: f32 = 8.0;

/// Single-line prompt editor height (`16 pt` top + `8 pt` bottom padding around one line).
fn editor_min_h(prompt_font: TextStyle) -> f32 {
    prompt_font.line_px() + 16.0 + 8.0
}

/// The prompt's name and the suggestion row it names, for a screen reader: built only while one
/// reads the window, so a keystroke without one makes nothing for them.
fn named_prompt<S: ComposerHost>(s: &S, prompt: El) -> El {
    if !s.assistive() {
        return prompt;
    }
    // Nothing highlighted names no row.
    prompt
        .label_static(opencode_i18n::t!("ui.promptInput.label"))
        .active_descendant(s.composer_active_option().unwrap_or_default())
}

/// `editor.tsx:313, 324`: the prompt takes the direction of its text (`dir="auto"`) and each of
/// its lines its own (`unicode-bidi: plaintext`); a shell command runs left to right.
fn prompt_dir(field: El, shell: bool) -> El {
    if shell {
        field.dir(rune::Direction::Ltr)
    } else {
        field.dir(rune::Direction::Auto).dir_by_paragraph()
    }
}

fn apply_card_surface<S: ComposerHost>(s: &S, p: &Pal, box_el: El, has_face: bool) -> El {
    if has_face && s.composer_face_bare() {
        return box_el;
    }
    let underlay = if s.composer_border_underlay() {
        box_el.box_shadow(Pal::ring_out(p.bg_base))
    } else {
        box_el
    };
    underlay.fill(composer_fill(p)).elevate(p.raised).clip_soft(0.0)
}

/// Renders only an active request dock (question or permission) without the prompt composer,
/// used on child/subagent sessions where no composer is shown
/// (`packages/app/src/session/composer/session-composer-region.tsx:66-98`).
pub fn request_dock<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    let face = s.composer_face(p)?;
    let box_el = col()
        .key("composer")
        .role("form")
        .w_full()
        .max_w(crate::style::dock_w())
        .corners([RADIUS; 4]);
    Some(apply_card_surface(s, p, box_el, true).children(face))
}

/// Renders the shared composer (`key("composer")`).
pub fn composer<S: ComposerHost>(s: &S, p: &Pal) -> El {
    composer_in(s, p, "")
}

/// Renders the shared composer, keyed `{scope}-composer` when `scope` isn't empty.
pub fn composer_in<S: ComposerHost>(s: &S, p: &Pal, scope: &str) -> El {
    let docked = s.composer_docked_actions() && scope.is_empty();
    let shell = s.composer_shell_mode();
    let prompt_font = if shell { SHELL_PROMPT } else { crate::style::bubble_font(p.dark) };
    let min_editor_h = editor_min_h(prompt_font);

    let ready = ready(s);
    let busy = s.composer_busy();
    let stop = stopping(s);
    let glyph = match (stop, shell) {
        (true, _) => icon(&ic::STOP, 16.0).key("stop-glyph"),
        (false, true) => icon(&ic::ARROW_UNDO_DOWN, 16.0).key("send-glyph"),
        (false, false) => icon(&ic::ARROW_UP, 16.0).key("send-glyph"),
    };
    // Send finishes a dictation and sends its words, so it stays live while one runs.
    let submit = (!docked).then(|| {
        let live = ready || stop || s.composer_dictating();
        let label = if stop {
            opencode_i18n::t!("ui.promptInput.stop")
        } else {
            opencode_i18n::t!("ui.promptInput.send")
        };
        let b = submit_button(p, live).label_static(label).child(
            glyph
                .color(submit_ink(p, composer_fill(p), live))
                .transition(stop_glyph_swap()),
        );
        // Official `<Tooltip placement="top" inactive={!stopping && disabled}>` and
        // `tabIndex={mode === "normal" ? undefined : -1}` (`editor.tsx:1546-1569`).
        if live {
            let b = if shell { b.tab_index(-1) } else { b };
            let surface = super::submit_id(s, scope);
            b.help(label).help_above().on_press(move |s: &mut S, tx: &mut rune::Tx| {
                if stop {
                    stop_from_click(s, surface, tx);
                } else {
                    if s.composer_shift_held() {
                        s.composer_send_in_place(tx);
                    } else {
                        s.composer_send(tx);
                    }
                    record_send_click(s, surface, tx);
                }
            })
        } else {
            b
        }
    });
    let key = if scope.is_empty() { Cow::Borrowed("composer") } else { Cow::Owned(format!("{scope}-composer")) };
    let face = s.composer_face(p);
    // Track pointer hover explicitly rather than `.hover_group()` so prompt keyboard focus does
    // not reveal the default effort button (`editor.css:87`).
    // A landmark F6 lands on (the prompt, or the request standing in its place).
    let box_el = col()
        .key(key)
        // Unnamed, as official's `<form>`: a name would cost the view an allocation each run,
        // and the prompt inside names it as F6 lands.
        .role("form")
        .w_full()
        .max_w(crate::style::dock_w())
        .min_h(if docked && shell { min_editor_h } else { min_editor_h + 44.0 })
        // `rounded-xl` (`editor.tsx:254`): the app's `--radius-xl` is 0.625rem (`theme.css:50`).
        .corners([RADIUS; 4])
        // Never call window-wide `tx.instant()` here: when a multi-line composer shrinks on
        // submit out from under a still pointer, `on_hover_change(false)` would wipe scroll
        // `Slack` and snap the in-flight `SLIDE` launch; `effort-slot` already sets `INSTANT`.
        .on_hover_change(|s: &mut S, inside, _: &mut rune::Tx| {
            s.composer_set_hovered(inside);
        });
    // A face with surfaces of its own keeps its shadows: no card under it and no clip over it.
    // Otherwise `--v2-elevation-raised` (`editor.tsx:248-251`): two drops, a 0.5 pt ring and
    // dark's lit top edge.
    let box_el = apply_card_surface(s, p, box_el, face.is_some());
    // Skip `matched_crop` composer flights under RTL (`matched_crop` anchors cropped children to
    // physical `rect_pt[0]`, which is the trailing left edge in RTL).
    let flight = (scope.is_empty() && opencode_i18n::direction() != opencode_i18n::Direction::Rtl)
        .then(|| s.composer_flight_key())
        .flatten();
    let flight_dest = s.composer_flight_destination();
    let box_el = match &flight {
        Some(f) => box_el
            .matched(f.clone())
            .matched_crop()
            .matched_in_place()
            .matched_motion(opencode_ui::roll::SLIDE),
        None => box_el,
    };
    let held = s.composer_held_height();
    let box_el = match held {
        Some(h) => box_el.h(h),
        None => box_el,
    };
    let edit = s.composer_edit();
    // Gate offscreen clip-fade mask layers off for 1-line non-overflowing prompts: a single
    // line sits cleanly inside `16 pt` top / `8 pt` bottom padding without reaching either
    // feathered edge. Enable while height is held for history previews or once the prompt
    // contains a newline or measures taller than a single line (`min_editor_h`).
    let multiline = edit.text.contains('\n')
        || (scope.is_empty()
            && !edit.text.is_empty()
            && rune::memo::layout_with("prompt", move |r| r[3] > min_editor_h + 0.5)
                .unwrap_or(false));
    let fade = held.is_some() || multiline;
    match face {
        Some(face) => box_el.children(face),
        None => {
            // Top-anchor `{f}/editor` at single-line `min_editor_h` inside `editor` on the draft
            // source so shrinking from tall multiline or attachment-bearing drafts starts from
            // `editor`'s actual top edge (below any attachment chips) with
            // `ph == n.local.h == min_editor_h` throughout the flight, avoiding `.matched_crop()`
            // vertical centering jumps on the placeholder and focused caret.
            let editor_anchor = flight.as_ref().filter(|_| !flight_dest).map(|f| {
                el().key("editor-flight-anchor")
                    .inert()
                    .a11y_hidden()
                    .pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .h(min_editor_h)
                    .matched(format!("{f}/editor"))
            });
            let editor = col()
                .key("editor")
                .transition(s.composer_face_transition())
                .w_full()
                .shrink()
                .grow(if held.is_some() { 1.0 } else { 0.0 })
                .children(editor_anchor)
                // `composer-scroll`: a plain `overflow-y: auto` box's bar (`editor.tsx:296-300`), in
                // the room `editor-pad` keeps for it. Drop the 180 pt cap while holding height for
                // history previews (`editor.tsx:297`).
                .child(
                    crate::scroller::scroller("editor-scroll")
                        .bar(crate::scroller::Bar::Styled(crate::scroller::native_bar(p)))
                        .build::<S>(
                            p,
                            {
                                // Skip GPU clip-fade mask layers on 1-line non-overflowing prompts
                                // where no text reaches the top 16 pt or bottom 8 pt padding.
                                let vp = col()
                                    .w_full()
                                    .shrink()
                                    .scroll_fade(rune::ScrollFade::feather(16.0).end_only())
                                    .scroll_margin(16.0);
                                let vp = if fade { vp.clip_fade_linear(0.0, 16.0, 0.0, 0.0) } else { vp };
                                if held.is_some() { vp.grow(1.0) } else { vp.max_h(COMPOSER_MAX_H) }
                            },
                            // The scroll box keeps its 8 pt scroll bar's room at its end
                            // (`scrollbar-gutter: stable`, `--scrollbar-size`), on the app's side.
                            {
                                let empty = s.composer_edit().text.is_empty();
                                let ghost = (!s.composer_edit().is_composing() && !shell)
                                    .then(|| s.composer_ghost_text())
                                    .flatten();
                                let ghost_color = |kind: &str| if kind == "status" { p.muted } else { p.faint };
                                // Rune paints a placeholder only over an empty field, so a filled prompt
                                // skips the localized `t!` + `String` on every keystroke.
                                let (placeholder_text, placeholder_color) = match ghost {
                                    Some((gt, kind)) if empty => (gt.to_owned(), ghost_color(kind)),
                                    _ if empty => (s.composer_placeholder(), p.faint),
                                    _ => (String::new(), p.faint),
                                };
                                let ghost_overlay = ghost.filter(|_| !empty).map(|(gt, kind)| {
                                    el().key("composer-ghost-text")
                                        .inert()
                                        .pin(None, None, Some(12.0), Some(4.0))
                                        .max_w(320.0)
                                        .px(4.0)
                                        .radius(4.0)
                                        .fill(composer_fill(p).alpha(0.92))
                                        .child(
                                            rune::text(gt)
                                                .font(TextStyle::new(12.0, 440.0).lh(18.0))
                                                .color(ghost_color(kind))
                                                .truncate(),
                                        )
                                });
                                // Feathers the bottom 8 pt padding when height is held or multiline
                                // text can scroll against the edge (skipped for 1-line prompts).
                                let clip = col().key("prompt-clip").w_full();
                                let clip = if fade { clip.clip_fade_linear(0.0, 0.0, 0.0, 8.0) } else { clip };
                                col()
                                    .key("editor-pad")
                                    .w_full()
                                    .pr(SCROLLBAR)
                                    .child(
                                        clip.child(
                                            named_prompt(
                                                s,
                                                prompt_dir(
                                                    crate::style::field(
                                                        s.composer_edit(),
                                                        prompt_font,
                                                    ),
                                                    shell,
                                                )
                                                .key("prompt"),
                                            )
                                            // `ps-4 pt-4 pb-2`, and 12 less the gutter at the end
                                            // (`editor.tsx:314`, `editor.css:29-34`), on the editor itself,
                                            // so they follow its own direction and cover the full hit box.
                                            .pl(16.0)
                                            .pr(12.0 - SCROLLBAR)
                                            .pt(16.0)
                                            .pb(8.0)
                                            .color(p.text)
                                            .w_full()
                                            .min_h(min_editor_h)
                                            // Official Desktop snaps composer line-wrap height in
                                            // 0 ms (`packages/app/src/composer/editor/editor.tsx`);
                                            // prompt submit flights still animate via `tx.animated()`.
                                            .placeholder(placeholder_text, placeholder_color)
                                            .caret(p.text, p.selection)
                                            .selection_style(p.field_selection)
                                            .spellcheck(s.composer_spellcheck() && !shell)
                                            .enter_key_hint(if opencode_ui::style::touch_controls() {
                                                rune::EnterKeyHint::Enter
                                            } else {
                                                rune::EnterKeyHint::Send
                                            })
                                            .on_edit(S::composer_edit_mut)
                                            .pill_style(composer_pill_style(
                                                p,
                                                s.composer_edit(),
                                                s.composer_attachments(),
                                                s.composer_path_attachments(),
                                            ))
                                            .on_pill_secondary(S::composer_on_pill_secondary)
                                            .field_menu(field_menu::build::<S>, field_menu::pick::<S>)
                                            .on_input_change(S::composer_on_change)
                                            .on_input_key(S::composer_on_key)
                                            .on_input_paste(attachments::paste::<S>)
                                            // Like the TUI and Desktop, blank Enter never interrupts
                                            // (`packages/app/src/composer/machine.ts:405`, `opencode#60977`);
                                            // only Stop, Escape and Ctrl+G do. Held Enter repeats are ignored
                                            // (`editor.tsx:390`).
                                            .on_submit(|s: &mut S, tx: &mut rune::Tx| {
                                                if !tx.key_repeat() {
                                                    s.composer_send(tx);
                                                }
                                            }),
                                        ),
                                    )
                                    .children(ghost_overlay)
                            },
                        ),
                );
            let editor = match flight.as_ref().filter(|_| flight_dest) {
                Some(f) => editor
                    .matched(format!("{f}/editor"))
                    .matched_crop()
                    .matched_in_place()
                    .matched_motion(opencode_ui::roll::SLIDE),
                None => editor,
            };
            box_el
                // Clicking empty space on the composer card (padding, gutter, toolbar spacer) puts
                // pointer focus in the prompt without a keyboard ring (`field-focus.tsx` `pointer()`),
                // instead of blurring it so typing enters via `type_to_compose` as a stray keyboard focus.
                .preserve_focus_on_press(true)
                .press_on_down()
                .on_press(|s: &mut S, tx: &mut rune::Tx| {
                    if !s.composer_edit().focused {
                        let end = s.composer_edit().text.len();
                        let e = s.composer_edit_mut();
                        e.set_selection(end, end);
                        e.focused = true;
                    }
                    tx.focus("prompt", false);
                })
                // Shell mode sends no attachments or secrets, so it shows none (`editor.tsx:345`).
                .children(if shell { None } else { s.composer_secret_editor(p) })
                // Keep a zero-height slot even when empty. Its clip opens on the same
                // layout spring that moves the editor below ComposerAttachments
                // (packages/app/src/composer/editor/editor.tsx), including on reversal.
                .child(
                    col().key("attachment-slot").w_full().clip_fade(0.0, 0.0, 0.0, 4.0)
                        .children(if shell { None } else { attachments::chips(s, p) }),
                )
                .child(editor)
                .children((!docked || !shell).then(|| {
                    let trailing_items = s.composer_toolbar_trailing(p, scope);
                    let slot = submit.map(|b| {
                        let s = el().key("submit-slot").size(28.0, 28.0).child(b);
                        match &flight {
                            Some(f) => s
                                .matched(format!("{f}/submit"))
                                .matched_in_place()
                                .matched_motion(opencode_ui::roll::SLIDE),
                            None => s,
                        }
                    });
                    let trailing = (!trailing_items.is_empty() || slot.is_some()).then(|| {
                        let cluster = row()
                            .key("toolbar-trailing")
                            .h(28.0)
                            .center_y()
                            .shrink()
                            .children(trailing_items)
                            .children(slot);
                        match &flight {
                            Some(f) => cluster
                                .matched(format!("{f}/trailing"))
                                .matched_crop()
                                .matched_in_place()
                                .matched_motion(opencode_ui::roll::SLIDE),
                            None => cluster,
                        }
                    });
                    let bar = row()
                        .key("toolbar")
                        .transition(s.composer_face_transition())
                        // `editor.tsx:424-462`: 44 tall, 8 in, the pickers 2 apart.
                        .h(44.0)
                        .px(8.0)
                        .gap(2.0)
                        .center_y()
                        .children(s.composer_toolbar_items(p, scope, busy && ready))
                        // Trailing controls (Exit shell, dictation mic, and Send/Stop) ride the
                        // composer's right edge together as one matched cluster; the button's own
                        // swaps land at once.
                        .children(trailing);
                    match &flight {
                        Some(f) => bar
                            .matched(format!("{f}/toolbar"))
                            .matched_crop()
                            .matched_in_place()
                            .matched_motion(opencode_ui::roll::SLIDE),
                        None => bar,
                    }
                }))
                .children(s.composer_below_toolbar(p))
        }
    }
}