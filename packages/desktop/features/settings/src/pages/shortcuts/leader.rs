//! Terminal leader key card at the top of Settings › Shortcuts.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::sequence;
use opencode_ui::palette::Pal;
use rune::{Chord, El, KeyPlatform, Tx, col, row, text};

use super::conflicts::chord_matches;
use super::render::{DESC, KEYS, KEYS_BUTTON, SearchFilter, UNASSIGNED, label};
use super::row::{modified_dot, reset_button_face};
use super::{Event, LEADER_KEY_ID, ShortcutsHost, reset_one_shortcut, start_capture, unbind_shortcut};
use crate::host::SettingsHost;
#[cfg(not(target_arch = "wasm32"))]
use crate::pages;

#[cfg(not(target_arch = "wasm32"))]
fn revealable_row(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, item: El) -> El {
    pages::revealable(s, p, target, inset, item)
}
#[cfg(target_arch = "wasm32")]
fn revealable_row(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, item: El) -> El {
    super::split_bridge::revealable(s, p, target, inset, item)
}

#[cfg(not(target_arch = "wasm32"))]
fn section_block(p: &Pal, key: &str, title: Option<&str>, content: El) -> El {
    pages::section(p, key, title, content)
}
#[cfg(target_arch = "wasm32")]
fn section_block(p: &Pal, key: &str, title: Option<&str>, content: El) -> El {
    super::split_bridge::section(p, key, title, content)
}

#[inline(never)]
fn prepare_leader_section(
    s: &dyn SettingsHost,
    filter: SearchFilter<'_>,
) -> Option<(Option<Chord>, String)> {
    let title = t!("rune.settings.shortcuts.leader.title");
    let description = t!("rune.settings.shortcuts.leader.description");
    let unassigned = t!("settings.shortcuts.unassigned");
    let chord = s.settings().terminal_leader_key();
    let keys = chord.map(|c| label(&[c])).unwrap_or_default();
    let matched = match filter {
        SearchFilter::None => true,
        SearchFilter::Text(query) => {
            opencode_search::model_search::score(query, &[title]).is_some()
                || opencode_search::model_search::score(query, &[description]).is_some()
                || opencode_search::model_search::score(query, &["leader terminal prefix"]).is_some()
                || (!keys.is_empty()
                    && opencode_search::model_search::score(query, &[&keys]).is_some())
                || (keys.is_empty()
                    && opencode_search::model_search::score(query, &[unassigned]).is_some())
        }
        SearchFilter::Chords(strokes) => chord.is_some_and(|c| {
            strokes.len() == 1 && chord_matches(strokes[0], c, KeyPlatform::current())
        }),
    };
    matched.then_some((chord, keys))
}

#[inline(never)]
fn leader_section_frame(s: &dyn SettingsHost, p: &Pal, show_dot: bool, controls_el: El) -> El {
    let title = t!("rune.settings.shortcuts.leader.title");
    let description = t!("rune.settings.shortcuts.leader.description");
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
    let r = row()
        .key("setting-terminal-leader-key")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(info)
        .child(controls_el);
    let card = col()
        .key("settings-shortcuts-terminal-leader")
        .w_full()
        .padding(20.0)
        .radius(6.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(revealable_row(s, p, "terminal-leader-key", 20.0, r));
    section_block(p, "settings-shortcuts-section-leader", None, card)
}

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

pub(super) fn leader_section<H: ShortcutsHost>(
    s: &dyn SettingsHost,
    p: &Pal,
    filter: SearchFilter<'_>,
) -> Option<El> {
    let (chord, _) = prepare_leader_section(s, filter)?;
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
        let title = t!("rune.settings.shortcuts.leader.title");
        reset_button_face(p, "shortcut-reset-terminal-leader-key".into(), title)
            .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| reset_one_shortcut(h, LEADER_KEY_ID, tx)))
    });
    Some(leader_section_frame(s, p, show_dot, leader_controls_frame(button, clear, reset)))
}
