//! Shell-mode prompt and bindings.

use opencode_tui_ui::dialog::FocusId;

use super::editor::{Inner, Mode};

use crate::prelude::*;

pub fn layers(inner: &Rc<Inner>, target: FocusId) -> Vec<KeymapLayer<FocusId>> {
    let when = |check: fn(&Inner) -> bool| Condition::when(bind!(inner, |prompt| check(&prompt)));
    let set = |mode: Mode| {
        bind!(inner, |prompt, _: Option<&str>, _: Option<&opentui::prelude::KeyEvent>| {
            if mode == Mode::Shell {
                prompt.placeholder.set(rand::random::<u32>() as usize);
            }
            prompt.set_mode(mode)
        })
    };
    let inline = |key: &str, title: &str, mode: Mode| TuiCommand::inline(key, set(mode)).title(title).group("Prompt");
    vec![
        // Only a `!` typed into an empty prompt enters shell mode (#71150).
        KeymapLayer::new(vec![inline("!", "Shell mode", Mode::Shell)])
            .enabled(when(|prompt| prompt.mode.get() == Mode::Normal && prompt.textarea.text().is_empty()))
            .target(target),
        KeymapLayer::new(vec![
            inline("escape", "Exit shell mode", Mode::Normal),
            inline("ctrl+c", "Exit shell mode", Mode::Normal).enabled(when(|prompt| prompt.textarea.text().is_empty())),
        ])
        .enabled(when(|prompt| prompt.mode.get() == Mode::Shell))
        .target(target)
        .priority(1),
        KeymapLayer::new(vec![inline("backspace", "Exit shell mode", Mode::Normal)])
            .enabled(when(|prompt| prompt.mode.get() == Mode::Shell && prompt.textarea.cursor_offset() == 0))
            .target(target),
    ]
}
