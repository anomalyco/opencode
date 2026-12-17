//! Draft tabs as the navigation lists them: which drafts show, their first-line titles, and the
//! narrow untracked `RESTORE` stamp the sidebar's regions key on.

use crate::{App, Route};

fn composer_holds_untracked(s: &App, r: &crate::restore::Restore, key: &str) -> bool {
    r.shown.as_deref().map_or_else(
        || matches!(rune::Tracked::untracked(&s.route), Route::Session { id, .. } | Route::Draft(id) if id == key),
        |sh| sh == key,
    )
}

fn draft_has_content_untracked(s: &App, key: &str) -> bool {
    let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
    if composer_holds_untracked(s, r, key) {
        let attach = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked());
        return !rune::Tracked::untracked(&s.composer).text.trim().is_empty()
            || !attach.files.is_empty() || !attach.paths.is_empty() || !attach.context.is_empty()
            || s.kernel.slots.untracked(&crate::quote::QUOTE).any()
            || r.has_any_draft_blobs(key);
    }
    r.drafts.contains_key(key)
        || r.parked.get(key).is_some_and(|p| !p.is_empty())
        || r.has_any_draft_blobs(key)
}

fn draft_text_borrowed<'a>(s: &'a App, r: &'a crate::restore::Restore, id: &str) -> Option<&'a str> {
    let held = composer_holds_untracked(s, r, id);
    if held
        && let Some(edit) = s.kernel.slots.untracked(&crate::queue::QUEUE_OPS).edit_any(id)
    {
        return Some(edit.stash.entry.text.as_str()).filter(|t| !t.trim().is_empty());
    }
    if held {
        Some(rune::Tracked::untracked(&s.composer).text.as_str()).filter(|t| !t.trim().is_empty())
    } else {
        r.draft_first_line(id)
    }
}

/// Untracked preview text for `id`: the live composer (or active queue-edit stash) whenever the
/// composer holds `id` (including frame-0 unhydrated `Route::Draft`), else the parked draft's
/// first non-empty line. Shared with `drafts_restore_stamp` and the rows.
pub(crate) fn draft_text_untracked<'a>(s: &'a App, id: &str) -> Option<&'a str> {
    draft_text_borrowed(s, s.kernel.slots.untracked(&crate::restore::RESTORE), id)
}

fn hash_draft_title(raw: Option<&str>, h: &mut std::hash::DefaultHasher) {
    use std::hash::Hash;
    let first = raw.and_then(|text| text.split(opencode_ui::style::is_line_break).map(str::trim).find(|l| !l.is_empty()));
    first.is_some().hash(h);
    if let Some(line) = first {
        for word in line.split_whitespace() { word.hash(h); }
    }
}

/// Untracked `RESTORE` and live-draft stamp, LRU-memoized on version counters with zero
/// allocations: draft-tab presence and first-line titles, so unrelated `restore.persist` writes
/// never invalidate the sidebar.
pub(crate) fn drafts_restore_stamp(s: &App) -> u64 {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};
    type Key = ([(u64, u64); 7], u64, u8);
    thread_local! { static CACHE: RefCell<VecDeque<(Key, u64)>> = const { RefCell::new(VecDeque::new()) }; }
    let (settings_open, slots) = (s.settings_open(), &s.kernel.slots);
    let r = slots.untracked(&crate::restore::RESTORE);
    let parked_ver = r.parked_drafts_version();
    let read_live = settings_open
        || matches!(rune::Tracked::untracked(&s.route), Route::Draft(_))
        || r.shown.as_deref().is_some_and(|sh| sh.starts_with("draft_"));
    let live = if read_live {
        [
            (rune::Tracked::id(&s.composer), rune::Tracked::version(&s.composer)),
            (rune::Tracked::id(s.composer_ext.attach.queue_tracked()), rune::Tracked::version(s.composer_ext.attach.queue_tracked())),
            (slots.cell_id(&crate::quote::QUOTE), slots.version(&crate::quote::QUOTE)),
            (slots.cell_id(&crate::queue::QUEUE_OPS), slots.version(&crate::queue::QUEUE_OPS)),
        ]
    } else {
        [(0, 0); 4]
    };
    let key: Key = (
        [
            (slots.cell_id(&crate::restore::RESTORE), slots.version(&crate::restore::RESTORE)),
            live[0], live[1], live[2], live[3],
            (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
            (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        ],
        parked_ver,
        u8::from(settings_open),
    );
    if let Some(hit) = CACHE.with_borrow_mut(|e| { let i = e.iter().position(|(k, _)| *k == key)?; let v = e.remove(i)?; e.push_back(v); Some(v.1) }) {
        return hit;
    }
    let mut h = DefaultHasher::new();
    let shown_session_draft = settings_open
        && r.shown.as_deref().is_some_and(|sh| !sh.starts_with("draft_"))
        && !rune::Tracked::untracked(&s.composer).text.trim().is_empty();
    (parked_ver, settings_open, shown_session_draft).hash(&mut h);
    for t in rune::Tracked::untracked(&s.tabs).iter().filter(|t| t.is_draft()) {
        (t.id.as_str(), draft_has_content_untracked(s, &t.id)).hash(&mut h);
        hash_draft_title(draft_text_borrowed(s, r, &t.id), &mut h);
    }
    let out = h.finish();
    CACHE.with_borrow_mut(|e| { if e.len() >= 4 { e.pop_front(); } e.push_back((key, out)); });
    out
}

/// The Sidebar lists sessions, not tabs, so drafts get their own section (`inbox.tsx` `drafts`,
/// opencode#65525): the open draft and every other draft tab still holding words, newest first.
pub(crate) fn draft_ids(s: &App) -> Vec<String> {
    s.tabs
        .iter()
        .rev()
        .filter(|t| t.is_draft() && s.tab_visible(t) && (matches!(&*s.route, Route::Draft(id) if *id == t.id) || draft_has_content_untracked(s, &t.id)))
        .map(|t| t.id.clone())
        .collect()
}

/// A stale close trigger must never close a saved session after the draft was sent.
pub(crate) fn close(s: &mut App, uid: &str, tx: &mut rune::Tx) {
    if !s.settings.new_navigation.enabled || !s.tabs.iter().any(|tab| tab.is_draft() && tab.uid_eq(uid)) {
        return;
    }
    let keyboard = tx.by_keys() || tx.focus_visible();
    let next = keyboard.then(|| super::archive::next_after_removal(&super::cached_view(s).1, uid)).flatten();
    s.close_tab(uid, tx);
    if keyboard {
        super::row_actions::recover_focus(s, next.as_deref(), tx);
    }
    tx.announce(opencode_i18n::t!("rune.undo.draftClosed"), rune::LiveRegion::Polite);
}
