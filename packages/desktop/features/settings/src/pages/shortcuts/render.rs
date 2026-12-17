use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::{Section, sequence};
use opencode_ui::palette::Pal;
use rune::{Chord, El, KeyPlatform, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::cache::{Entry, cached_entries, section_index};
use super::{
    Capture, Event, LEADER_KEY_ID, RECORD_KEYS_BUTTON_KEY, chord_matches, clear_filter,
    clear_search_record, exit_search_record_to_text, filter_changed, filter_escape,
    reset_button_pressed, sequence_starts_with, start_capture, toggle_search_record,
    unbind_shortcut,
};
use crate::host::SettingsHost;
use crate::pages::{self, ghost_button, header_beside, tab_no_results};

const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0).tracking(-0.04);
const KEYS: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const KEYS_BUTTON: TextStyle = KEYS.features("\"tnum\"");
const UNASSIGNED: TextStyle = TITLE.features("\"tnum\"");

/// A shortcut as its row writes it (`formatKeybind`): "Ctrl+Shift+T", "Ctrl+K Ctrl+C", "".
fn label(strokes: &[Chord]) -> String {
    sequence::label(strokes)
}

#[derive(Clone, Copy, Hash)]
enum SearchFilter<'a> {
    None,
    Text(&'a str),
    Chords(&'a [Chord]),
}

#[derive(Hash)]
enum SectionCapture<'a> {
    None,
    Saved(&'a str),
    Recording(&'a str, &'a [Chord]),
}

enum SectionRows<'a> {
    All(&'a [Entry]),
    Filtered(Vec<&'a Entry>),
}

impl SectionRows<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::All(s) => s.is_empty(),
            Self::Filtered(v) => v.is_empty(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::All(s) => s.len(),
            Self::Filtered(v) => v.len(),
        }
    }

    fn contains_id(&self, id: &str) -> bool {
        match self {
            Self::All(s) => s.iter().any(|e| e.id == id),
            Self::Filtered(v) => v.iter().any(|e| e.id == id),
        }
    }
}

#[inline(never)]
fn shortcut_row_frame(
    p: &Pal,
    id: &str,
    title: &str,
    ruled: bool,
    lit: Option<bool>,
    ctrls: El,
) -> El {
    let r = row()
        .key(format!("setting-shortcut-{id}"))
        .w_full()
        .gap(16.0)
        .center_y()
        .pb(if ruled { 16.0 } else { 0.0 })
        .mb(if ruled { 16.0 } else { 0.0 })
        .border_sides([0.0, 0.0, if ruled { 0.5 } else { 0.0 }, 0.0], p.border)
        .border_layout()
        .child(
            text(title.to_owned())
                .font(TITLE)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
                .help_when_truncated(title.to_owned())
                .help_above(),
        )
        .child(ctrls);
    pages::revealed(p, lit, 20.0, r)
}

fn build_shortcut_row<H: SettingsHost + 'static>(
    p: &Pal,
    capture: &Capture,
    revealed_in_section: Option<(&str, bool)>,
    ruled: bool,
    e: &Entry,
) -> El {
    let lit = revealed_in_section.and_then(|(id, on)| (id == e.id).then_some(on));
    shortcut_row_frame(p, &e.id, &e.title, ruled, lit, controls::<H>(p, capture, e))
}

#[inline(never)]
fn section_card_frame(p: &Pal, title: &str, row_els: Vec<El>) -> El {
    let card = col()
        .key(format!("settings-shortcuts-{title}"))
        .w_full()
        .padding(20.0)
        .radius(6.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .children(row_els);
    // Omit outer `.key(...)`: `rune::memo` keys this section with `settings-shortcuts-section-{title}`.
    col()
        .w_full()
        .gap(16.0)
        .child(text(title.to_owned()).font(pages::NAME).color(p.text))
        .child(card)
}

fn build_section_card<H: SettingsHost + 'static>(
    p: &Pal,
    title: &str,
    rows: &SectionRows<'_>,
    capture: &Capture,
    revealed_in_section: Option<(&str, bool)>,
) -> El {
    let n = rows.len();
    let mut row_els = Vec::with_capacity(n);
    match rows {
        SectionRows::All(slice) => {
            for (i, e) in slice.iter().enumerate() {
                row_els.push(build_shortcut_row::<H>(
                    p,
                    capture,
                    revealed_in_section,
                    i + 1 < n,
                    e,
                ));
            }
        }
        SectionRows::Filtered(list) => {
            for (i, e) in list.iter().enumerate() {
                row_els.push(build_shortcut_row::<H>(
                    p,
                    capture,
                    revealed_in_section,
                    i + 1 < n,
                    e,
                ));
            }
        }
    }
    section_card_frame(p, title, row_els)
}

