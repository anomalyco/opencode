//! The storybook's Composer › Location unavailable story: a fixture session whose worktree was
//! removed, its card in the composer's place. The variants show it at rest, moving back to the
//! project's checkout, and after a move that got no reply; ⌘⇧K › Location dock picks the face.
//! R replays.

use crate::location_missing::{Shown, scene};
use crate::stories::{Story, Trigger, replay};

const KEYS: &[Trigger] = &[
    replay(|s, _| {
        let shown = match *s.fixture_run.variant {
            1 => Shown::Moving,
            2 => Shown::Failed,
            _ => Shown::Idle,
        };
        scene(s, shown);
    }),
];

const VARIANTS: &[(&str, usize)] = &[("Idle", 0), ("Moving", 1), ("Failed", 2)];

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Composer/Location unavailable", KEYS).knobs(&[crate::location_missing::faces::GROUP]).variants(VARIANTS),
]);
