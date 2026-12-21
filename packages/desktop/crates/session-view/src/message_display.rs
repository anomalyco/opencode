//! Per-message display overrides from context edits, and the original/edited toggle.
//!
//! A plugin can replace what a message shows in the timeline without changing the stored
//! transcript. Each edited message gets a small eye button at its end; pressing it toggles
//! between the edited text and the original.

use rune::{El, Tx, icon, row};
use rune_theme_opencode::icons as ic;

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::INSTANT;

/// Messages the reader switched back to their original text, keyed by `(session, message)`.
#[derive(Default)]
pub struct MessageDisplayToggles {
    originals: Vec<(String, String)>,
    revision: u64,
}

impl MessageDisplayToggles {
    pub fn shows_original(&self, session: &str, message: &str) -> bool {
        self.originals.iter().any(|(s, m)| s == session && m == message)
    }

    pub fn toggle(&mut self, session: &str, message: &str) {
        match self.originals.iter().position(|(s, m)| s == session && m == message) {
            Some(index) => {
                self.originals.remove(index);
            }
            None => self.originals.push((session.to_owned(), message.to_owned())),
        }
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn version(&self) -> u64 {
        self.revision
    }
}

/// Small eye button toggling a message between its edited and original display text.
pub(crate) fn toggle_button<S: TimelineHost>(
    _s: &S,
    p: &Pal,
    session: &str,
    message: &str,
    showing_original: bool,
) -> El {
    let (glyph, label) = if showing_original {
        (&ic::OUTLINE_EYE_SLASH, "显示修改后内容")
    } else {
        (&ic::OUTLINE_EYE, "显示原文")
    };
    let (session, message) = (session.to_owned(), message.to_owned());
    row()
        .key(format!("display-toggle-{message}"))
        .role("button")
        .label(label)
        .help(label)
        .help_above()
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, _tx: &mut Tx| {
            s.toggle_message_display(&session, &message);
        })
        .child(icon(glyph, 13.0).color(p.icon_muted))
}