#[inline(never)]
fn filter_section_rows<'a>(slice: &'a [Entry], filter: SearchFilter<'_>) -> SectionRows<'a> {
    match filter {
        SearchFilter::None => SectionRows::All(slice),
        SearchFilter::Text(query) => SectionRows::Filtered(
            slice
                .iter()
                .filter(|e| {
                    opencode_search::model_search::score(query, &[&e.title]).is_some()
                        || e.bindings.sequences().iter().any(|seq| {
                            opencode_search::model_search::score(query, &[&label(seq.chords())])
                                .is_some()
                        })
                })
                .collect(),
        ),
        SearchFilter::Chords(strokes) => SectionRows::Filtered(
            slice
                .iter()
                .filter(|e| {
                    e.bindings
                        .sequences()
                        .iter()
                        .any(|seq| sequence_starts_with(seq.chords(), strokes))
                })
                .collect(),
        ),
    }
}

#[inline(never)]
fn section_memo_meta<'a>(
    rows: &SectionRows<'a>,
    capture: &'a Capture,
    reveal: Option<(&'a str, bool)>,
) -> (SectionCapture<'a>, Option<(&'a str, bool)>) {
    let capture_for_section = match capture {
        Capture::Idle => SectionCapture::None,
        Capture::Saved(id) if rows.contains_id(id) => SectionCapture::Saved(id.as_str()),
        Capture::Recording { id, prefix } if rows.contains_id(id) => {
            SectionCapture::Recording(id.as_str(), prefix.as_slice())
        }
        _ => SectionCapture::None,
    };
    let revealed_in_section = reveal.and_then(|(target, lit)| {
        let id = target.strip_prefix("shortcut-")?;
        rows.contains_id(id).then_some((id, lit))
    });
    (capture_for_section, revealed_in_section)
}

#[inline(never)]
fn search_clear_face(p: &Pal) -> El {
    row()
        .key("clear")
        .role("button")
        .label_static(t!("common.clear"))
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
}

