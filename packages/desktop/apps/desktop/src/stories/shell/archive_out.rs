//! The storybook's Sidebar › Archive out: the side tabs as an archive takes a tab away and Undo
//! puts it back. The row fades, then its space closes and the tabs below glide up; Undo opens
//! the space as the row fades in. R replays, A archives the open session, Z presses ⌘Z.

use rune::{El, Key, KeyEvent, Mods, Play, Tx, col, row};
use rune_kit::shell::TabOrientation;

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, Trigger, replay, sid};

const VARIANTS: &[(&str, usize)] = &[("Archive one, then Undo", 0), ("Burst of three, then Undo", 1)];

const KEYS: &[Trigger] = &[
    replay(start),
    Trigger { key: 'a', label: "Archive the open session", run: |s, tx| archive_open(s, tx) },
    Trigger { key: 'z', label: "⌘Z", run: |s, tx| undo(s, tx) },
];

/// ⌘Z (Ctrl+Z off the Mac).
fn undo_key() -> KeyEvent {
    let mac = cfg!(target_os = "macos");
    KeyEvent { key: Key::Command('z'), mods: Mods { cmd: mac, ctrl: !mac, ..Mods::default() } }
}

/// Archives the open session, as ⇧⌘S does.
fn archive_open(s: &mut App, tx: &mut Tx) {
    let id = sid(s);
    if !id.is_empty() {
        s.archive_session(&id, tx);
    }
}

/// ⌘Z, as the window hands it to Undo.
fn undo(s: &mut App, tx: &mut Tx) {
    crate::undo::key(s, &undo_key(), tx);
}

fn start(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    crate::status_toast::dismiss(s);
    let archived: Vec<String> = s.inbox_archived().iter().map(|a| a.id.to_string()).collect();
    for id in archived {
        s.unarchive_session(&id);
        s.reopen_closed(Some(&id), false, tx);
    }
    *s.composer_ext.undos = Default::default();
    tx.instant();
    let at: &[f64] = if *s.fixture_run.variant == 0 { &[0.6] } else { &[0.6, 1.4, 2.2] };
    for &t in at {
        tx.after(t, |s, tx| archive_open(s, tx));
    }
    tx.after(if *s.fixture_run.variant == 0 { 2.2 } else { 3.8 }, |s, tx| undo(s, tx));
}

/// The side tabs alone, at the sidebar's width.
fn view(s: &App, p: &Pal) -> El {
    let tabs = col()
        .key("story-archive-out-tabs")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(crate::shell::view::tab_strip::tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None));
    let sidebar = col()
        .key("story-archive-out-sidebar")
        .w(260.0)
        .h_full()
        .padding(8.0)
        .gap(4.0)
        .fill(p.bg_deep)
        .radius(10.0)
        .child(tabs);
    row().key("story-archive-out").w_full().h(420.0).padding(16.0).child(sidebar)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Archive out", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
