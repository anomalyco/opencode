use std::borrow::Cow;

use rune::{Color, El, TextEdit, TextStyle, Transition, col, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::{
    COMPOSER_MAX_H, ComposerHost, GoalPhase, RADIUS, SHELL_PROMPT, attachments, composer_fill, field_menu,
    ready, record_send_click, stop_from_click, stop_glyph_swap, stopping, submit_button,
    submit_ink, submit_surface,
};
use crate::palette::{Elevate as _, Pal};
use crate::user_parts::composer_pill_style;

fn prompt_enter_key_hint() -> rune::EnterKeyHint {
    if opencode_ui::style::touch_controls() {
        return rune::EnterKeyHint::Enter;
    }
    let enter = rune::KeyEvent { key: rune::Key::Enter, mods: rune::Mods::default() };
    let submits = opencode_ui::keymap::Bind::PROMPT
        .into_iter()
        .any(|b| b != opencode_ui::keymap::Bind::Newline && b.keybind().matches(&enter));
    if submits { rune::EnterKeyHint::Send } else { rune::EnterKeyHint::Enter }
}

/// The room a scroll bar takes from layout where a scroll box reserves it (`scrollbar.css`).
const SCROLLBAR: f32 = 8.0;

/// Single-line prompt editor height (`16 pt` top + `8 pt` bottom padding around one line).
fn editor_min_h(prompt_font: TextStyle) -> f32 {
    prompt_font.line_px() + 16.0 + 8.0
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

#[inline(never)]
fn apply_card_surface_in(
    p: &Pal,
    box_el: El,
    has_face: bool,
    face_bare: bool,
    border_underlay: bool,
) -> El {
    if has_face && face_bare {
        return box_el;
    }
    let underlay = if border_underlay {
        box_el.box_shadow(Pal::ring_out(p.bg_base))
    } else {
        box_el
    };
    underlay
        .fill(composer_fill(p))
        .elevate(p.raised)
        .clip_soft(0.0)
}

#[inline(never)]
fn submit_button_face(p: &Pal, stop: bool, shell: bool, live: bool, goal: bool) -> El {
    let glyph = match (stop, shell) {
        (true, _) => icon(&ic::STOP, 16.0).key("stop-glyph"),
        (false, true) => icon(&ic::ARROW_UNDO_DOWN, 16.0).key("send-glyph"),
        (false, false) => icon(&ic::ARROW_UP, 16.0).key("send-glyph"),
    };
    let send_without = goal && !stop;
    let label = if stop {
        opencode_i18n::t!("ui.promptInput.stop")
    } else if send_without {
        opencode_i18n::t!("rune.goal.sendWithout")
    } else {
        opencode_i18n::t!("ui.promptInput.send")
    };
    let ink = submit_ink(p, composer_fill(p), live);
    let morph = |face: El| {
        face.animate_layout()
            .animated_changes()
            .frame_motion(opencode_ui::roll::SLIDE)
    };
    let b = if send_without {
        let face = row()
            .key("submit")
            .role("button")
            .label_static(label)
            .h(28.0)
            .px(10.0)
            .radius(6.0)
            .center_y()
            .gap(5.0);
        submit_surface(morph(face), p, live)
            .child(
                rune::text(label)
                    .key("send-label")
                    .font(opencode_ui::style::UI.lh(20.0).features("\"tnum\""))
                    .color(ink)
                    .transition(opencode_ui::dialog::transition()),
            )
            .child(glyph.color(ink).transition(stop_glyph_swap()))
    } else {
        morph(submit_button(p, live))
            .label_static(label)
            .child(glyph.color(ink).transition(stop_glyph_swap()))
    };
    // Official `<Tooltip placement="top" inactive={!stopping && disabled}>` and
    // `tabIndex={mode === "normal" ? undefined : -1}` (`editor.tsx:1546-1569`).
    if live {
        let mut b = if shell { b.tab_index(-1) } else { b }.help(label);
        if !stop && !send_without {
            let keys = opencode_ui::keymap::Bind::Submit.keycaps();
            if !keys.is_empty() {
                b = b.help_keys(keys);
            }
        }
        b.help_above()
    } else {
        b
    }
}

struct ComposerBoxSpec<'a> {
    scope: &'a str,
    docked: bool,
    shell: bool,
    min_editor_h: f32,
    has_face: bool,
    face_bare: bool,
    border_underlay: bool,
    flight: Option<&'a str>,
    held: Option<f32>,
}

#[inline(never)]
fn composer_box_shell(p: &Pal, spec: ComposerBoxSpec<'_>) -> El {
    let key = if spec.scope.is_empty() {
        Cow::Borrowed("composer")
    } else {
        Cow::Owned(format!("{}-composer", spec.scope))
    };
    let box_el = col()
        .key(key)
        // Named via zero-alloc `label_static` so ARIA and Windows UIA expose this as a Form landmark.
        .role("form")
        .label_static(opencode_i18n::t!("ui.promptInput.label"))
        .w_full()
        .max_w(crate::style::dock_w())
        .min_h(if spec.docked && spec.shell {
            spec.min_editor_h
        } else {
            spec.min_editor_h + 44.0
        })
        // `rounded-xl` (`editor.tsx:254`): the app's `--radius-xl` is 0.625rem (`theme.css:50`).
        .corners([RADIUS; 4]);
    let box_el = apply_card_surface_in(
        p,
        box_el,
        spec.has_face,
        spec.face_bare,
        spec.border_underlay,
    );
    let box_el = match spec.flight {
        Some(f) => box_el
            .matched(f.to_owned())
            .matched_crop()
            .matched_in_place()
            .matched_motion(opencode_ui::roll::SLIDE),
        None => box_el,
    };
    match spec.held {
        Some(h) => box_el.h(h),
        None => box_el,
    }
}

#[inline(never)]
fn prompt_viewport_face(fade: bool, held: bool) -> El {
    // Skip GPU clip-fade mask layers on 1-line non-overflowing prompts
    // where no text reaches the top 16 pt or bottom 8 pt padding.
    let vp = col()
        .w_full()
        .shrink()
        .scroll_fade(rune::ScrollFade::feather(16.0).end_only())
        .scroll_margin(16.0);
    let vp = if fade {
        vp.clip_fade_linear(0.0, 16.0, 0.0, 0.0)
    } else {
        vp
    };
    if held {
        vp.grow(1.0)
    } else {
        vp.max_h(COMPOSER_MAX_H)
    }
}

struct PromptFieldSpec<'a> {
    edit: &'a TextEdit,
    prompt_font: TextStyle,
    min_editor_h: f32,
    shell: bool,
    assistive: bool,
    active_popup: Option<&'static str>,
    active_option: Option<String>,
    placeholder: (String, Color),
    spellcheck: bool,
}

