//! Non-generic prompt-pad preparation, version hashing, and composer assembly outlined from [`super`].

use std::cell::Cell;
use std::hash::{Hash, Hasher};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use rune::{El, TextEdit, Transition, Tx};

use super::super::{ComposerHost, SHELL_PROMPT, attachments, ready};
use super::{
    ComposerBoxSpec, PromptPadPrep, composer_box_shell, editor_frame, editor_min_h,
    finish_composer_box, prompt_multiline, prompt_viewport_face, toolbar_frame,
};
use crate::TimelineHost;
use crate::palette::Pal;

pub(super) type PadBuilder<'a> = &'a mut dyn FnMut(&Pal, &str) -> El;
pub(super) type SubmitBuilder<'a> = &'a mut dyn FnMut(&Pal, &str, bool) -> El;

pub(super) trait ComposerOps: 'static {
    fn composer_edit(&self) -> &TextEdit;
    fn composer_shell_mode(&self) -> bool;
    fn composer_held_height(&self) -> Option<f32>;
    fn composer_ghost_text(&self) -> Option<(&str, &str)>;
    fn composer_placeholder(&self) -> String;
    fn assistive(&self) -> bool;
    fn composer_active_popup(&self) -> Option<&'static str>;
    fn composer_active_option(&self) -> Option<String>;
    fn composer_spellcheck(&self) -> bool;
    fn composer_docked_actions(&self) -> bool;
    fn composer_busy(&self) -> bool;
    fn composer_face(&self, p: &Pal) -> Option<Vec<El>>;
    fn composer_flight_key(&self) -> Option<String>;
    fn composer_flight_destination(&self) -> bool;
    fn composer_face_bare(&self) -> bool;
    fn composer_border_underlay(&self) -> bool;
    fn build_editor_scroll(&self, p: &Pal, scope: Option<&str>, viewport: El, pad: El) -> El;
    fn composer_face_transition(&self) -> Transition;
    fn composer_toolbar_trailing(&self, p: &Pal, scope: &str) -> Vec<El>;
    fn composer_toolbar_items(&self, p: &Pal, scope: &str, busy: bool) -> Vec<El>;
    fn composer_secret_editor(&self, p: &Pal) -> Option<El>;
    fn attachment_chips(&self, p: &Pal) -> Option<El>;
    fn composer_before_editor(&self, p: &Pal) -> Option<El>;
    fn attach_box_press(&self, el: El) -> El;
}

const _: Option<&dyn ComposerOps> = None;

fn on_box_press<S: ComposerHost>(s: &mut S, tx: &mut Tx) {
    if !s.composer_edit().focused {
        let end = s.composer_edit().text.len();
        let e = s.composer_edit_mut();
        e.set_selection(end, end);
        e.focused = true;
    }
    tx.focus("prompt", false);
}

impl<S: ComposerHost> ComposerOps for S {
    fn composer_edit(&self) -> &TextEdit { <S as ComposerHost>::composer_edit(self) }
    fn composer_shell_mode(&self) -> bool { <S as ComposerHost>::composer_shell_mode(self) }
    fn composer_held_height(&self) -> Option<f32> { <S as ComposerHost>::composer_held_height(self) }
    fn composer_ghost_text(&self) -> Option<(&str, &str)> { <S as ComposerHost>::composer_ghost_text(self) }
    fn composer_placeholder(&self) -> String { <S as ComposerHost>::composer_placeholder(self) }
    fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
    fn composer_active_popup(&self) -> Option<&'static str> { <S as ComposerHost>::composer_active_popup(self) }
    fn composer_active_option(&self) -> Option<String> { <S as ComposerHost>::composer_active_option(self) }
    fn composer_spellcheck(&self) -> bool { <S as ComposerHost>::composer_spellcheck(self) }
    fn composer_docked_actions(&self) -> bool { <S as ComposerHost>::composer_docked_actions(self) }
    fn composer_busy(&self) -> bool { <S as ComposerHost>::composer_busy(self) }
    fn composer_face(&self, p: &Pal) -> Option<Vec<El>> { <S as ComposerHost>::composer_face(self, p) }
    fn composer_flight_key(&self) -> Option<String> { <S as ComposerHost>::composer_flight_key(self) }
    fn composer_flight_destination(&self) -> bool { <S as ComposerHost>::composer_flight_destination(self) }
    fn composer_face_bare(&self) -> bool { <S as ComposerHost>::composer_face_bare(self) }
    fn composer_border_underlay(&self) -> bool { <S as ComposerHost>::composer_border_underlay(self) }
    fn build_editor_scroll(&self, p: &Pal, scope: Option<&str>, viewport: El, pad: El) -> El {
        let key = scope.map_or(std::borrow::Cow::Borrowed("editor-scroll"), |id| format!("editor-scroll-{id}").into());
        crate::scroller::scroller(key)
            .bar(crate::scroller::Bar::Styled(crate::scroller::native_bar(p)))
            .build::<S>(p, viewport, pad)
    }
    fn composer_face_transition(&self) -> Transition { <S as ComposerHost>::composer_face_transition(self) }
    fn composer_toolbar_trailing(&self, p: &Pal, scope: &str) -> Vec<El> {
        <S as ComposerHost>::composer_toolbar_trailing(self, p, scope)
    }
    fn composer_toolbar_items(&self, p: &Pal, scope: &str, busy: bool) -> Vec<El> {
        <S as ComposerHost>::composer_toolbar_items(self, p, scope, busy && ready(self))
    }
    fn composer_secret_editor(&self, p: &Pal) -> Option<El> { <S as ComposerHost>::composer_secret_editor(self, p) }
    fn attachment_chips(&self, p: &Pal) -> Option<El> { attachments::chips(self, p) }
    fn composer_before_editor(&self, p: &Pal) -> Option<El> { <S as ComposerHost>::composer_before_editor(self, p) }
    fn attach_box_press(&self, el: El) -> El { el.on_press(on_box_press::<S>) }
}