#[inline(never)]
fn record_keys_button_face(p: &Pal, active: bool) -> El {
    let caption = t!("rune.settings.shortcuts.recordKeys");
    let tooltip = if active {
        t!("rune.settings.shortcuts.stopRecording")
    } else {
        caption
    };
    let compact = crate::compact();
    let mut btn = row()
        .key(RECORD_KEYS_BUTTON_KEY)
        .role("button")
        .label_static(tooltip)
        .expanded(active)
        .h(24.0)
        .center_y()
        .radius(4.0)
        .focus_inset(p)
        .fill(if active {
            p.pressed
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(if active { p.pressed } else { p.hover })
        .press(p.pressed)
        .help(tooltip)
        .help_above();
    if compact {
        btn = btn
            .w(24.0)
            .justify_center()
            .child(icon(&ic::KEYBOARD, 16.0).color(if active { p.text } else { p.icon_muted }));
    } else {
        btn = btn
            .px(8.0)
            .gap(5.0)
            .child(icon(&ic::KEYBOARD, 14.0).color(if active { p.text } else { p.icon_muted }))
            .child(
                text(caption.to_owned())
                    .font(if active { KEYS_BUTTON } else { TITLE })
                    .color(if active { p.text } else { p.muted }),
            );
    }
    btn
}

#[inline(never)]
fn search_record_display_face(p: &Pal, strokes: &[Chord]) -> El {
    let content = if strokes.is_empty() {
        text(t!("settings.shortcuts.pressKeys").to_owned())
            .font(pages::NAME_REGULAR)
            .color(p.faint)
    } else {
        let caps = sequence::caps(strokes);
        keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Selected)
    };
    row()
        .key("settings-shortcuts-search-record")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .child(content)
}

#[inline(never)]
fn search_input_face(p: &Pal, edit: &TextEdit) -> El {
    let placeholder = t!("settings.shortcuts.search.placeholder");
    opencode_ui::style::field(edit, pages::NAME_REGULAR)
        .key("settings-shortcuts-search-input")
        .single_line()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(placeholder.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .label_static(placeholder)
}

#[inline(never)]
fn search_box_frame(
    p: &Pal,
    active_ring: bool,
    lit_bg: bool,
    middle: El,
    clear: Option<El>,
    record_btn: El,
) -> El {
    let mut box_el = row()
        .key("settings-shortcuts-search")
        .w_full()
        .h(36.0)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if active_ring || lit_bg {
            p.layer2
        } else {
            p.search_bg
        })
        .hover(p.layer2)
        .child(
            el()
                .pl(16.0)
                .pr(2.0)
                .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(if active_ring {
                    p.icon
                } else {
                    p.icon_muted
                })),
        )
        .child(middle)
        .children(clear)
        .child(record_btn);
    if active_ring {
        box_el = box_el.box_shadow(rune::Shadow {
            spread: 1.0,
            color: p.v2.border_focus,
            inset: true,
            ..rune::Shadow::default()
        });
    }
    el().w_full().px(1.0).child(box_el)
}

fn search_field<H: SettingsHost + 'static>(p: &Pal, edit: &TextEdit, capture: &Capture) -> El {
    let record_btn = record_keys_button_face(p, capture.search_strokes().is_some())
        .on_press(|s: &mut H, tx: &mut Tx| toggle_search_record(s, tx));
    if let Some(strokes) = capture.search_strokes() {
        let middle = search_record_display_face(p, strokes)
            .on_press(|s: &mut H, tx: &mut Tx| exit_search_record_to_text(s, tx));
        let clear = (!strokes.is_empty()).then(|| {
            search_clear_face(p).on_press(|s: &mut H, tx: &mut Tx| clear_search_record(s, tx))
        });
        return search_box_frame(p, true, true, middle, clear, record_btn);
    }
    let typed = !edit.text.is_empty();
    let middle = search_input_face(p, edit)
        .on_edit(|s: &mut H| &mut s.settings_pages_mut().shortcuts.filter)
        .on_input_change(|s: &mut H, tx: &mut Tx| filter_changed(s, tx))
        .on_input_key(|s: &mut H, ev, tx| filter_escape(s, ev, tx));
    let clear = typed.then(|| {
        search_clear_face(p).on_press(|s: &mut H, tx: &mut Tx| clear_filter(s, tx))
    });
    search_box_frame(p, edit.focused, typed, middle, clear, record_btn)
}

#[inline(never)]
fn shortcuts_head_frame(p: &Pal, reset: El, search: El) -> El {
    col()
        .w_full()
        .gap(24.0)
        .child(header_beside(
            p,
            t!("settings.shortcuts.title"),
            t!("settings.shortcuts.description"),
            reset,
        ))
        .child(search)
}

#[inline(never)]
fn finish_shortcuts_page(p: &Pal, head: El, cards: Vec<El>, query: &str) -> El {
    let any = !cards.is_empty();
    let mut body = col()
        .key("settings-shortcuts")
        .w_full()
        .gap(32.0)
        .children(cards);
    if !any && !query.is_empty() {
        body = body.child(tab_no_results(p, "settings-shortcuts-empty", query));
    }
    pages::page(p, "settings-shortcuts-page", head, body)
}

pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().shortcuts;
    let query = st.filter.text.trim().to_owned();
    let cached = cached_entries(s);
    let capture = &st.capture;
    let filter = match capture.search_strokes() {
        Some(strokes) if !strokes.is_empty() => SearchFilter::Chords(strokes),
        Some(_) => SearchFilter::None,
        None if !query.is_empty() => SearchFilter::Text(query.as_str()),
        None => SearchFilter::None,
    };
    let reveal = crate::search::reveal_stamp(s);
    let pal = pages::pal_key(p);
    let font_epoch = rune::text::font_epoch();
    let changed = !s.settings().keybinds.is_empty() || s.settings().terminal_leader_key.is_some();
    let reset = ghost_button::<H>(
        p,
        "settings-shortcuts-reset",
        t!("settings.shortcuts.reset.button"),
        None,
        false,
        changed,
        reset_button_pressed,
    );
    let search = search_field::<H>(p, &st.filter, capture);
    let head = shortcuts_head_frame(p, reset, search);
    let mut cards = Vec::with_capacity(Section::ALL.len() + 1);
    if let Some(leader_card) = leader_section::<H>(s, p, filter) {
        cards.push(leader_card);
    }
    for section in Section::ALL {
        let idx = section_index(section);
        let (start, end) = cached.sections[idx];
        let rows = filter_section_rows(&cached.entries[start..end], filter);
        if rows.is_empty() {
            continue;
        }
        let (capture_for_section, revealed_in_section) = section_memo_meta(&rows, capture, reveal);
        let title = section.title();
        let memo_key = format!("settings-shortcuts-section-{title}");
        let version = (
            idx as u8,
            filter,
            capture_for_section,
            revealed_in_section,
            cached.overrides_ver,
            cached.catalog_digest,
            pal,
            font_epoch,
            cached.locale,
        );
        cards.push(rune::memo(memo_key, version, || {
            build_section_card::<H>(p, title, &rows, capture, revealed_in_section)
        }));
    }
    let empty_query = match filter {
        SearchFilter::None => String::new(),
        SearchFilter::Text(q) => q.to_owned(),
        SearchFilter::Chords(strokes) => label(strokes),
    };
    finish_shortcuts_page(p, head, cards, &empty_query)
}