#[inline(never)]
fn prompt_field_face(p: &Pal, spec: PromptFieldSpec<'_>) -> El {
    let mut prompt = prompt_dir(crate::style::field(spec.edit, spec.prompt_font), spec.shell)
        .key("prompt")
        .label_static(opencode_i18n::t!("ui.promptInput.label"))
        .landmark_entry();
    if spec.assistive {
        if !spec.shell {
            prompt = prompt
                .role("combobox")
                .has_popup(rune::HasPopup::Listbox)
                .auto_complete(rune::AutoComplete::List)
                .expanded(spec.active_popup.is_some());
            if let Some(listbox) = spec.active_popup {
                prompt = prompt.controls(listbox);
            }
        }
        if let Some(active) = spec.active_option {
            prompt = prompt.active_descendant(active);
        }
    }
    prompt
        // `ps-4 pt-4 pb-2`, and 12 less the gutter at the end
        // (`editor.tsx:314`, `editor.css:29-34`), on the editor itself,
        // so they follow its own direction and cover the full hit box.
        .pl(16.0)
        .pr(12.0 - SCROLLBAR)
        .pt(16.0)
        .pb(8.0)
        .color(p.text)
        // Break inside overlong tokens (`overflow-wrap: anywhere`, matching `dock/question/shared.rs`)
        // so unbroken words don't clip past the vertical-only scroller and hide the caret.
        .wrap_anywhere()
        .w_full()
        .min_h(spec.min_editor_h)
        // Keep dependent layout animated so line wraps glide in lockstep with `tx.follow_edge()`
        // instead of emitting `Commit::Instant` on every keystroke, which drops active bottom
        // scroll slack and `follow_edge` while a paste, dictation, or send transition settles.
        .animate_edit_layout()
        .placeholder(spec.placeholder.0, spec.placeholder.1)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .spellcheck(spec.spellcheck)
        .enter_key_hint(prompt_enter_key_hint())
}

