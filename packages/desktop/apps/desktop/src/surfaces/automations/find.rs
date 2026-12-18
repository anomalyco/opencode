//! Searching the automations: what the query matched in a row, and stepping through the rows it
//! left without leaving the search field.

use std::rc::Rc;

use opencode_kit::model::AutomationStatus;
use opencode_ui::palette::Pal;
use rune::{El, Key, KeyEvent, Span, Tx};

use crate::keymap::Bind;
use crate::{App, Route};

use super::AUTOMATIONS;
use super::source::{self, Entry};

/// The words a line of context shows before what matched, and after it.
const BEFORE: usize = 24;
const AFTER: usize = 120;

/// The query as rows are matched against it, trimmed and lowercase; none while the field is empty.
pub(super) fn needle(s: &App) -> Option<String> {
    let query = s.kernel.slots.get(&AUTOMATIONS).query.text.trim();
    (!query.is_empty()).then(|| query.to_lowercase())
}

/// `line`, which draws `words`, with the first place they hold `needle` in the accent.
pub(super) fn marked(line: El, words: &str, needle: Option<&str>, p: &Pal) -> El {
    let Some(needle) = needle else { return line };
    match at(words, needle) {
        Some(start) => line.spans(vec![Span::new(start, start + needle.len()).color(p.accent)]),
        None => line,
    }
}

/// Where `needle`, already lowercase, first is in `words`, when lowercasing them moves no byte.
fn at(words: &str, needle: &str) -> Option<usize> {
    let lower = words.to_lowercase();
    let start = (lower.len() == words.len()).then(|| lower.find(needle)).flatten()?;
    (words.is_char_boundary(start) && words.is_char_boundary(start + needle.len())).then_some(start)
}

/// The characters of a row's line sure to be on screen in the list at its narrowest. A match
/// that ends past them may be cut off with the rest of the line.
const SEEN: usize = 28;

/// What `needle` matched when neither of a row's two lines shows it, as a line of its own with
/// the match's range: the words around it in a name or schedule too long to show it, else in the
/// prompt, code or command, else the session, folder or project that holds it.
pub(super) fn context(s: &App, entry: &Entry, needle: &str) -> Option<(String, (usize, usize))> {
    let title = super::detail::title(entry);
    let mut cut = None;
    for line in [&*title, &*entry.trigger] {
        let Some(start) = at(line, needle) else { continue };
        if line[..start].chars().count() + needle.chars().count() <= SEEN {
            return None;
        }
        cut = cut.or_else(|| Some(excerpt(line, start, needle.len())));
    }
    if cut.is_some() {
        return cut;
    }
    let body = entry.action_body();
    if let Some(start) = at(&body, needle) {
        return Some(excerpt(&body, start, needle.len()));
    }
    let folder = s.tilde(&entry.server, &entry.row.directory);
    [entry.recipient.as_deref(), entry.creator.as_deref(), Some(folder.as_str()), Some(&*entry.project_name), Some(entry.row.directory.as_str())]
        .into_iter()
        .flatten()
        .find_map(|words| at(words, needle).map(|start| (words.to_owned(), (start, start + needle.len()))))
}

/// The words around a match `len` bytes long at `start`, on one line: a few before it, from the
/// start of a word, and what follows. An ellipsis stands for what was cut before them.
fn excerpt(body: &str, start: usize, len: usize) -> (String, (usize, usize)) {
    let mut from = start.saturating_sub(BEFORE);
    while !body.is_char_boundary(from) {
        from += 1;
    }
    if from > 0
        && let Some((i, c)) = body[from..start].char_indices().find(|(_, c)| c.is_whitespace())
    {
        from += i + c.len_utf8();
    }
    let mut to = (start + len + AFTER).min(body.len());
    while !body.is_char_boundary(to) {
        to -= 1;
    }
    let mut line = String::from(if from > 0 { "\u{2026}" } else { "" });
    push_flat(&mut line, &body[from..start]);
    let mark = line.len();
    push_flat(&mut line, &body[start..start + len]);
    let end = line.len();
    push_flat(&mut line, &body[start + len..to]);
    (line, (mark, end))
}

/// Appends `words` with each run of whitespace as one space.
fn push_flat(line: &mut String, words: &str) {
    for c in words.chars() {
        if !c.is_whitespace() {
            line.push(c);
        } else if !line.ends_with(' ') {
            line.push(' ');
        }
    }
}

/// Find on the Automations page puts the caret in its search field with what is there selected,
/// ready to type over.
pub(super) fn shortcut(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if *s.route != Route::Automations || s.settings_open() || !Bind::Find.matches_tx(ev, tx) {
        return false;
    }
    let query = &mut s.kernel.slots.get_mut(&AUTOMATIONS).query;
    query.focused = true;
    let len = query.text.len();
    query.set_selection(0, len);
    tx.instant();
    true
}

/// The search field's keys: Down and Up step through the rows the query left, so the automation
/// beside them follows without the field losing the caret, and Escape clears the query.
pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Down => step(s, 1, tx),
        Key::Up => step(s, -1, tx),
        Key::Escape => clear(s, tx),
        _ => false,
    }
}

fn step(s: &mut App, by: isize, tx: &mut Tx) -> bool {
    let proj = source::projection(s);
    let filtered = source::filtered_entries(s, &proj.entries);
    let st = s.kernel.slots.get(&AUTOMATIONS);
    // The rows on screen: Completed's are there once unfolded, or while a query unfolds them.
    let ended = st.show_done || !st.query.text.trim().is_empty();
    let shown: Vec<&Rc<Entry>> = filtered.iter().copied().filter(|e| ended || e.row.status != AutomationStatus::Done).collect();
    let at = source::selected_entry(s, &filtered).and_then(|cur| shown.iter().position(|e| e.key == cur.key));
    let next = at.map_or(0, |at| at.saturating_add_signed(by).min(shown.len().saturating_sub(1)));
    let Some(target) = shown.get(next) else { return true };
    let (key, row) = (target.key.clone(), target.row_key.to_string());
    tx.instant();
    tx.scroll_to_instant("automations-detail-scroll", 0.0, 0.0);
    super::fit::rewind(tx);
    tx.scroll_into_view_in("automations-sidebar", row);
    s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(key);
    true
}

fn clear(s: &mut App, tx: &mut Tx) -> bool {
    if s.kernel.slots.get(&AUTOMATIONS).query.text.is_empty() {
        return false;
    }
    s.kernel.slots.get_mut(&AUTOMATIONS).query.replace_text("");
    tx.instant();
    // The rows are all back: keep the one that was picked among the matches in view.
    reveal(s, tx);
    true
}

/// Brings the picked automation's row into view in the list.
pub(super) fn reveal(s: &App, tx: &mut Tx) {
    let proj = source::projection(s);
    let filtered = source::filtered_entries(s, &proj.entries);
    if let Some(cur) = source::selected_entry(s, &filtered) {
        tx.scroll_into_view_in("automations-sidebar", cur.row_key.to_string());
    }
}