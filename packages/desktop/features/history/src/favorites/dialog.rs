//! Favorite messages dialog (`dialog.favorites`): the open session's saved messages, newest
//! favorite first, narrowed by what's typed. Choosing one jumps to its prompt row; a favorite
//! whose message isn't loaded pages older history back in first (`machine.rs`).

use std::time::Duration;

use opencode_kit::model::Message;
use opencode_search::query::cycle;
use opencode_ui::dialog as dlg;
use opencode_ui::widgets::{DialogSize, dialog_window};
use rune::{Cx, El, Key, KeyEvent, LocalTime, TextEdit, Tx, text};
use rune_theme_opencode::icons as ic;
use session_view::palette::Pal;
use session_view::style::UI;

use super::machine::{Effect, Event, OpenDialog, State};
use super::{FAVORITES_OVERLAY_ID, Favorite, FavoriteRole, FavoritesHost};

/// A row: its saved favorite and the snippet shown.
struct Row {
    favorite: Favorite,
    snippet: String,
}

/// Opens the dialog over the open session (`session.favorites`, disabled without one).
pub fn open(host: &mut dyn FavoritesHost, tx: &mut Tx) -> bool {
    let Some(sid) = host
        .displayed_session_id()
        .or_else(|| host.active_session_id())
        .map(str::to_owned)
    else {
        return false;
    };
    tx.instant();
    super::hydrate(host);
    let was_open = host.favorites().dialog.is_open();
    let prev_restore = host
        .favorites()
        .dialog
        .open_data()
        .is_some_and(|d| d.restore_composer);
    if was_open {
        close(host, false);
    }
    let shell_restore = host.before_favorites_open();
    let restore = if was_open {
        prev_restore
    } else {
        shell_restore
    };
    let return_focus = tx.focused().map(str::to_owned);
    {
        let state = host.favorites_mut();
        state.search = TextEdit::new("");
        state.search.focused = true;
    }
    let server = host.active_server();
    host.on_overlay_opened(FAVORITES_OVERLAY_ID, return_focus);
    step_dialog(
        host,
        Event::Start(OpenDialog {
            server,
            session: sid,
            active: None,
            restore_composer: restore,
        }),
        tx,
    );
    let first = rows(host).first().map(|r| r.favorite.message_id.clone());
    if let Some(open) = host.favorites_mut().dialog.open_data_mut() {
        open.active = first;
    }
    true
}

/// Closes the dialog, notifying `OverlayStack` and restoring composer focus when asked.
pub fn close(host: &mut dyn FavoritesHost, restore_focus: bool) {
    if !host.favorites().dialog.is_open() {
        return;
    }
    let effects = host.favorites_mut().dialog.step(Event::Disposed);
    let restore_composer = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Closed(open) => Some(open.restore_composer),
            _ => None,
        })
        .unwrap_or(false);
    leave(host, restore_focus, restore_composer);
}

fn leave(host: &mut dyn FavoritesHost, restore_focus: bool, restore_composer: bool) {
    {
        let state = host.favorites_mut();
        state.search.focused = false;
        state.search.cancel_composition();
    }
    host.on_overlay_closed(FAVORITES_OVERLAY_ID);
    if restore_focus {
        host.restore_composer_focus(restore_composer);
    }
}

fn step_dialog(host: &mut dyn FavoritesHost, event: Event<OpenDialog>, tx: &mut Tx) {
    let effects = host.favorites_mut().dialog.step(event);
    for effect in effects {
        match effect {
            Effect::OpenLoad { favorite, .. } => {
                host.read_toward_place(&favorite.session_id, tx);
            }
            Effect::Jump { target, open } => {
                leave(host, true, open.restore_composer);
                host.jump_to_favorite(&open.session, &target, tx);
            }
            Effect::Closed(open) => {
                leave(host, false, open.restore_composer);
            }
            Effect::Cancel => {}
        }
    }
}

/// The visible prompt row that shows saved message `favorite`: itself for a user prompt, its
/// stored prompt anchor for an assistant reply, else the nearest earlier visible prompt. `None`
/// when no prompt row is loaded, so the dialog reports it instead of closing without a jump.
fn target_prompt(host: &dyn FavoritesHost, favorite: &Favorite) -> Option<String> {
    let visible = |prompt: &str| host.favorite_target_visible(&favorite.session_id, prompt);
    if favorite.role == FavoriteRole::User {
        return visible(&favorite.message_id).then(|| favorite.message_id.clone());
    }
    if let Some(anchor) = &favorite.anchor_id
        && visible(anchor)
    {
        return Some(anchor.clone());
    }
    let transcript = host.transcript(&favorite.session_id)?;
    let index = transcript
        .messages
        .iter()
        .position(|m| m.id() == favorite.message_id)?;
    transcript.messages[..index].iter().rev().find_map(|m| match m {
        Message::User { id, .. } if visible(id) => Some(id.clone()),
        _ => None,
    })
}

