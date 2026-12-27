//! The storybook's Sidebar › Archive undo: what an archive offers back. One archive shows
//! "Session archived · Undo"; archives while that toast shows join it ("3 sessions archived"),
//! and its Undo or one ⌘Z brings all of them back, ⇧⌘Z archives them again. The last variant
//! replays the accident that made this: ⇧⌘S pressed four times 0.7–1.5 s apart, which used to
//! archive the open session and then each one opened in its place. The last two show where
//! archived sessions are found: Search sessions ends with Show archived sessions, which lists
//! them, each with Unarchive. R replays, A archives the open session, Z presses ⌘Z, Y ⇧⌘Z, S ⇧⌘S.

use rune::{El, Key, KeyEvent, Mods, Play, Step, col, row, text};

use crate::palette::Pal;
use crate::stories::{Story, Trigger, replay, sid};
use crate::{App, Route};

const VARIANTS: &[(&str, usize)] = &[
    ("Single archive", 0),
    ("Burst of three", 1),
    ("⌘Z, then ⇧⌘Z", 2),
    ("⇧⌘S four times", 3),
    ("Search sessions", 4),
    ("Archived sessions", 5),
];

const KEYS: &[Trigger] = &[
    replay(start),
    Trigger::key('a', "Archive the open session", archive_open),
    Trigger { key: 'z', label: "⌘Z", run: |_, tx| tx.press(chord('z', false)) },
    Trigger { key: 'y', label: "⇧⌘Z", run: |_, tx| tx.press(chord('z', true)) },
    Trigger { key: 's', label: "⇧⌘S", run: |_, tx| tx.press(chord('s', true)) },
];

/// The primary modifier and `c`, optionally with Shift.
pub(super) fn chord(c: char, shift: bool) -> KeyEvent {
    let mac = cfg!(target_os = "macos");
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: mac, ctrl: !mac, shift, ..Mods::default() } }
}

pub(super) fn archive_open(s: &mut App, tx: &mut Play<App>) {
    let id = sid(s);
    if !id.is_empty() {
        s.archive_session(&id, tx);
    }
}

pub(super) fn reset_archives(s: &mut App, tx: &mut Play<App>, reopen_tabs: bool) {
    s.finish_stream();
    crate::status_toast::dismiss(s);
    // Everything archived before comes back, so each replay starts from the same list.
    let archived: Vec<String> = s.inbox_archived().iter().map(|a| a.id.to_string()).collect();
    for id in archived {
        s.unarchive_session(&id);
        if reopen_tabs {
            s.reopen_closed(Some(&id), false, tx);
        }
    }
    *s.composer_ext.undos = Default::default();
}

fn start(s: &mut App, tx: &mut Play<App>) {
    reset_archives(s, tx, false);
    s.close_switcher(false);
    tx.instant();
    let variant = *s.fixture_run.variant;
    let (times, action): (&[f64], Step<App>) = match variant {
        0 => (&[0.6], archive_open),
        1 | 2 | 4 | 5 => (&[0.6, 1.1, 1.6], archive_open),
        // The accident's four presses, 0.7–1.5 s apart.
        _ => (&[0.6, 2.1, 3.4, 4.1], |_, tx| tx.press(chord('s', true))),
    };
    for &at in times {
        tx.after(at, action);
    }
    match variant {
        2 => {
            tx.after(3.2, |_, tx| tx.press(chord('z', false)));
            tx.after(5.2, |_, tx| tx.press(chord('z', true)));
        }
        4 => tx.after(2.4, |s, tx| s.open_session_search(tx)),
        5 => tx.after(2.4, |s, tx| s.open_archived_search(tx)),
        _ => {}
    }
}

/// The root sessions still listed, the open one lit, and the open one's title.
fn view(s: &App, p: &Pal) -> El {
    let open = sid(s);
    let mut list = col().key("story-archive-rows").w(360.0).gap(2.0).padding(8.0).fill(p.bg_deep).radius(10.0);
    for info in s.sessions.iter().filter(|x| x.parent.is_none() && !x.is_archived()).take(8) {
        let lit = info.id == open;
        let title = text(info.title.clone()).color(if lit { p.text } else { p.muted }).truncate();
        let line = row().key(format!("story-archive-{}", info.id)).w_full().h(30.0).px(10.0).center_y().radius(6.0).child(title);
        list = list.child(if lit { line.fill(p.hover) } else { line });
    }
    let shown = match &*s.route {
        Route::Session { .. } => s.session(&open).map_or_else(String::new, |i| i.title.to_string()),
        _ => "Home".to_owned(),
    };
    col()
        .key("story-archive")
        .w_full()
        .h(420.0)
        .gap(12.0)
        .padding(16.0)
        .child(text(format!("Open: {shown}")).color(p.faint))
        .child(list)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Archive undo", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);