#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::{Section, overrides, sequence};
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Chord, El, TextEdit, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::cache::{CachedEntries, Entry};
#[cfg(not(target_arch = "wasm32"))]
use super::cache::{cached_entries, section_index};
use super::conflicts::sequence_starts_with;
use super::row::build_shortcut_row;
#[cfg(target_arch = "wasm32")]
use super::split_bridge;
use super::{
    Capture, ConflictTarget, RECORD_KEYS_BUTTON_KEY, ShortcutsHost, clear_search_record,
    exit_search_record_to_text, toggle_search_record,
};
use crate::host::SettingsHost;
use crate::pages;
#[cfg(not(target_arch = "wasm32"))]
use crate::pages::{filter_box, filter_clear_face, header_beside, tab_no_results};

pub(super) const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
pub(super) const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0).tracking(-0.04);
pub(super) const KEYS: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
pub(super) const KEYS_BUTTON: TextStyle = KEYS.features("\"tnum\"");
pub(super) const UNASSIGNED: TextStyle = TITLE.features("\"tnum\"");

#[cfg(not(target_arch = "wasm32"))]
fn cached_entries_resolved(s: &dyn SettingsHost) -> Option<CachedEntries> { Some(cached_entries(s)) }
#[cfg(target_arch = "wasm32")]
fn cached_entries_resolved(s: &dyn SettingsHost) -> Option<CachedEntries> { split_bridge::cached_entries(s) }

#[cfg(not(target_arch = "wasm32"))]
fn section_index_resolved(section: Section) -> usize { section_index(section) }
#[cfg(target_arch = "wasm32")]
fn section_index_resolved(section: Section) -> usize { split_bridge::section_index(section) }

#[cfg(not(target_arch = "wasm32"))]
fn reveal_stamp_resolved(s: &dyn SettingsHost) -> Option<(&str, bool)> { crate::search::reveal_stamp(s) }
#[cfg(target_arch = "wasm32")]
fn reveal_stamp_resolved(s: &dyn SettingsHost) -> Option<(&str, bool)> { split_bridge::reveal_stamp(s) }

#[cfg(not(target_arch = "wasm32"))]
fn pal_key_resolved(p: &Pal) -> (usize, u64, bool, bool, bool, u16) { pages::pal_key(p) }
#[cfg(target_arch = "wasm32")]
fn pal_key_resolved(p: &Pal) -> (usize, u64, bool, bool, bool, u16) { split_bridge::pal_key(p) }

#[cfg(not(target_arch = "wasm32"))]
fn is_compact() -> bool { crate::compact() }
#[cfg(target_arch = "wasm32")]
fn is_compact() -> bool { split_bridge::compact() }

#[cfg(not(target_arch = "wasm32"))]
fn filter_clear(p: &Pal, inset_right: bool) -> El { filter_clear_face(p, inset_right) }
#[cfg(target_arch = "wasm32")]
fn filter_clear(p: &Pal, inset_right: bool) -> El { split_bridge::filter_clear_face(p, inset_right) }

#[cfg(not(target_arch = "wasm32"))]
fn filter_box_frame(p: &Pal, key: &str, focused: bool, typed: bool, input: El, clear: Option<El>, trailing: Option<El>) -> El {
    filter_box(p, key, focused, typed, input, clear, trailing)
}
#[cfg(target_arch = "wasm32")]
fn filter_box_frame(p: &Pal, key: &str, focused: bool, typed: bool, input: El, clear: Option<El>, trailing: Option<El>) -> El {
    split_bridge::filter_box(p, key, focused, typed, input, clear, trailing)
}

#[cfg(not(target_arch = "wasm32"))]
fn header_beside_frame(p: &Pal, title: &str, description: &str, action: El) -> El { header_beside(p, title, description, action) }
#[cfg(target_arch = "wasm32")]
fn header_beside_frame(p: &Pal, title: &str, description: &str, action: El) -> El { split_bridge::header_beside(p, title, description, action) }

#[cfg(not(target_arch = "wasm32"))]
fn tab_no_results_frame(p: &Pal, key: &str, query: &str) -> El { tab_no_results(p, key, query) }
#[cfg(target_arch = "wasm32")]
fn tab_no_results_frame(p: &Pal, key: &str, query: &str) -> El { split_bridge::tab_no_results(p, key, query) }

#[cfg(not(target_arch = "wasm32"))]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { pages::page(p, key, head, body) }
#[cfg(target_arch = "wasm32")]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { split_bridge::page_ops(p, key, head, body) }

/// A shortcut as its row writes it (`formatKeybind`): "Ctrl+Shift+T", "Ctrl+K Ctrl+C", "".
pub(super) fn label(strokes: &[Chord]) -> String {
    sequence::label(strokes)
}