#[inline(never)]
fn prompt_pad_frame(
    p: &Pal,
    prompt: El,
    fade: bool,
    ghost: Option<(&str, &str)>,
    empty: bool,
) -> El {
    let ghost_color = |kind: &str| if kind == "status" { p.muted } else { p.faint };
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
    let clip = if fade {
        clip.clip_fade_linear(0.0, 0.0, 0.0, 8.0)
    } else {
        clip
    };
    col()
        .key("editor-pad")
        .w_full()
        .pr(SCROLLBAR)
        .child(clip.child(prompt))
        .children(ghost_overlay)
}

#[inline(never)]
fn editor_frame(
    transition: Transition,
    held: bool,
    flight: Option<&str>,
    flight_dest: bool,
    min_editor_h: f32,
    scrolled: El,
    overlay: Option<El>,
) -> El {
    // Top-anchor `{f}/editor` at single-line `min_editor_h` inside `editor` on the draft
    // source so shrinking from tall multiline or attachment-bearing drafts starts from
    // `editor`'s actual top edge (below any attachment chips) with
    // `ph == n.local.h == min_editor_h` throughout the flight, avoiding `.matched_crop()`
    // vertical centering jumps on the placeholder and focused caret.
    let editor_anchor = flight.filter(|_| !flight_dest).map(|f| {
        el().key("editor-flight-anchor")
            .inert()
            .a11y_hidden()
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(min_editor_h)
            .matched(format!("{f}/editor"))
    });
    let editor = col()
        .key("editor")
        .transition(transition)
        .w_full()
        .shrink()
        .children(editor_anchor)
        .child(scrolled)
        .children(overlay);
    // Only call `.grow(1.0)` while height is held (matching `prompt_viewport_face`): `El::grow(0.0)`
    // sets `flex-basis: 0`, collapsing the auto-height scroll wrapper to 0 pt once `MinContent`
    // stops propagating through `Overflow::Scroll`.
    let editor = if held { editor.grow(1.0) } else { editor };
    match flight.filter(|_| flight_dest) {
        Some(f) => editor
            .matched(format!("{f}/editor"))
            .matched_crop()
            .matched_in_place()
            .matched_motion(opencode_ui::roll::SLIDE),
        None => editor,
    }
}

#[inline(never)]
fn toolbar_frame(
    transition: Transition,
    flight: Option<&str>,
    items: Vec<El>,
    trailing_items: Vec<El>,
    goal_actions: Vec<El>,
    submit: Option<El>,
) -> El {
    let slot = submit.map(|b| {
        let s = row()
            .key("submit-slot")
            .h(28.0)
            .center_y()
            .shrink()
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE)
            .child(b);
        match flight {
            Some(f) => s
                .matched(format!("{f}/submit"))
                .matched_in_place()
                .matched_motion(opencode_ui::roll::SLIDE),
            None => s,
        }
    });
    let trailing = (!trailing_items.is_empty() || !goal_actions.is_empty() || slot.is_some()).then(|| {
        let cluster = row()
            .key("toolbar-trailing")
            .h(28.0)
            .center_y()
            .shrink()
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE)
            .children(trailing_items)
            .children(goal_actions)
            .children(slot);
        match flight {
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
        .transition(transition)
        // `editor.tsx:424-462`: 44 tall, 8 in, the pickers 2 apart.
        .h(44.0)
        .px(8.0)
        .gap(2.0)
        .center_y()
        .children(items)
        // Trailing controls (Exit shell, dictation mic, and Send/Stop) ride the
        // composer's right edge together as one matched cluster; the button's own
        // swaps land at once.
        .children(trailing);
    match flight {
        Some(f) => bar
            .matched(format!("{f}/toolbar"))
            .matched_crop()
            .matched_in_place()
            .matched_motion(opencode_ui::roll::SLIDE),
        None => bar,
    }
}

#[inline(never)]
fn finish_composer_box(
    box_el: El,
    secret: Option<El>,
    chips: Option<El>,
    preview: Option<El>,
    notice: Option<El>,
    editor: El,
    toolbar: Option<El>,
) -> El {
    box_el
        .preserve_focus_on_press(true)
        .press_on_down()
        .children(secret)
        // Keep a zero-height slot even when empty. Its clip opens on the same
        // layout spring that moves the editor below ComposerAttachments
        // (packages/app/src/composer/editor/editor.tsx), including on reversal.
        .child(
            col()
                .key("attachment-slot")
                .w_full()
                .clip_fade(0.0, 0.0, 0.0, 4.0)
                .children(chips)
                .children(preview),
        )
        .children(notice)
        .child(editor)
        .children(toolbar)
}

/// Renders only an active request dock (question or permission) without the prompt composer,
/// used on child/subagent sessions where no composer is shown
/// (`packages/app/src/session/composer/session-composer-region.tsx:66-98`).
pub fn request_dock<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    let face = s.composer_face(p)?;
    let box_el = col()
        .key("composer")
        .role("form")
        .label_static(opencode_i18n::t!("ui.promptInput.label"))
        .w_full()
        .max_w(crate::style::dock_w())
        .corners([RADIUS; 4]);
    Some(
        apply_card_surface_in(
            p,
            box_el,
            true,
            s.composer_face_bare(),
            s.composer_border_underlay(),
        )
        .children(face),
    )
}