fn contains_message(host: &dyn FavoritesHost, session: &str, message_id: &str) -> bool {
    host.transcript(session)
        .is_some_and(|t| t.messages.iter().any(|m| m.id() == message_id))
}

fn choose(host: &mut dyn FavoritesHost, id: &str, tx: &mut Tx) {
    let Some(open) = host.favorites().dialog.open_data().cloned() else {
        return;
    };
    let Some(favorite) = host
        .favorites()
        .list(open.server.as_str(), &open.session)
        .into_iter()
        .find(|f| f.message_id == id)
    else {
        return;
    };
    tx.instant();
    let loaded = contains_message(host, &open.session, id);
    let target = loaded.then(|| target_prompt(host, &favorite)).flatten();
    let now = host.clock();
    step_dialog(
        host,
        Event::Selected {
            favorite,
            target,
            now,
        },
        tx,
    );
}

/// Key handler while Favorite messages is open: Escape closes, arrows cycle rows, Enter jumps.
pub fn key(host: &mut dyn FavoritesHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.favorites().dialog.is_open() || host.favorites().search.is_composing() {
        return false;
    }
    match ev.key {
        Key::Escape => {
            tx.instant();
            close(host, true);
            true
        }
        Key::Down | Key::Up | Key::Enter if host.favorites().dialog.opening() => true,
        Key::Down | Key::Up if !ev.mods.shift && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt => {
            tx.instant();
            let list = rows(host);
            if !list.is_empty() {
                let current = host
                    .favorites()
                    .dialog
                    .open_data()
                    .and_then(|d| d.active.clone())
                    .and_then(|id| list.iter().position(|r| r.favorite.message_id == id));
                let next = cycle(
                    list.len(),
                    current,
                    if ev.key == Key::Down { 1 } else { -1 },
                );
                let id = list[next].favorite.message_id.clone();
                if next == 0 {
                    tx.scroll_to_y("favorites-scroll", 0.0);
                } else {
                    tx.scroll_into_view_in("favorites-scroll", format!("favorites-row-{id}"));
                }
                if let Some(open) = host.favorites_mut().dialog.open_data_mut() {
                    open.active = Some(id);
                }
            }
            true
        }
        Key::Enter if !ev.mods.shift => {
            let list = rows(host);
            let chosen = host
                .favorites()
                .dialog
                .open_data()
                .and_then(|d| d.active.as_deref())
                .and_then(|id| list.iter().find(|r| r.favorite.message_id == id))
                .or_else(|| list.first())
                .map(|r| r.favorite.message_id.clone());
            if let Some(id) = chosen {
                choose(host, &id, tx);
            }
            true
        }
        _ => false,
    }
}

/// Each frame: a dialog whose session isn't open any more closes, and a favorite being opened
/// lands once the timeline holds its message, or fails when nothing older can be loaded.
pub fn poll(host: &mut dyn FavoritesHost, tx: &mut Tx) -> bool {
    let Some(open) = host.favorites().dialog.open_data().cloned() else {
        return false;
    };
    let server_changed = open.server != host.active_server();
    let displayed = host
        .displayed_session_id()
        .or_else(|| host.active_session_id());
    if server_changed || displayed != Some(open.session.as_str()) {
        close(host, false);
        return true;
    }
    let (attempt, favorite, due) = match &host.favorites().dialog {
        State::Opening {
            attempt,
            favorite,
            due,
            ..
        } => (*attempt, favorite.clone(), *due),
        _ => return false,
    };
    let loaded = contains_message(host, &open.session, &favorite.message_id);
    let event = if loaded {
        match target_prompt(host, &favorite) {
            Some(target) => Event::Opened { attempt, target },
            None => Event::OpenFailed { attempt },
        }
    } else if host.clock() >= due || host.all_pages_loaded(&open.session) {
        Event::OpenFailed { attempt }
    } else {
        host.read_toward_place(&open.session, tx);
        tx.wake_after(Duration::from_millis(100));
        return false;
    };
    step_dialog(host, event, tx);
    true
}

// --- Thin non-generic callback helpers invoked by `view` ---

fn on_query_change(host: &mut dyn FavoritesHost, tx: &mut Tx) {
    tx.instant();
    let first = rows(host).first().map(|r| r.favorite.message_id.clone());
    if let Some(open) = host.favorites_mut().dialog.open_data_mut() {
        open.active = first;
    }
}

fn key_or_shortcut(host: &mut dyn FavoritesHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key(host, ev, tx) || host.handle_shortcut(ev, tx)
}

