mod build;

use std::borrow::Cow;

use rune::{Color, El, TextEdit, TextStyle, Transition, col, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::{
    COMPOSER_MAX_H, ComposerHost, RADIUS, attachments, composer_fill, field_menu, pills,
    ready, record_send_click, stop_from_click, stop_glyph_swap, stopping, submit_button,
    submit_ink,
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
    if opencode_ui::glass::is_active() {
        return opencode_ui::glass::apply(box_el, opencode_ui::glass::GlassTier::Composer).clip_soft(0.0);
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
fn submit_button_face(p: &Pal, stop: bool, shell: bool, live: bool) -> El {
    let glyph = match (stop, shell) {
        (true, _) => icon(&ic::STOP, 16.0).key("stop-glyph"),
        (false, true) => icon(&ic::ARROW_UNDO_DOWN, 16.0).key("send-glyph"),
        (false, false) => icon(&ic::ARROW_UP, 16.0).key("send-glyph"),
    };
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
        let mut b = if shell { b.tab_index(-1) } else { b }.help(label);
        if !stop {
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

fn attach_flight(node: El, flight: &str, key: String, crop: bool) -> El {
    let node = if crop { node.matched(key).matched_crop() } else { node.matched(key) };
    let node = if flight.starts_with("focus-composer-flight:") { node } else { node.matched_in_place() };
    node.matched_motion(opencode_ui::roll::SLIDE)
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
        .shrink()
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
        Some(f) => attach_flight(box_el, f, f.to_owned(), true),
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
        .min_h(0.0)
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
        if !spec.shell && let Some(listbox) = spec.active_popup {
            prompt = prompt
                .role("combobox")
                .has_popup(rune::HasPopup::Listbox)
                .auto_complete(rune::AutoComplete::List)
                .expanded(true)
                .controls(listbox);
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
        .selection_color(p.selection)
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
            .fill(if opencode_ui::glass::is_active() { composer_fill(p) } else { composer_fill(p).alpha(0.92) })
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
        .min_h(0.0)
        .children(editor_anchor)
        .child(scrolled);
    // Only call `.grow(1.0)` while height is held (matching `prompt_viewport_face`): `El::grow(0.0)`
    // sets `flex-basis: 0`, collapsing the auto-height scroll wrapper to 0 pt once `MinContent`
    // stops propagating through `Overflow::Scroll`.
    let editor = if held { editor.grow(1.0) } else { editor };
    match flight.filter(|_| flight_dest) {
        Some(f) => attach_flight(editor, f, format!("{f}/editor"), true),
        None => editor,
    }
}

#[inline(never)]
fn toolbar_frame(
    transition: Transition,
    flight: Option<&str>,
    items: Vec<El>,
    trailing_items: Vec<El>,
    submit: Option<El>,
) -> El {
    let slot = submit.map(|b| {
        let s = el().key("submit-slot").size(28.0, 28.0).child(b);
        match flight {
            Some(f) => attach_flight(s, f, format!("{f}/submit"), false),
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
        match flight {
            Some(f) => attach_flight(cluster, f, format!("{f}/trailing"), true),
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
        Some(f) => attach_flight(bar, f, format!("{f}/toolbar"), true),
        None => bar,
    }
}

#[inline(never)]
fn finish_composer_box(
    box_el: El,
    chips: Option<El>,
    preview: Option<El>,
    editor: El,
    toolbar: Option<El>,
) -> El {
    // Pointer-only hover group so hovering the composer reveals the default effort button
    // instantly with zero view commits while prompt keyboard focus keeps it hidden
    // (`editor.css:87`).
    let box_el = if toolbar.is_some() {
        box_el.hover_group_pointer()
    } else {
        box_el
    };
    box_el
        .preserve_focus_on_press(true)
        .press_on_down()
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
    if edit.text.contains('\n') {
        return true;
    }
    let tall = scope.is_empty()
        && rune::memo::layout_with("prompt", move |r| r[3] > min_editor_h + 0.5).unwrap_or(false);
    !edit.text.is_empty() && tall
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

#[inline]
fn prep_prompt_pad<'a, S: ComposerHost>(s: &'a S, p: &Pal, scope: &str) -> PromptPadPrep<'a> {
    build::prep_prompt_pad_inner(s, p, scope)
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
    .on_input_selection(S::composer_on_selection)
    .on_input_key(S::composer_on_key)
    .on_input_copy(pills::copy::<S>)
    .on_input_paste(attachments::paste::<S>)
    .on_submit(|s: &mut S, tx: &mut rune::Tx| {
        if !tx.key_repeat() {
            s.composer_send(tx);
        }
    });
    let prompt = catalog_pills(s, p, prep.edit, prompt);
    prompt_pad_frame(p, prompt, prep.fade, prep.ghost, prep.empty)
}

fn catalog_pills<S: ComposerHost>(s: &S, p: &Pal, edit: &TextEdit, mut prompt: El) -> El {
    use opencode_kit::mention::CatalogRef;
    if !edit.pills().any(|(_, id)| id.starts_with("catalog:")) {
        return prompt;
    }
    let mut images = Vec::new();
    let mut helps = Vec::new();
    for (start, end, id) in edit.display_pills() {
        let Some(target) = CatalogRef::from_key(id) else { continue };
        helps.push(rune::TextHelp::new(start as usize..end as usize, target.expansion()).side(rune::Side::Top));
        if let CatalogRef::Project { directory, .. } = target
            && let Some(image) = s.mention_project_image(&directory, p.dark)
        {
            images.push((id.to_owned(), image));
        }
    }
    if !images.is_empty() {
        prompt = prompt.pill_image(move |key| images.iter().find(|(id, _)| id == key).map(|(_, image)| image.clone()));
    }
    // Rune's text_helps builder accepts only static text. Attach ranges to the
    // field's displayed text after its pills are shaped; keep editing hit targets intact.
    if let Some(spec) = &mut prompt.text {
        spec.cold.helps.extend(helps);
    }
    prompt
}

fn build_prompt_pad<S: ComposerHost>(s: &S, p: &Pal, scope: &str) -> El {
    let prep = prep_prompt_pad(s, p, scope);
    finish_prompt_pad(s, p, prep)
}

fn build_submit_button<S: ComposerHost>(s: &S, p: &Pal, scope: &str, shell: bool) -> El {
    let ready = ready(s);
    let stop = stopping(s);
    // Send finishes a dictation and sends its words, so it stays live while one runs.
    let live = ready || stop || s.composer_dictating();
    let b = submit_button_face(p, stop, shell, live);
    if live {
        let surface = super::submit_id(s, scope);
        b.on_press(move |s: &mut S, tx: &mut rune::Tx| {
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
}

/// Renders the shared composer (`key("composer")`).
pub fn composer<S: ComposerHost>(s: &S, p: &Pal) -> El {
    composer_in(s, p, "")
}

/// Renders the shared composer (`key("composer")`) with the inner prompt pad mounted inside
/// `region` and (when `submit_region` is `Some`) the fixed-size submit button mounted inside
/// `submit-host`, keeping `.matched()` launch-flight wrappers, attachment chips, toolbar
/// controls, and scroll-bar chrome outside the [`rune::RetainedRegion`] boundaries.
pub fn composer_with_region<S: ComposerHost, P: std::ops::Deref<Target = Pal>>(
    s: &S,
    p: &Pal,
    region: &rune::RetainedRegion,
    submit_region: Option<&rune::RetainedRegion>,
    multiline_fade: Option<&std::cell::Cell<bool>>,
    sync_pal: impl Fn(&S, &mut rune::Cx<S>) -> P + 'static,
    on_submit: impl Fn(&S) + 'static,
) -> El {
    let sync_pal = std::rc::Rc::new(sync_pal);
    let sync_submit = std::rc::Rc::clone(&sync_pal);
    composer_build(
        s,
        p,
        "",
        multiline_fade,
        move |_, _, _| {
            col()
                .key("editor-pad-host")
                .transition(Transition::none())
                .w_full()
                .retained(region, move |s: &S, cx: &mut rune::Cx<S>| {
                    let p = sync_pal(s, cx);
                    let prep = prep_prompt_pad(s, &p, "");
                    if prep.edit.is_secure()
                        || (!prep.edit.is_plain()
                            && prep.edit.blocks().iter().any(|b| *b != rune::Block::Paragraph))
                    {
                        return finish_prompt_pad(s, &p, prep);
                    }
                    let ver = build::prompt_pad_version(&p, &prep, s.composer_attachments(), s.composer_path_attachments());
                    rune::region_with("editor-pad", ver, || finish_prompt_pad(s, &p, prep))
                })
        },
        move |s, p, scope, shell| match submit_region {
            Some(sr) => el()
                .key("submit-host")
                .transition(Transition::none())
                .size(28.0, 28.0)
                .retained(sr, move |s: &S, cx: &mut rune::Cx<S>| {
                    let p = sync_submit(s, cx);
                    on_submit(s);
                    build_submit_button(s, &p, "", s.composer_shell_mode())
                }),
            None => build_submit_button(s, p, scope, shell),
        },
    )
}

/// Renders the shared composer, keyed `{scope}-composer` when `scope` isn't empty.
pub fn composer_in<S: ComposerHost>(s: &S, p: &Pal, scope: &str) -> El {
    composer_build(s, p, scope, None, build_prompt_pad, build_submit_button)
}

/// A second composer in the same window. It owns its draft and toolbar, but uses
/// the same field, scroll, submit control and card as the routed conversation.
pub struct Embedded<'a, S> {
    pub edit: &'a rune::TextEdit,
    pub access: for<'b> fn(&'b mut S, &str) -> Option<&'b mut rune::TextEdit>,
    pub submit: fn(&mut S, &str, bool, &mut rune::Tx),
    pub busy: bool,
    pub submitting: bool,
    pub placeholder: String,
    /// Quote cards waiting for its next send, over the field.
    pub quotes: Vec<El>,
    pub toolbar: Vec<El>,
}

/// An [`Embedded`] composer's quote cards: one row that scrolls sideways, as the session's does.
fn embedded_quotes(scope: &str, quotes: Vec<El>) -> Option<El> {
    if quotes.is_empty() {
        return None;
    }
    let strip = row().key("attachments-strip").px(8.0).pt(8.0).pb(4.0).gap(8.0).child_exit(Transition::none()).children(quotes);
    Some(el().key(format!("attachments-scroll-{scope}")).w_full().scroll_x().scroll_fade(rune::ScrollFade::feather(24.0)).child(strip))
}

pub fn embedded<S: ComposerHost>(s: &S, p: &Pal, scope: &str, input: Embedded<'_, S>) -> El {
    let edit = input.edit;
    let access = input.access;
    let submit = input.submit;
    let font = crate::style::bubble_font(p.dark);
    let min_editor_h = editor_min_h(font);
    let multiline = prompt_multiline(edit, scope, min_editor_h);
    let id = scope.to_owned();
    let target = id.clone();
    let prompt = prompt_field_face(
        p,
        PromptFieldSpec {
            edit,
            prompt_font: font,
            min_editor_h,
            shell: false,
            assistive: true,
            active_popup: None,
            active_option: None,
            placeholder: (input.placeholder, p.faint),
            spellcheck: s.composer_spellcheck(),
        },
    )
    .key(format!("prompt-{scope}"))
    .field_menu(field_menu::build::<S>, field_menu::pick::<S>)
    .on_edit_opt(move |s: &mut S| access(s, &id))
    .on_submit(move |s: &mut S, tx: &mut rune::Tx| {
        if !tx.key_repeat() {
            submit(s, &target, false, tx);
        }
    });
    let pad = prompt_pad_frame(p, prompt, multiline, None, edit.text.is_empty());
    let scrolled = crate::scroller::scroller(format!("editor-scroll-{scope}"))
        .bar(crate::scroller::Bar::Styled(crate::scroller::native_bar(p)))
        .build::<S>(p, prompt_viewport_face(multiline, false), pad);
    let face_tr = s.composer_face_transition();
    let editor = editor_frame(face_tr, false, None, false, min_editor_h, scrolled);
    let ready = !edit.text.trim().is_empty() || !input.quotes.is_empty();
    let stop = input.busy && !ready;
    let live = (ready || stop) && !input.submitting;
    let b = submit_button_face(p, stop, false, live);
    let submit_el = if live {
        let id = scope.to_owned();
        b.on_press(move |s: &mut S, tx: &mut rune::Tx| submit(s, &id, stop, tx))
    } else {
        b
    };
    let toolbar = Some(toolbar_frame(face_tr, None, input.toolbar, Vec::new(), Some(submit_el)));
    let box_el = composer_box_shell(
        p,
        ComposerBoxSpec {
            scope,
            docked: false,
            shell: false,
            min_editor_h,
            has_face: false,
            face_bare: s.composer_face_bare(),
            border_underlay: s.composer_border_underlay(),
            flight: None,
            held: None,
        },
    );
    let key = format!("prompt-{scope}");
    finish_composer_box(box_el, embedded_quotes(scope, input.quotes), None, editor, toolbar)
        .on_press(move |_: &mut S, tx: &mut rune::Tx| tx.focus(key.clone(), false))
}

#[inline]
fn composer_build<S: ComposerHost>(
    s: &S,
    p: &Pal,
    scope: &str,
    multiline_fade: Option<&std::cell::Cell<bool>>,
    make_pad: impl FnOnce(&S, &Pal, &str) -> El,
    make_submit: impl FnOnce(&S, &Pal, &str, bool) -> El,
) -> El {
    let mut make_pad = Some(make_pad);
    let mut make_submit = Some(make_submit);
    let mut pad_fn = |p: &Pal, scope: &str| match make_pad.take() {
        Some(f) => f(s, p, scope),
        None => col(),
    };
    let mut submit_fn = |p: &Pal, scope: &str, shell: bool| match make_submit.take() {
        Some(f) => f(s, p, scope, shell),
        None => col(),
    };
    build::composer_build_inner(s, p, scope, multiline_fade, &mut pad_fn, &mut submit_fn)
}