fn prompt_multiline(edit: &TextEdit, scope: &str, min_editor_h: f32) -> bool {
    edit.text.contains('\n')
        || (scope.is_empty()
            && !edit.text.is_empty()
            && rune::memo::layout_with("prompt", move |r| r[3] > min_editor_h + 0.5)
                .unwrap_or(false))
}

struct PromptPadPrep<'a> {
    edit: &'a TextEdit,
    prompt_font: TextStyle,
    min_editor_h: f32,
    shell: bool,
    fade: bool,
    empty: bool,
    ghost: Option<(&'a str, &'a str)>,
    placeholder: (String, Color),
    assistive: bool,
    active_popup: Option<&'static str>,
    active_option: Option<String>,
    smart_period: bool,
    text_replacement: bool,
    spellcheck: bool,
}

fn prep_prompt_pad<'a, S: ComposerHost>(s: &'a S, p: &Pal, scope: &str) -> PromptPadPrep<'a> {
    let shell = s.composer_shell_mode();
    let prompt_font = if shell { SHELL_PROMPT } else { crate::style::bubble_font(p.dark) };
    let min_editor_h = editor_min_h(prompt_font);
    let edit = s.composer_edit();
    let fade = s.composer_held_height().is_some() || prompt_multiline(edit, scope, min_editor_h);
    let empty = edit.text.is_empty();
    let ghost = (!edit.is_composing() && !shell).then(|| s.composer_ghost_text()).flatten();
    let ghost_color = |kind: &str| if kind == "status" { p.muted } else { p.faint };
    let placeholder = match ghost {
        Some((gt, kind)) if empty => (gt.to_owned(), ghost_color(kind)),
        _ if empty => (s.composer_placeholder(), p.faint),
        _ => (String::new(), p.faint),
    };
    let assistive = s.assistive();
    let active_popup = (assistive && !shell).then(|| s.composer_active_popup()).flatten();
    let active_option = assistive.then(|| s.composer_active_option()).flatten();
    let substitutions = (!shell).then(rune::spell::system_substitution_prefs).unwrap_or_default();
    PromptPadPrep {
        edit,
        prompt_font,
        min_editor_h,
        shell,
        fade,
        empty,
        ghost,
        placeholder,
        assistive,
        active_popup,
        active_option,
        smart_period: substitutions.smart_period,
        text_replacement: substitutions.text_replacement,
        spellcheck: s.composer_spellcheck() && !shell,
    }
}