fn clear_search(host: &mut dyn FavoritesHost, tx: &mut Tx) {
    tx.instant();
    {
        let state = host.favorites_mut();
        state.search = TextEdit::new("");
        state.search.focused = true;
    }
    let first = rows(host).first().map(|r| r.favorite.message_id.clone());
    if let Some(open) = host.favorites_mut().dialog.open_data_mut() {
        open.active = first;
    }
}

fn on_row_hover(host: &mut dyn FavoritesHost, id: &str, inside: bool, tx: &mut Tx) {
    if !host.favorites().dialog.is_open() || host.favorites().dialog.opening() {
        return;
    }
    tx.instant();
    if let Some(open) = host.favorites_mut().dialog.open_data_mut() {
        open.active = inside.then(|| id.to_owned());
    }
}

// --- Display helpers ---

fn role_label(role: FavoriteRole) -> &'static str {
    match role {
        FavoriteRole::User => opencode_i18n::t!("rune.favorites.you"),
        FavoriteRole::Assistant => opencode_i18n::t!("rune.favorites.assistant"),
    }
}

fn rows(host: &dyn FavoritesHost) -> Vec<Row> {
    let Some(open) = host.favorites().dialog.open_data() else {
        return Vec::new();
    };
    let needle = host.favorites().search.text.trim().to_lowercase();
    let needle_chars = needle.chars().count();
    let mut list = host.favorites().list(open.server.as_str(), &open.session);
    list.retain(|favorite| !favorite.text.trim().is_empty());
    list.into_iter()
        .filter_map(|favorite| {
            let line = format!("{}: {}", role_label(favorite.role), favorite.text);
            let words: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
            let words_chars = words.chars().count();
            if needle.is_empty() {
                return Some(Row {
                    favorite,
                    snippet: snippet_window(&words, words_chars, 0, 0),
                });
            }
            let lower = words.to_lowercase();
            if lower.chars().count() != words_chars {
                return None;
            }
            let at_byte = lower.find(needle.as_str())?;
            let at = lower[..at_byte].chars().count();
            Some(Row {
                favorite,
                snippet: snippet_window(&words, words_chars, at, needle_chars),
            })
        })
        .collect()
}

fn snippet_window(words: &str, words_chars: usize, at: usize, needle_chars: usize) -> String {
    let prefix = at.saturating_sub(16);
    let mut start = prefix;
    if prefix > 0 {
        for (offset, c) in words.chars().skip(prefix).take(at - prefix).enumerate() {
            if c == ' ' {
                start = prefix + offset + 1;
                break;
            }
        }
    }
    let end = words_chars.min((start + 90).max(at + needle_chars + 16));
    let byte_start = char_byte_index(words, start);
    let byte_end = byte_start + char_byte_index(&words[byte_start..], end - start);
    let body = &words[byte_start..byte_end];
    let lead = if start > 0 { '…'.len_utf8() } else { 0 };
    let trail = if end < words_chars {
        '…'.len_utf8()
    } else {
        0
    };
    let mut snippet = String::with_capacity(body.len() + lead + trail);
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(body);
    if end < words_chars {
        snippet.push('…');
    }
    snippet
}

fn char_byte_index(s: &str, char_idx: usize) -> usize {
    if s.is_ascii() {
        char_idx.min(s.len())
    } else {
        s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
    }
}

fn relative_time(now: i64, then: i64) -> String {
    let s = (now - then).div_euclid(1000);
    let m = s.div_euclid(60);
    let h = s.div_euclid(3600);
    let d = s.div_euclid(86_400);
    if s < 60 {
        return opencode_i18n::t!("common.time.justNow").into();
    }
    if m < 60 {
        return opencode_i18n::t!("common.time.minutesAgo.short", count = m);
    }
    if h < 24 {
        return opencode_i18n::t!("common.time.hoursAgo.short", count = h);
    }
    if d < 7 {
        return opencode_i18n::t!("common.time.daysAgo.short", count = d);
    }
    let (at, today) = (LocalTime::at(then), LocalTime::at(now));
    let style = if at.year == today.year {
        opencode_i18n::date::Style::MonthDay
    } else {
        opencode_i18n::date::Style::MonthDayYear
    };
    opencode_i18n::date::format(style, session_view::turn_errors::moment(at))
}

fn row_shell(p: &Pal, r: &Row, query: &str, is_active: bool, now_ms: i64) -> El {
    let at = r.favorite.created;
    let time = (at > 0).then(|| {
        let full = opencode_i18n::date::format(
            opencode_i18n::date::Style::MonthDayYearTime,
            session_view::turn_errors::moment(LocalTime::at(at)),
        );
        text(relative_time(now_ms, at))
            .key("time")
            .font(dlg::COMPACT_TIME_STYLE)
            .color(p.muted)
            .help(full)
    });
    let line = dlg::highlight_match(&r.snippet, query, UI, p.text, p.accent)
        .key("text")
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    dlg::compact_option_row(
        p,
        format!("favorites-row-{}", r.favorite.message_id),
        r.snippet.clone(),
        is_active,
        12.0,
    )
    .child(line)
    .children(time)
}

