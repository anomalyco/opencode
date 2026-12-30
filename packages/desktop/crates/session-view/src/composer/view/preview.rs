//! A read-only composer. Use the same text field, viewport, and card layout without
//! binding an editor, requesting focus, or sharing a retained input with a live prompt.
use super::super::SHELL_PROMPT;
use super::*;
use opencode_kit::{client::PathAttachment, model::Attachment};

pub struct ComposerPreview<'a> {
    pub scope: &'a str,
    pub edit: &'a TextEdit,
    pub placeholder: String,
    pub shell: bool,
    pub border_underlay: bool,
    pub busy: bool,
    pub ready: bool,
    pub files: &'a [Attachment],
    pub paths: &'a [PathAttachment],
    pub cards: Vec<El>,
    pub items: Vec<El>,
    pub trailing: Vec<El>,
}

pub fn preview<S: ComposerHost>(s: &S, p: &Pal, spec: ComposerPreview<'_>) -> El {
    let (scope, shell) = (spec.scope, spec.shell);
    let font = if shell { SHELL_PROMPT } else { crate::style::bubble_font(p.dark) };
    let min_editor_h = editor_min_h(font);
    let card = composer_box_shell(p, ComposerBoxSpec {
        scope, docked: false, shell, min_editor_h, has_face: false, face_bare: false,
        border_underlay: spec.border_underlay, flight: None, held: None,
    });
    let fade = prompt_multiline(spec.edit, scope, min_editor_h);
    let scrolled = crate::scroller::scroller(format!("{scope}-editor-scroll"))
        .bar(crate::scroller::Bar::Styled(crate::scroller::native_bar(p)))
        .build::<S>(p, prompt_viewport_face(fade, false), pad(p, &spec, font, fade));
    let editor = editor_frame(Transition::none(), false, None, false, min_editor_h, scrolled);
    let stop = spec.busy && !spec.ready;
    let submit = submit_button_face(p, stop, shell, spec.ready || stop).key(format!("{scope}-submit"));
    let toolbar = toolbar_frame(Transition::none(), None, spec.items, spec.trailing, Some(submit));
    let chips = if shell { None } else { attachments::preview_chips(s, p, spec.files, spec.paths, spec.cards) };
    finish_composer_box(card, chips, None, editor, Some(toolbar)).inert()
}

fn pad(p: &Pal, spec: &ComposerPreview<'_>, prompt_font: TextStyle, fade: bool) -> El {
    let edit = spec.edit;
    let prompt = prompt_field_face(p, PromptFieldSpec {
        edit, prompt_font, min_editor_h: editor_min_h(prompt_font), shell: spec.shell,
        assistive: false, active_popup: None, active_option: None,
        placeholder: (spec.placeholder.clone(), p.faint), spellcheck: false,
    }).key(format!("{}-prompt", spec.scope)).pill_style(composer_pill_style(p, edit, spec.files, spec.paths));
    prompt_pad_frame(p, prompt, fade, None, edit.text.is_empty())
}
