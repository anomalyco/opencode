//! Single command shortcut row, controls, and inline conflict replacement bar.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::sequence;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Chord, El, LiveRegion, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::cache::Entry;
use super::render::{DESC, KEYS, KEYS_BUTTON, TITLE, UNASSIGNED, label};
use super::{
    Capture, ConflictTarget, Event, ShortcutsHost, cancel_conflict, confirm_replace,
    reset_one_shortcut, start_capture, unbind_shortcut,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::pages;

#[cfg(not(target_arch = "wasm32"))]
fn revealed_row(p: &Pal, lit: Option<bool>, inset: f32, item: El) -> El { pages::revealed(p, lit, inset, item) }
#[cfg(target_arch = "wasm32")]
fn revealed_row(p: &Pal, lit: Option<bool>, inset: f32, item: El) -> El { super::split_bridge::revealed(p, lit, inset, item) }

#[cfg(not(target_arch = "wasm32"))]
fn is_compact() -> bool { crate::compact() }
#[cfg(target_arch = "wasm32")]
fn is_compact() -> bool { super::split_bridge::compact() }

/// Decorative 5×5 accent dot indicating a shortcut differs from its default.
#[inline(never)]
pub(super) fn modified_dot(p: &Pal) -> El {
    el().size(5.0, 5.0).radius(999.0).fill(p.accent).shrink_by(0.0).a11y_hidden()
}

/// 24×24 icon button that resets a single shortcut back to its default.
pub(super) fn reset_button_face(p: &Pal, key: String, title: &str) -> El {
    reset_button_face_inner(p, &key, title)
}

#[inline(never)]
fn reset_button_face_inner(p: &Pal, key: &str, title: &str) -> El {
    row()
        .key(key)
        .role("button")
        .label(t!("rune.settings.shortcuts.resetFor", title = title))
        .w(24.0)
        .h(24.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .help(t!("common.reset"))
        .help_above()
        .child(icon(&ic::RESET, 14.0).color(p.icon_muted))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn shortcut_row_frame(
    p: &Pal,
    id: &str,
    title: &str,
    show_dot: bool,
    ruled: bool,
    lit: Option<bool>,
    ctrls: El,
    conflict: Option<El>,
) -> El {
    let title_el = text(title.to_owned())
        .font(TITLE)
        .color(p.text)
        .shrink()
        .min_w(0.0)
        .truncate()
        .help_when_truncated(title.to_owned())
        .help_above();
    let heading = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(title_el)
        .children(show_dot.then(|| modified_dot(p)));
    let main = row().w_full().gap(16.0).center_y().child(heading).child(ctrls);
    let container = with_prefixed_key("setting-shortcut-", id, |k| col().key(k))
        .w_full()
        .gap(if conflict.is_some() { 10.0 } else { 0.0 })
        .pb(if ruled { 16.0 } else { 0.0 })
        .mb(if ruled { 16.0 } else { 0.0 })
        .border_sides([0.0, 0.0, if ruled { 0.5 } else { 0.0 }, 0.0], p.border)
        .border_layout()
        .child(main)
        .children(conflict);
    revealed_row(p, lit, 20.0, container)
}

#[inline(never)]
fn shortcut_button_face(p: &Pal, capture: &Capture, e: &Entry) -> (El, bool, bool, bool) {
    let recording = capture.recording() == Some(e.id.as_str());
    let conflict_strokes = capture.conflict().filter(|(id, _, _)| *id == e.id).map(|(_, s, _)| s);
    let conflicting = conflict_strokes.is_some();
    let prefix = if recording { capture.prefix() } else { &[] };
    let first = e.first();
    let keys = e.first_label();
    let active = recording || conflicting;
    let (a11y_words, content, compact_pad) = if let Some(strokes) = conflict_strokes {
        let caps = sequence::caps(strokes);
        (sequence::sentence(strokes), keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Selected), true)
    } else if recording && !prefix.is_empty() {
        let caps = sequence::caps(prefix);
        let el = row()
            .gap(5.0)
            .center_y()
            .child(keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Selected))
            .child(text("…").font(KEYS_BUTTON).color(p.muted));
        (format!("{} …", sequence::sentence(prefix)), el, true)
    } else if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if keys.is_empty() {
        let w = t!("settings.shortcuts.unassigned").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    } else {
        let caps = sequence::caps(first);
        let spoken = if first.is_empty() { keys.to_owned() } else { sequence::sentence(first) };
        (spoken, keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row), true)
    };
    let mut button = with_prefixed_key("shortcut-button-", &e.id, |k| row().key(k))
        .role("button")
        .label(format!("{}: {a11y_words}", e.title))
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if active { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if active { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(content);
    if !active
        && let Some(tip) = e.all_labels_tooltip.as_deref()
    {
        button = button.help(tip).help_above();
    }
    let show_unbind = recording && !keys.is_empty() && prefix.is_empty();
    let show_reset = e.modified && !active;
    let extendable = matches!(capture, Capture::Saved(saved) if *saved == e.id)
        && !first.is_empty()
        && first.len() < sequence::MAX_STROKES;
    (button, show_unbind, show_reset, extendable)
}

#[inline(never)]
fn unbind_button_face(p: &Pal, id: &str, title: &str) -> El {
    with_prefixed_key("shortcut-unbind-", id, |k| row().key(k))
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
fn add_key_button_face(p: &Pal, id: &str, title: &str) -> El {
    with_prefixed_key("shortcut-add-key-", id, |k| row().key(k))
        .role("button")
        .label(t!("rune.settings.shortcuts.addKeyFor", title = title))
        .w(24.0)
        .h(24.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::PLUS, 16.0).color(p.muted))
}

#[inline(never)]
fn controls_frame(button: El, unbind: Option<El>, reset: Option<El>, add: Option<El>) -> El {
    row()
        .gap(4.0)
        .center_y()
        .shrink_by(0.0)
        .children(unbind)
        .children(reset)
        .child(button)
        .children(add)
}

fn controls<H: ShortcutsHost>(p: &Pal, capture: &Capture, e: &Entry) -> El {
    let (button_face, show_unbind, show_reset, extendable) = shortcut_button_face(p, capture, e);
    let id = e.id.clone();
    let button = button_face.on_press(move |s: &mut H, tx: &mut Tx| {
        let id = id.clone();
        <H as ShortcutsHost>::with_host_mut(s, |h| start_capture(h, Event::Toggled(id), tx));
    });
    let unbind = show_unbind.then(|| {
        let id = e.id.clone();
        unbind_button_face(p, &e.id, &e.title)
            .on_press(move |s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| unbind_shortcut(h, &id, tx)))
    });
    let reset = show_reset.then(|| {
        let id = e.id.clone();
        with_prefixed_key("shortcut-reset-", &e.id, |k| {
            reset_button_face_inner(p, k, &e.title)
        })
        .on_press(move |s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| reset_one_shortcut(h, &id, tx)))
    });
    let add = extendable.then(|| {
        let (id, chord) = (e.id.clone(), e.first().to_vec());
        add_key_button_face(p, &e.id, &e.title).on_press(move |s: &mut H, tx: &mut Tx| {
            let (id, chord) = (id.clone(), chord.clone());
            <H as ShortcutsHost>::with_host_mut(s, |h| start_capture(h, Event::Extended { id, chord }, tx));
        })
    });
    controls_frame(button, unbind, reset, add)
}