/// Desktop's Jump-to-message dialog shape in `<Dialog size="large" fit>`, with the saved
/// messages under their own title, description and empty states.
pub fn view<H: FavoritesHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> [El; 2] {
    let host: &dyn FavoritesHost = s;
    let win = dialog_window(cx, host.zoom());
    let size = DialogSize::Large;
    let (w, max_h) = (size.width(win[0]), size.height(win[1]));
    let list_rows = rows(host);
    let any = host.favorites().dialog.open_data().is_some_and(|open| {
        !host
            .favorites()
            .list(open.server.as_str(), &open.session)
            .is_empty()
    });
    let opening = host.favorites().dialog.opening();
    let status = host
        .favorites()
        .dialog
        .status()
        .map(|k| opencode_i18n::I18N.text(k));
    let active = host
        .favorites()
        .dialog
        .open_data()
        .and_then(|d| d.active.clone())
        .filter(|id| list_rows.iter().any(|r| r.favorite.message_id == *id));
    let query = host.favorites().search.text.trim().to_owned();
    let typed = !host.favorites().search.text.is_empty();
    let now_ms = host.now_ms();

    let search_input = dlg::compact_search_field(
        &host.favorites().search,
        p,
        "favorites-input",
        opencode_i18n::t!("common.search.placeholder"),
    )
    .label_static(opencode_i18n::t!("rune.favorites.title"))
    .spellcheck(host.spellcheck())
    .on_edit(|s: &mut H| &mut s.favorites_mut().search)
    .on_input_change(|s: &mut H, tx: &mut Tx| on_query_change(s, tx))
    .on_input_key(|s: &mut H, ev, tx| key_or_shortcut(s, ev, tx));
    let clear = (typed && !opening).then(|| {
        dlg::compact_clear_button(p, "favorites-clear", &ic::CLOSE)
            .on_press(|s: &mut H, tx: &mut Tx| clear_search(s, tx))
    });
    let search = dlg::compact_search_row(
        "favorites-field",
        dlg::COMPACT_SEARCH_ROW_WIDE,
        dlg::compact_search_icon(p),
        search_input,
        clear,
    );

    let (list, content_h) = if list_rows.is_empty() {
        let empty = status.unwrap_or(if any {
            opencode_i18n::t!("rune.favorites.noMatches")
        } else {
            opencode_i18n::t!("rune.favorites.empty")
        });
        (
            dlg::compact_empty_results(p, "favorites-results", "favorites-empty", empty),
            dlg::COMPACT_EMPTY_H,
        )
    } else {
        let mut el = dlg::compact_results_col("favorites-results");
        for r in &list_rows {
            let is_active = active.as_deref() == Some(r.favorite.message_id.as_str());
            let (pick, hover_id) = (r.favorite.message_id.clone(), r.favorite.message_id.clone());
            let item = row_shell(p, r, &query, is_active, now_ms)
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
                    on_row_hover(s, &hover_id, inside, tx)
                })
                .on_press(move |s: &mut H, tx: &mut Tx| choose(s, &pick, tx));
            el = el.child(item);
        }
        (el, dlg::compact_rows_height(list_rows.len()))
    };
    let scroll_h = content_h
        .min(max_h - dlg::COMPACT_HEAD_H - dlg::COMPACT_SECTION_H)
        .max(0.0);

    let note = match status {
        Some(note) if !list_rows.is_empty() => note,
        _ => opencode_i18n::t!("rune.favorites.description"),
    };
    let scroll = dlg::compact_listbox_scroll::<H>(
        "favorites-scroll",
        opencode_i18n::t!("rune.favorites.title"),
        p,
        scroll_h,
        list,
    );
    let section = dlg::compact_section_bar(p, "favorites-desc", note, None);
    let card = dlg::CompactCard {
        dialog: "favorites-dialog",
        label: opencode_i18n::t!("rune.favorites.title"),
        search: "favorites-search",
        divider: "favorites-divider",
    };
    let dialog = dlg::compact_dialog_card(
        p,
        card,
        [w, dlg::COMPACT_HEAD_H + dlg::COMPACT_SECTION_H + scroll_h],
        search,
        Some(section),
        scroll,
    )
    .modal(true, |s: &mut H| close(s, true));
    let [scrim, card] = dlg::compact_modal_layer("favorites-scrim", p, size, win, dialog);
    [scrim, card.raise()]
}
