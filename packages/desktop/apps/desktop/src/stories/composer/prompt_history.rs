//! The storybook's Composer › History story: the composer is empty over three sent prompts, then
//! ↑ ↑ ↑ walks back to the oldest and ↓ ↓ ↓ returns to the empty draft. R replays.

use rune::{Key, KeyEvent, Mods, Play, TextEdit};

use crate::App;
use crate::prompt_history::{Entry, PromptHistory};
use crate::stories::{Trigger, replay};

pub const KEYS: &[Trigger] = &[replay(open)];

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    // History is per session: the story routes to the fixture session and seeds its prompts
    // under that scope, so the up-arrow replay recalls exactly what it recorded.
    *s.route = crate::Route::here(crate::stories::fixture_ids::MAIN.into());
    let scope = s.active_session_id().map(str::to_owned);
    let history = s.kernel.slots.get_mut(&crate::prompt_history::PROMPTS);
    *history = PromptHistory::default();
    for text in ["Add a retry budget to the stream reader", "Why does the sidebar jump on resize?", "Write a test for the fold toggle"] {
        history.add(scope.as_deref(), Entry { text: text.into(), pills: Vec::new() }, false);
    }
    *s.composer = TextEdit::new("");
    s.composer.focused = true;
    for (at, key) in [(0.8, Key::Up), (1.6, Key::Up), (2.4, Key::Up), (3.4, Key::Down), (4.2, Key::Down), (5.0, Key::Down)] {
        let event = KeyEvent { key, mods: Mods::default() };
        tx.after(at, move |s, tx| { s.history_key(&event, tx); });
    }
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::composer("Composer/History", KEYS),
]);
