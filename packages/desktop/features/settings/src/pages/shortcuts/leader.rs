//! Terminal leader key row, rendered inside Settings › Terminal while reusing Shortcuts' capture
//! state machine and keycap styling.

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::sequence;
use opencode_ui::palette::Pal;
use rune::{Chord, El, Tx, col, row, text};

use super::render::{DESC, KEYS, KEYS_BUTTON, UNASSIGNED};
use super::row::{modified_dot, reset_button_face};
use super::{Event, LEADER_KEY_ID, ShortcutsHost, reset_one_shortcut, start_capture, unbind_shortcut};
use crate::host::SettingsHost;

#[inline(never)]
fn leader_button_face(p: &Pal, chord: Option<Chord>, recording: bool) -> El {
    let title = t!("rune.settings.shortcuts.leader.title");
    let (a11y_words, content, compact_pad) = if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if let Some(c) = chord {
        let caps = sequence::caps(&[c]);
        (sequence::sentence(&[c]), keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row), true)
    } else {
        let w = t!("settings.shortcuts.unassigned").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    };
    row()
        .key("shortcut-button-terminal-leader-key")
        .role("button")
        .label(format!("{title}: {a11y_words}"))
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if recording { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if recording { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(content)
}

#[inline(never)]
fn leader_clear_face(p: &Pal) -> El {
    let title = t!("rune.settings.shortcuts.leader.title");
    row()
        .key("shortcut-clear-terminal-leader-key")
        .role("button")
        .label(t!("rune.settings.shortcuts.unbindFor", title = title))
        .h(24.0)
        .px(9.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover(p.danger_bg)
        .press(p.pressed)
        .child(text(t!("settings.shortcuts.unbind")).font(KEYS).color(p.danger))
}

#[inline(never)]
fn leader_controls_frame(button: El, clear: Option<El>, reset: Option<El>) -> El {
    row().gap(4.0).center_y().shrink_by(0.0).children(clear).children(reset).child(button)
}

/// Bare settings-list row for the terminal leader key, hosted inside Settings › Terminal.
pub(super) fn leader_row<H: ShortcutsHost>(s: &dyn SettingsHost, p: &Pal) -> El {
    let title = t!("rune.settings.terminal.row.leader");
    let description = t!("rune.settings.shortcuts.leader.description");
    let chord = s.settings().terminal_leader_key();
    let recording = s.settings_pages().shortcuts.capture.recording() == Some(LEADER_KEY_ID);
    let show_dot = chord.is_some() && !recording;
    let button = leader_button_face(p, chord, recording).on_press(|s: &mut H, tx: &mut Tx| {
        <H as ShortcutsHost>::with_host_mut(s, |h| start_capture(h, Event::Toggled(LEADER_KEY_ID.into()), tx));
    });
    let clear = (recording && chord.is_some()).then(|| {
        leader_clear_face(p)
            .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| unbind_shortcut(h, LEADER_KEY_ID, tx)))
    });
    let reset = show_dot.then(|| {
        reset_button_face(p, "shortcut-reset-terminal-leader-key".into(), title)
            .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| reset_one_shortcut(h, LEADER_KEY_ID, tx)))
    });
    let heading = row()
        .gap(6.0)
        .center_y()
        .child(text(title.to_owned()).font(KEYS).color(p.text).shrink().min_w(0.0).wrap())
        .children(show_dot.then(|| modified_dot(p)));
    let info = col()
        .gap(4.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(heading)
        .child(text(description.to_owned()).font(DESC).color(p.muted).wrap());
    row()
        .key("setting-terminal-leader-key")
        .w_full()
        .py(20.0)
        .gap(16.0)
        .center_y()
        .child(info)
        .child(leader_controls_frame(button, clear, reset))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn leader_row_any<H: 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
    let s = super::split_bridge::as_settings_host(host)?;
    Some(leader_row::<H>(s, p))
}