#[inline(never)]
pub(super) fn prep_prompt_pad_inner<'a>(s: &'a dyn ComposerOps, p: &Pal, scope: &str) -> PromptPadPrep<'a> {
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

#[inline(never)]
pub(super) fn prompt_pad_version(
    p: &Pal,
    prep: &PromptPadPrep<'_>,
    inline: &[Attachment],
    paths: &[PathAttachment],
) -> u64 {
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
            if plain { 0usize } else { edit.blocks().len() },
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
    inline.len().hash(&mut h);
    for f in inline {
        (&f.mime, &f.name, &f.media, f.bytes.as_ptr().addr(), f.bytes.len()).hash(&mut h);
    }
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

/// Values that must come from the secondary draft, independently of the session.
pub(super) struct Secondary<'a> {
    pub edit: &'a TextEdit,
    pub height: f32,
    pub chips: Option<El>,
    pub toolbar: Vec<El>,
}

#[inline(never)]
pub(super) fn composer_build_inner(
    s: &dyn ComposerOps,
    p: &Pal,
    scope: &str,
    multiline_fade: Option<&Cell<bool>>,
    secondary: Option<Secondary<'_>>,
    make_pad: PadBuilder<'_>,
    make_submit: SubmitBuilder<'_>,
) -> El {
    let primary = secondary.is_none();
    let docked = primary && scope.is_empty() && s.composer_docked_actions();
    let shell = primary && s.composer_shell_mode();
    let prompt_font = if shell {
        SHELL_PROMPT
    } else {
        crate::style::bubble_font(p.dark)
    };
    let min_editor_h = editor_min_h(prompt_font);
    let busy = primary && s.composer_busy();
    let face = primary.then(|| s.composer_face(p)).flatten();
    let flight = (scope.is_empty() && opencode_i18n::direction() != opencode_i18n::Direction::Rtl)
        .then(|| s.composer_flight_key())
        .flatten();
    let flight_dest = s.composer_flight_destination();
    let held = primary.then(|| s.composer_held_height()).flatten();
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
    );
    match face {
        Some(face) => box_el.children(face),
        None => {
            let edit = secondary.as_ref().map_or_else(|| s.composer_edit(), |input| input.edit);
            let multiline = prompt_multiline(edit, scope, min_editor_h);
            if let Some(cell) = multiline_fade {
                cell.set(multiline);
            }
            let fade = held.is_some() || multiline;
            let pad = make_pad(p, scope);
            let mut viewport = prompt_viewport_face(fade, held.is_some());
            if let Some(input) = &secondary {
                // Keep Send reachable even in a short split with an attachment strip.
                let cards = if input.chips.is_some() { attachments::STRIP_H } else { 0.0 };
                let room = input.height - 44.0 - cards - min_editor_h;
                let lines = (room.max(0.0) / prompt_font.line_px()).floor();
                viewport = viewport.max_h((min_editor_h + lines * prompt_font.line_px()).min(super::COMPOSER_MAX_H));
            }
            let scrolled = s.build_editor_scroll(p, (!primary).then_some(scope), viewport, pad);
            let face_tr = s.composer_face_transition();
            let editor = editor_frame(
                face_tr,
                held.is_some(),
                flight.as_deref(),
                flight_dest,
                min_editor_h,
                scrolled,
            );
            if let Some(input) = secondary {
                let submit = make_submit(p, scope, false);
                let bar = toolbar_frame(face_tr, None, input.toolbar, Vec::new(), Some(submit));
                return finish_composer_box(box_el, None, input.chips, None, editor, Some(bar));
            }
            let toolbar = if !docked || !shell {
                // `trailing` hands its resolved model/agent meta to `items` through a one-shot
                // thread-local, so it must run first within this build.
                let trailing_items = s.composer_toolbar_trailing(p, scope);
                let items = s.composer_toolbar_items(p, scope, busy);
                let submit = if !docked { Some(make_submit(p, scope, shell)) } else { None };
                Some(toolbar_frame(face_tr, flight.as_deref(), items, trailing_items, submit))
            } else {
                None
            };
            let secret = (!shell).then(|| s.composer_secret_editor(p)).flatten();
            let chips = (!shell).then(|| s.attachment_chips(p)).flatten();
            s.attach_box_press(finish_composer_box(
                box_el,
                secret,
                chips,
                s.composer_before_editor(p),
                editor,
                toolbar,
            ))
        }
    }
}
