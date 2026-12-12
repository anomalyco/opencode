//! The storybook's Composer › Location unavailable story: a fixture session whose worktree was
//! removed, its card in the composer's place. The variants show it at rest, moving back to the
//! project's checkout, and after a move that got no reply. R replays.

use crate::location_missing::{Shown, scene};
use crate::stories::{Story, Trigger, replay};

const KEYS: &[Trigger] = &[
    replay(|s, tx| {
        let shown = match *s.fixture_run.variant {
            1 => Shown::Moving,
            2 => Shown::Failed,
            _ => Shown::Idle,
        };
        scene(s, shown);
        tx.instant();
    }),
];

const VARIANTS: &[(&str, usize)] = &[("Idle", 0), ("Moving", 1), ("Failed", 2)];

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Composer/Location unavailable", KEYS).variants(VARIANTS),
]);