#[derive(Clone, Copy, Hash)]
pub(super) enum SearchFilter<'a> {
    None,
    Text(&'a str),
    Chords(&'a [Chord]),
}

#[derive(Hash)]
enum SectionCapture<'a> {
    None,
    Saved(&'a str),
    Recording(&'a str, &'a [Chord]),
    Conflict(&'a str, &'a [Chord], &'a [ConflictTarget]),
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
fn section_card_frame(p: &Pal, title: &str, row_els: Vec<El>) -> El {
    let card = with_prefixed_key("settings-shortcuts-", title, |k| col().key(k))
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

fn build_section_card<H: ShortcutsHost>(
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
                        || e.labels.iter().any(|keys| {
                            opencode_search::model_search::score(query, &[keys.as_ref()]).is_some()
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
        Capture::Conflict { id, strokes, conflicts, .. } if rows.contains_id(id) => {
            SectionCapture::Conflict(id.as_str(), strokes.as_slice(), conflicts.as_slice())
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
fn record_keys_button_face(p: &Pal, active: bool) -> El {
    let caption = t!("rune.settings.shortcuts.recordKeys");
    let tooltip = if active { t!("rune.settings.shortcuts.stopRecording") } else { caption };
    let compact = is_compact();
    let mut btn = row()
        .key(RECORD_KEYS_BUTTON_KEY)
        .role("button")
        .label_static(tooltip)
        .checked(active)
        .h(24.0)
        .center_y()
        .radius(4.0)
        .focus_inset(p)
        .fill(if active { p.pressed } else { rune::Color::TRANSPARENT })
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
        text(t!("settings.shortcuts.pressKeys").to_owned()).font(pages::NAME_REGULAR).color(p.faint)
    } else {
        keycap::chord(p, &sequence::caps(strokes), KeycapSize::Md, KeycapTone::Selected)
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

fn search_field<H: ShortcutsHost>(p: &Pal, edit: &TextEdit, capture: &Capture) -> El {
    let record_btn = record_keys_button_face(p, capture.search_strokes().is_some())
        .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| toggle_search_record(h, tx)));
    if let Some(strokes) = capture.search_strokes() {
        let middle = search_record_display_face(p, strokes)
            .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| exit_search_record_to_text(h, tx)));
        let clear = (!strokes.is_empty()).then(|| {
            filter_clear(p, false)
                .on_press(|s: &mut H, tx: &mut Tx| <H as ShortcutsHost>::with_host_mut(s, |h| clear_search_record(h, tx)))
        });
        return filter_box_frame(p, "settings-shortcuts-search", true, true, middle, clear, Some(record_btn));
    }
    <H as ShortcutsHost>::filter_field_with(
        p,
        "settings-shortcuts-search",
        t!("settings.shortcuts.search.placeholder"),
        edit,
        |st| &mut st.shortcuts.filter,
        Some(record_btn),
    )
}

#[inline(never)]
fn shortcuts_head_frame(p: &Pal, reset: El, search: El) -> El {
    col()
        .w_full()
        .gap(24.0)
        .child(header_beside_frame(p, t!("settings.shortcuts.title"), t!("settings.shortcuts.description"), reset))
        .child(search)
}

#[inline(never)]
fn finish_shortcuts_page(p: &Pal, head: El, cards: Vec<El>, query: &str) -> El {
    let any = !cards.is_empty();
    let mut body = col().key("settings-shortcuts").w_full().gap(32.0).children(cards);
    if !any && !query.is_empty() {
        body = body.child(tab_no_results_frame(p, "settings-shortcuts-empty", query));
    }
    page_shell(p, "settings-shortcuts-page", head, body)
}

mod view_ops {
    #[cfg(target_arch = "wasm32")]
    use std::marker::PhantomData;

    use opencode_i18n::t;
    use opencode_ui::palette::Pal;
    use rune::{El, TextEdit};

    use super::super::leader::leader_section;
    #[cfg(target_arch = "wasm32")]
    use super::super::split_bridge;
    use super::super::{Capture, reset_button_pressed};
    use super::{SearchFilter, SectionRows, build_section_card, search_field};
    use crate::host::SettingsHost;
    #[cfg(not(target_arch = "wasm32"))]
    use crate::pages::ghost_button;

    pub(super) trait ShortcutsViewOps: 'static {
        fn reset_button(&self, p: &Pal, changed: bool) -> El;
        fn search_field(&self, p: &Pal, edit: &TextEdit, capture: &Capture) -> El;
        fn leader_section(&self, s: &dyn SettingsHost, p: &Pal, filter: SearchFilter<'_>) -> Option<El>;
        fn section_card(
            &self, p: &Pal, title: &str, rows: &SectionRows<'_>, capture: &Capture, revealed: Option<(&str, bool)>,
        ) -> El;
    }

    const _: Option<&dyn ShortcutsViewOps> = None;

    #[cfg(not(target_arch = "wasm32"))]
    impl<H: SettingsHost + 'static> ShortcutsViewOps for H {
        fn reset_button(&self, p: &Pal, changed: bool) -> El {
            ghost_button::<H>(p, "settings-shortcuts-reset", t!("settings.shortcuts.reset.button"), None, false, changed, reset_button_pressed)
        }
        fn search_field(&self, p: &Pal, edit: &TextEdit, capture: &Capture) -> El { search_field::<H>(p, edit, capture) }
        fn leader_section(&self, s: &dyn SettingsHost, p: &Pal, filter: SearchFilter<'_>) -> Option<El> { leader_section::<H>(s, p, filter) }
        fn section_card(&self, p: &Pal, title: &str, rows: &SectionRows<'_>, capture: &Capture, revealed: Option<(&str, bool)>) -> El {
            build_section_card::<H>(p, title, rows, capture, revealed)
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) struct WasmOps<H>(pub(super) PhantomData<fn() -> H>);

    #[cfg(target_arch = "wasm32")]
    impl<H: 'static> ShortcutsViewOps for WasmOps<H> {
        fn reset_button(&self, p: &Pal, changed: bool) -> El {
            split_bridge::ghost_button(p, "settings-shortcuts-reset", t!("settings.shortcuts.reset.button"), None, false, changed, reset_button_pressed)
        }
        fn search_field(&self, p: &Pal, edit: &TextEdit, capture: &Capture) -> El { search_field::<H>(p, edit, capture) }
        fn leader_section(&self, s: &dyn SettingsHost, p: &Pal, filter: SearchFilter<'_>) -> Option<El> { leader_section::<H>(s, p, filter) }
        fn section_card(&self, p: &Pal, title: &str, rows: &SectionRows<'_>, capture: &Capture, revealed: Option<(&str, bool)>) -> El {
            build_section_card::<H>(p, title, rows, capture, revealed)
        }
    }
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn view_ops::ShortcutsViewOps, p: &Pal) -> El {
    let st = &s.settings_pages().shortcuts;
    let query = st.filter.text.trim().to_owned();
    let Some(cached) = cached_entries_resolved(s) else { return rune::el() };
    let capture = &st.capture;
    let filter = match capture.search_strokes() {
        Some(strokes) if !strokes.is_empty() => SearchFilter::Chords(strokes),
        Some(_) => SearchFilter::None,
        None if !query.is_empty() => SearchFilter::Text(query.as_str()),
        None => SearchFilter::None,
    };
    let reveal = reveal_stamp_resolved(s);
    let pal = pal_key_resolved(p);
    let font_epoch = rune::text::font_epoch();
    let compact = is_compact();
    let changed =
        cached.any_modified || overrides::has_any() || s.settings().terminal_leader_key().is_some();
    let reset = ops.reset_button(p, changed);
    let head = shortcuts_head_frame(p, reset, ops.search_field(p, &st.filter, capture));
    let mut cards = Vec::with_capacity(Section::ALL.len() + 1);
    if let Some(leader_card) = ops.leader_section(s, p, filter) {
        cards.push(leader_card);
    }
    for section in Section::ALL {
        let idx = section_index_resolved(section);
        let (start, end) = cached.sections[idx];
        let rows = filter_section_rows(&cached.entries[start..end], filter);
        if rows.is_empty() {
            continue;
        }
        let (capture_for_section, revealed_in_section) = section_memo_meta(&rows, capture, reveal);
        let title = section.title();
        let version = (
            idx as u8,
            filter,
            capture_for_section,
            revealed_in_section,
            cached.overrides_ver,
            cached.catalog_digest,
            pal,
            font_epoch,
            compact,
            cached.locale,
        );
        cards.push(with_prefixed_key("settings-shortcuts-section-", title, |key| {
            rune::memo(key, version, || {
                ops.section_card(p, title, &rows, capture, revealed_in_section)
            })
        }));
    }
    let empty_query = match filter {
        SearchFilter::None => String::new(),
        SearchFilter::Text(q) => q.to_owned(),
        SearchFilter::Chords(strokes) => label(strokes),
    };
    finish_shortcuts_page(p, head, cards, &empty_query)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    view_inner(s, s, p)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return rune::el() };
    view_inner(s, &view_ops::WasmOps::<H>(std::marker::PhantomData), p)
}