#[inline(never)]
fn conflict_cancel_face(p: &Pal, id: &str) -> El {
    with_prefixed_key("shortcut-cancel-", id, |k| row().key(k))
        .role("button")
        .label_static(t!("common.cancel"))
        .h(24.0)
        .px(9.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(t!("common.cancel")).font(KEYS).color(p.muted))
}

#[inline(never)]
fn conflict_replace_face(p: &Pal, id: &str, title: &str) -> El {
    with_prefixed_key("shortcut-replace-", id, |k| row().key(k))
        .role("button")
        .label(t!("rune.settings.shortcuts.replaceFor", title = title))
        .h(24.0)
        .px(9.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .fill(p.v2.bg_inverse)
        .hover(p.v2.contrast_hover)
        .press(p.v2.contrast_pressed)
        .child(text(t!("rune.settings.shortcuts.replace")).font(KEYS).color(p.v2.text_inverse))
}

#[inline(never)]
fn conflict_bar_frame(
    p: &Pal,
    id: &str,
    message: String,
    spoken_message: String,
    cancel: El,
    replace: El,
) -> El {
    let compact = is_compact();
    // Keep `role("alert")` on the text-only node so assistive technology does not inherit
    // `LiveRegion::Assertive` onto the Cancel/Replace buttons and emit duplicate alerts on mount.
    let lead = row()
        .gap(8.0)
        .center_y()
        .child(icon(&ic::WARNING, 14.0).color(p.warning).shrink_by(0.0).a11y_hidden())
        .child(
            text(message)
                .role("alert")
                .live_region(LiveRegion::Assertive)
                .label(spoken_message)
                .font(DESC)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        );
    let actions = row().gap(4.0).center_y().shrink_by(0.0).child(cancel).child(replace);
    let bar = if compact {
        col().gap(8.0).child(lead.w_full()).child(row().w_full().justify_end().child(actions))
    } else {
        row().gap(10.0).center_y().child(lead.grow(1.0).shrink().min_w(0.0)).child(actions)
    };
    with_prefixed_key("shortcut-conflict-", id, |k| bar.key(k))
        .role("group")
        .live_region(LiveRegion::Off)
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(6.0)
        .fill(p.v2.warning.bg)
        .box_shadow(Pal::ring_in(p.v2.warning.border))
}

fn conflict_bar<H: ShortcutsHost>(
    p: &Pal,
    id: &str,
    title: &str,
    strokes: &[Chord],
    conflicts: &[ConflictTarget],
) -> El {
    let titles = conflicts.iter().map(|c| c.title.as_str()).collect::<Vec<_>>().join(", ");
    let message = t!(
        "settings.shortcuts.conflict.description",
        keybind = label(strokes),
        titles = titles.as_str()
    );
    let spoken_message = t!(
        "settings.shortcuts.conflict.description",
        keybind = sequence::sentence(strokes),
        titles = titles.as_str()
    );
    let cancel = conflict_cancel_face(p, id)
        .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| cancel_conflict(h, tx)));
    let replace = conflict_replace_face(p, id, title)
        .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| confirm_replace(h, tx)));
    conflict_bar_frame(p, id, message, spoken_message, cancel, replace)
}

pub(super) fn build_shortcut_row<H: ShortcutsHost>(
    p: &Pal,
    capture: &Capture,
    revealed_in_section: Option<(&str, bool)>,
    ruled: bool,
    e: &Entry,
) -> El {
    let lit = revealed_in_section.and_then(|(id, on)| (id == e.id).then_some(on));
    let recording = capture.recording() == Some(e.id.as_str());
    let conflict = capture
        .conflict()
        .filter(|(id, _, _)| *id == e.id)
        .map(|(_, strokes, targets)| conflict_bar::<H>(p, &e.id, &e.title, strokes, targets));
    let show_dot = e.modified && !recording && conflict.is_none();
    shortcut_row_frame(
        p,
        &e.id,
        &e.title,
        show_dot,
        ruled,
        lit,
        controls::<H>(p, capture, e),
        conflict,
    )
}