#[inline(never)]
fn shortcut_button_face(p: &Pal, capture: &Capture, e: &Entry) -> (El, bool, bool) {
    let recording = capture.recording() == Some(e.id.as_str());
    let prefix = if recording {
        label(capture.prefix())
    } else {
        String::new()
    };
    let first = e.first();
    let keys = label(first);
    let (a11y_words, content, compact_pad) = if recording && !prefix.is_empty() {
        let caps = sequence::caps(capture.prefix());
        let el = row()
            .gap(5.0)
            .center_y()
            .child(keycap::chord(
                p,
                &caps,
                KeycapSize::Md,
                KeycapTone::Selected,
            ))
            .child(text("…").font(KEYS_BUTTON).color(p.muted));
        (format!("{prefix} …"), el, true)
    } else if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if keys.is_empty() {
        let w = t!("settings.shortcuts.unassigned").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    } else {
        let caps = sequence::caps(first);
        (
            keys.clone(),
            keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row),
            true,
        )
    };
    let button = row()
        .key(format!("shortcut-button-{}", e.id))
        .role("button")
        .label(format!("{}: {a11y_words}", e.title))
        .expanded(recording)
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if recording {
            p.pressed
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(if recording { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(content);
    let show_unbind = recording && !keys.is_empty() && prefix.is_empty();
    // The row just saved offers + while its shortcut has room for another key (`extendable`).
    let extendable = *capture == Capture::Saved(e.id.clone())
        && !first.is_empty()
        && first.len() < sequence::MAX_STROKES;
    (button, show_unbind, extendable)
}

#[inline(never)]
fn unbind_button_face(p: &Pal) -> El {
    row()
        .key("shortcut-unbind")
        .role("button")
        .label_static(t!("settings.shortcuts.unbind"))
        .h(24.0)
        .px(9.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover(p.danger_bg)
        .press(p.pressed)
        .child(
            text(t!("settings.shortcuts.unbind"))
                .font(KEYS)
                .color(p.danger),
        )
}

#[inline(never)]
fn add_key_button_face(p: &Pal, id: &str) -> El {
    row()
        .key(format!("shortcut-add-key-{id}"))
        .role("button")
        .label_static(t!("settings.shortcuts.addKey"))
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
fn controls_frame(button: El, unbind: Option<El>, add: Option<El>) -> El {
    row()
        .gap(4.0)
        .center_y()
        .child(row().gap(4.0).center_y().children(unbind).child(button))
        .children(add)
}

fn controls<H: SettingsHost + 'static>(p: &Pal, capture: &Capture, e: &Entry) -> El {
    let (button_face, show_unbind, extendable) = shortcut_button_face(p, capture, e);
    let id = e.id.clone();
    let button = button_face.on_press(move |s: &mut H, tx: &mut Tx| {
        start_capture(s, Event::Toggled(id.clone()), tx);
    });
    let unbind = show_unbind.then(|| {
        let id = e.id.clone();
        unbind_button_face(p).on_press(move |s: &mut H, tx: &mut Tx| unbind_shortcut(s, &id, tx))
    });
    let add = extendable.then(|| {
        let (id, chord) = (e.id.clone(), e.first().to_vec());
        add_key_button_face(p, &e.id).on_press(move |s: &mut H, tx: &mut Tx| {
            start_capture(
                s,
                Event::Extended {
                    id: id.clone(),
                    chord: chord.clone(),
                },
                tx,
            );
        })
    });
    controls_frame(button, unbind, add)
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
fn leader_section_frame(s: &dyn SettingsHost, p: &Pal, controls_el: El) -> El {
    let title = t!("rune.settings.shortcuts.leader.title");
    let description = t!("rune.settings.shortcuts.leader.description");
    let info = col()
        .gap(4.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(title.to_owned()).font(KEYS).color(p.text).wrap())
        .child(
            text(description.to_owned())
                .font(DESC)
                .color(p.muted)
                .wrap(),
        );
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
        .child(pages::revealable(s, p, "terminal-leader-key", 20.0, r));
    pages::section(p, "settings-shortcuts-section-leader", None, card)
}

#[inline(never)]
fn leader_button_face(p: &Pal, chord: Option<Chord>, keys: &str, recording: bool) -> El {
    let title = t!("rune.settings.shortcuts.leader.title");
    let (a11y_words, content, compact_pad) = if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if let Some(c) = chord {
        let caps = sequence::caps(&[c]);
        (
            keys.to_owned(),
            keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row),
            true,
        )
    } else {
        let w = t!("settings.shortcuts.unassigned").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    };
    row()
        .key("shortcut-button-terminal-leader-key")
        .role("button")
        .label(format!("{title}: {a11y_words}"))
        .expanded(recording)
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if recording {
            p.pressed
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(if recording { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(content)
}

#[inline(never)]
fn leader_clear_face(p: &Pal) -> El {
    row()
        .key("shortcut-clear-terminal-leader-key")
        .role("button")
        .label_static(t!("settings.shortcuts.unbind"))
        .h(24.0)
        .px(9.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover(p.danger_bg)
        .press(p.pressed)
        .child(
            text(t!("settings.shortcuts.unbind"))
                .font(KEYS)
                .color(p.danger),
        )
}

#[inline(never)]
fn leader_controls_frame(button: El, clear: Option<El>) -> El {
    row().gap(4.0).center_y().children(clear).child(button)
}

fn leader_section<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    filter: SearchFilter<'_>,
) -> Option<El> {
    let (chord, keys) = prepare_leader_section(s, filter)?;
    let controls_el = leader_controls(s, p, chord, &keys);
    Some(leader_section_frame(s, p, controls_el))
}

fn leader_controls<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    chord: Option<Chord>,
    keys: &str,
) -> El {
    let recording = s.settings_pages().shortcuts.capture.recording() == Some(LEADER_KEY_ID);
    let button =
        leader_button_face(p, chord, keys, recording).on_press(|s: &mut H, tx: &mut Tx| {
            start_capture(s, Event::Toggled(LEADER_KEY_ID.into()), tx)
        });
    let clear = (recording && chord.is_some()).then(|| {
        leader_clear_face(p)
            .on_press(|s: &mut H, tx: &mut Tx| unbind_shortcut(s, LEADER_KEY_ID, tx))
    });
    leader_controls_frame(button, clear)
}
