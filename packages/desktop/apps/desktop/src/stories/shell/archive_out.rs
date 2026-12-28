//! The storybook's Sidebar › Archive out: the side tabs as an archive takes a tab away and Undo
//! puts it back. The row fades, then its space closes and the tabs below glide up; Undo opens
//! the space as the row fades in. R replays, A archives the open session, Z presses ⌘Z.

use rune::{El, Play, col, row};
use rune_kit::shell::TabOrientation;

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, Trigger, replay};
use super::archive_undo::{archive_open, chord, reset_archives};

const VARIANTS: &[(&str, usize)] = &[("Archive one, then Undo", 0), ("Burst of three, then Undo", 1)];

const KEYS: &[Trigger] = &[
    replay(start),
    Trigger::key('a', "Archive the open session", archive_open),
    Trigger::key('z', "⌘Z", undo),
];

/// ⌘Z, as the window hands it to Undo.
fn undo(s: &mut App, tx: &mut Play<App>) {
    crate::undo::key(s, &chord('z', false), tx);
}

fn start(s: &mut App, tx: &mut Play<App>) {
    reset_archives(s, tx, true);
    tx.instant();
    let (at, undo_at): (&[f64], f64) = if *s.fixture_run.variant == 0 { (&[0.6], 2.2) } else { (&[0.6, 1.4, 2.2], 3.8) };
    for &t in at {
        tx.after(t, archive_open);
    }
    tx.after(undo_at, undo);
}

/// The side tabs alone, at the sidebar's width.
fn view(s: &App, p: &Pal) -> El {
    let strip = crate::shell::view::tab_strip::tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None);
    let tabs = col().key("story-archive-out-tabs").w_full().grow(1.0).min_h(0.0).child(strip);
    let sidebar = col().key("story-archive-out-sidebar").w(260.0).h_full().padding(8.0).gap(4.0).fill(p.bg_deep).radius(10.0).child(tabs);
    row().key("story-archive-out").w_full().h(420.0).padding(16.0).child(sidebar)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Archive out", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