fn prompt_pad_version<S: ComposerHost>(s: &S, p: &Pal, prep: &PromptPadPrep<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    let edit = prep.edit;
    let plain = edit.is_plain();
    (
        (
            edit.model_id(),
            edit.content_revision(),
            edit.text_fingerprint(),
        ),
        (
            edit.anchor,
            edit.focus,
            std::mem::discriminant(&edit.affinity),
            edit.focused,
            edit.is_secure(),
            edit.is_revealed(),
            edit.is_single_line(),
            edit.line_home_end(),
            edit.is_rich(),
            plain,
        ),
        (
            edit.return_inserts_newline(),
            edit.forced_dir(),
            edit.is_byte_order(),
            edit.substitutions(),
            edit.quote_style(),
        ),
        (
            edit.marks(),
            edit.soft_breaks(),
            edit.blocks().len(),
            edit.concealed(),
            edit.replacements(),
        ),
    )
        .hash(&mut h);
    // Pending `typing` style is private and only arms at a collapsed caret; `is_plain()` covers
    // the empty-marks transition from `Inherited`, and `active_marks()` covers the armed marks.
    if !plain && edit.anchor == edit.focus {
        edit.active_marks().hash(&mut h);
    }
    let mut sec = 0usize;
    for (a, f, af) in edit.secondary_carets() {
        (a, f, std::mem::discriminant(&af)).hash(&mut h);
        sec += 1;
    }
    let composing = edit.is_composing();
    (sec, composing).hash(&mut h);
    if composing {
        (edit.preedit(), edit.preedit_target(), edit.preedit_clauses()).hash(&mut h);
    }
    let inline = s.composer_attachments();
    inline.len().hash(&mut h);
    for f in inline {
        (&f.mime, &f.name, &f.media, f.bytes.as_ptr().addr(), f.bytes.len()).hash(&mut h);
    }
    let paths = s.composer_path_attachments();
    paths.len().hash(&mut h);
    for f in paths {
        (&f.mime, &f.name, &f.path).hash(&mut h);
    }
    (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        (opencode_ui::style::touch_controls(), opencode_ui::keymap::overrides::version(), opencode_i18n::locale().id()),
        (prep.shell, prep.fade, prep.empty, prep.assistive, prep.spellcheck, prep.smart_period, prep.text_replacement),
        (prep.ghost, &prep.placeholder.0, prep.active_popup, prep.active_option.as_deref()),
    )
        .hash(&mut h);
    h.finish()
}

fn finish_prompt_pad<S: ComposerHost>(s: &S, p: &Pal, prep: PromptPadPrep<'_>) -> El {
    let prompt = prompt_field_face(
        p,
        PromptFieldSpec {
            edit: prep.edit,
            prompt_font: prep.prompt_font,
            min_editor_h: prep.min_editor_h,
            shell: prep.shell,
            assistive: prep.assistive,
            active_popup: prep.active_popup,
            active_option: prep.active_option,
            placeholder: prep.placeholder,
            spellcheck: prep.spellcheck,
        },
    )
    .smart_period(prep.smart_period)
    .text_replacement(prep.text_replacement)
    .on_edit(S::composer_edit_mut)
    .pill_style(composer_pill_style(
        p,
        prep.edit,
        s.composer_attachments(),
        s.composer_path_attachments(),
    ))
    .on_pill_secondary(S::composer_on_pill_secondary)
    .field_menu(field_menu::build::<S>, field_menu::pick::<S>)
    .on_input_change(S::composer_on_change)
    .on_input_key(S::composer_on_key)
    .on_input_paste(attachments::paste::<S>)
    .on_submit(|s: &mut S, tx: &mut rune::Tx| {
        if !tx.key_repeat() {
            s.composer_send(tx);
        }
    });
    prompt_pad_frame(p, prompt, prep.fade, prep.ghost, prep.empty)
}

fn build_prompt_pad<S: ComposerHost>(s: &S, p: &Pal, scope: &str) -> El {
    let prep = prep_prompt_pad(s, p, scope);
    finish_prompt_pad(s, p, prep)
}

/// Renders the shared composer (`key("composer")`).
pub fn composer<S: ComposerHost>(s: &S, p: &Pal) -> El {
    composer_in(s, p, "")
}

/// Renders the shared composer (`key("composer")`) with only the inner prompt pad mounted inside
/// `region`, keeping `.matched()` launch-flight wrappers, attachment chips, toolbar controls, and
/// scroll-bar chrome outside the [`rune::RetainedRegion`] boundary.
pub fn composer_with_region<S: ComposerHost, P: std::ops::Deref<Target = Pal>>(
    s: &S,
    p: &Pal,
    region: &rune::RetainedRegion,
    sync_pal: impl Fn(&S, &mut rune::Cx<S>) -> P + 'static,
) -> El {
    composer_build(s, p, "", move |_, _, _| {
        col()
            .key("editor-pad-host")
            .transition(Transition::none())
            .w_full()
            .retained(region, move |s: &S, cx: &mut rune::Cx<S>| {
                let p = sync_pal(s, cx);
                let prep = prep_prompt_pad(s, &p, "");
                if prep.edit.is_secure() || !prep.edit.blocks().is_empty() {
                    return finish_prompt_pad(s, &p, prep);
                }
                let ver = prompt_pad_version(s, &p, &prep);
                rune::region_with("editor-pad-inner", ver, || finish_prompt_pad(s, &p, prep))
            })
    })
}

