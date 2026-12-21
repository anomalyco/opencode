//! Bind a secondary draft to the same field, toolbar and layout as the routed composer.

use rune::{El, TextEdit};
use super::{ComposerHost, Pal, PromptFieldSpec, build, editor_min_h, prompt_field_face,
    prompt_multiline, prompt_pad_frame, submit_button_face};

/// The action available to a secondary editor. Waiting for admission or
/// cancellation must not let a second press submit the draft again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Submit { Disabled, Send, Stop }

/// A separate editor and toolbar inside the regular composer. The callback
/// receives the window, editor scope, requested action and input transaction.
/// This adapts the scoped composer in anomalyco/opencode#69799.
pub struct Embedded<'a, S> {
    pub edit: &'a TextEdit,
    /// Height available to the dock, including its outer bottom inset.
    pub height: f32,
    pub follow_up: bool,
    pub active_popup: Option<&'static str>,
    pub active_option: Option<String>,
    pub chips: Option<El>,
    pub toolbar: Vec<El>,
    pub action: Submit,
    pub submit: fn(&mut S, &str, Submit, &mut rune::Tx),
}

/// Render a secondary editor for host `s` using palette `p`. `scope` identifies
/// the draft and its focus target. `input` supplies the draft and controls;
/// `bind` connects field events to that draft's owner.
pub fn embedded<S: ComposerHost>(
    s: &S, p: &Pal, scope: &str, input: Embedded<'_, S>, bind: impl FnOnce(El) -> El,
) -> El {
    let Embedded { edit, height, follow_up, active_popup, active_option, chips, toolbar, action, submit } = input;
    let font = crate::style::bubble_font(p.dark);
    let min = editor_min_h(font);
    let target = scope.to_owned();
    let field = prompt_field_face(p, PromptFieldSpec {
        edit, prompt_font: font, min_editor_h: min, shell: false,
        assistive: s.assistive(), active_popup, active_option,
        placeholder: (if edit.text.is_empty() { super::super::prompt_placeholder(follow_up) } else { String::new() }, p.faint),
        spellcheck: s.composer_spellcheck(),
    })
    .key(format!("prompt-{scope}"))
    .smart_period(rune::spell::system_substitution_prefs().smart_period)
    .on_submit(move |s: &mut S, tx: &mut rune::Tx| {
        if !tx.key_repeat() { submit(s, &target, Submit::Send, tx); }
    });
    let mut pad = Some(prompt_pad_frame(p, bind(field), prompt_multiline(edit, scope, min), None, edit.text.is_empty()));
    let controls = build::Secondary { edit, height, chips, toolbar };
    let editor = build::composer_build_inner(s, p, scope, None, Some(controls),
        &mut |_, _| pad.take().expect("each composer builds one prompt"),
        &mut |p, scope, _| {
            let live = action != Submit::Disabled;
            let button = submit_button_face(p, action == Submit::Stop, false, live);
            if !live { return button; }
            let target = scope.to_owned();
            button.on_press(move |s: &mut S, tx: &mut rune::Tx| submit(s, &target, action, tx))
        });
    let key = format!("prompt-{scope}");
    super::super::dock_frame().key(format!("dock-{scope}")).child(
        editor.on_press(move |_: &mut S, tx: &mut rune::Tx| tx.focus(key.clone(), false))
    )
}