/// Renders the shared composer, keyed `{scope}-composer` when `scope` isn't empty.
pub fn composer_in<S: ComposerHost>(s: &S, p: &Pal, scope: &str) -> El {
    composer_build(s, p, scope, build_prompt_pad)
}

fn composer_build<S: ComposerHost>(
    s: &S,
    p: &Pal,
    scope: &str,
    make_pad: impl FnOnce(&S, &Pal, &str) -> El,
) -> El {
    let docked = s.composer_docked_actions() && scope.is_empty();
    let shell = s.composer_shell_mode();
    let prompt_font = if shell {
        SHELL_PROMPT
    } else {
        crate::style::bubble_font(p.dark)
    };
    let min_editor_h = editor_min_h(prompt_font);

    let goal_phase = s.composer_goal_phase();
    let goal = goal_phase.is_some();
    let rewriting = goal_phase == Some(GoalPhase::Rewriting);
    let ready = ready(s);
    let busy = s.composer_busy();
    let stop = stopping(s);
    // Send finishes a dictation and sends its words, so it stays live while one runs.
    let submit = (!docked).then(|| {
        let live = (ready || stop || s.composer_dictating()) && !rewriting;
        let b = submit_button_face(p, stop, shell, live, goal);
        if live {
            let surface = super::submit_id(s, scope);
            b.on_press(move |s: &mut S, tx: &mut rune::Tx| {
                if stop {
                    stop_from_click(s, surface, tx);
                } else {
                    if goal {
                        s.composer_send_without_goal(tx);
                    } else if s.composer_shift_held() {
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
    let face = s.composer_face(p);
    let flight = (scope.is_empty() && opencode_i18n::direction() != opencode_i18n::Direction::Rtl)
        .then(|| s.composer_flight_key())
        .flatten();
    let flight_dest = s.composer_flight_destination();
    let held = s.composer_held_height();
    let box_el = composer_box_shell(
        p,
        ComposerBoxSpec {
            scope,
            docked,
            shell,
            min_editor_h,
            has_face: face.is_some(),
            face_bare: s.composer_face_bare(),
            border_underlay: s.composer_border_underlay(),
            flight: flight.as_deref(),
            held,
        },
    )
    .on_hover_change(|s: &mut S, inside, _: &mut rune::Tx| {
        s.composer_set_hovered(inside);
    });
    let fade = held.is_some() || prompt_multiline(s.composer_edit(), scope, min_editor_h);
    match face {
        Some(face) => box_el.children(face),
        None => {
            let pad = make_pad(s, p, scope);
            let scrolled = crate::scroller::scroller("editor-scroll")
                .bar(crate::scroller::Bar::Styled(crate::scroller::native_bar(p)))
                .build::<S>(p, prompt_viewport_face(fade, held.is_some()), pad);
            let face_tr = s.composer_face_transition();
            let overlay = (goal_phase == Some(GoalPhase::Rewriting)).then(|| s.composer_goal_overlay(p)).flatten();
            let editor = editor_frame(
                face_tr,
                held.is_some(),
                flight.as_deref(),
                flight_dest,
                min_editor_h,
                scrolled,
                overlay,
            );
            let toolbar = (!docked || !shell).then(|| {
                // `trailing` hands its resolved model/agent meta to `items` through a one-shot
                // thread-local, so it must run first within this build.
                let trailing_items = s.composer_toolbar_trailing(p, scope);
                let items = s.composer_toolbar_items(p, scope, busy && ready);
                let goal_actions = s.composer_goal_actions(p);
                toolbar_frame(face_tr, flight.as_deref(), items, trailing_items, goal_actions, submit)
            });
            let secret = (!shell).then(|| s.composer_secret_editor(p)).flatten();
            let chips = (!shell).then(|| attachments::chips(s, p)).flatten();
            let notice = (!shell).then(|| s.composer_goal_notice(p)).flatten();
            finish_composer_box(box_el, secret, chips, s.composer_before_editor(p), notice, editor, toolbar).on_press(
                |s: &mut S, tx: &mut rune::Tx| {
                    if !s.composer_edit().focused {
                        let end = s.composer_edit().text.len();
                        let e = s.composer_edit_mut();
                        e.set_selection(end, end);
                        e.focused = true;
                    }
                    tx.focus("prompt", false);
                },
            )
        }
    }
}
