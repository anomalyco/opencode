//! The Inbox's Drafts group (`inbox.tsx` `drafts`, opencode#65525): which draft tabs it lists,
//! their cards, and the narrow untracked `RESTORE` stamp the sidebar's regions key on.

use super::*;
use crate::popup::{self, Item, Menu};

/// Working, Snoozed and Archived keep the selected row visible even when folded.
pub(super) fn folded_header(s: &App, p: &Pal, order: &Order, group: Group, open: bool, header: El) -> El {
    if open {
        return header;
    }
    let visible = match group {
        Group::Working => order.selected_working,
        Group::Snoozed => order.selected_snoozed,
        Group::Archived => order.selected_archived,
        _ => return header,
    };
    let hidden_draft = order.groups[group as usize].clone().any(|i| {
        let item = &order.rows[i];
        Some(i) != visible && super::super::sidebar::pins::session_has_draft(s, &item.server, &item.id, false)
    });
    if hidden_draft {
        header.description_static(t!("rune.sidebar.unsentDraft")).child(super::super::sidebar::pins::draft_mark_right(p))
    } else {
        header
    }
}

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
/// first non-empty line. Shared with `drafts_restore_stamp`, `draft_card`, and navigation.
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

/// Narrow untracked `RESTORE` stamp for `sidebar::region_inputs`, LRU-memoized on version counters
/// with zero allocations: hashes Inbox disclosures/cutoffs plus draft-tab presence and first-line
/// titles so unrelated `restore.persist` writes never invalidate sidebar regions.
pub(in super::super) fn restore_stamp(s: &App) -> u64 {
    if !s.shows_sidebar() { return 0; }
    drafts_restore_stamp(s)
}

/// Inner untracked `RESTORE` and live-draft stamp without the `shows_sidebar()` guard, shared
/// with sidebar caches queried even while the sidebar is hidden or narrow.
pub(crate) fn drafts_restore_stamp(s: &App) -> u64 {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};
    type Key = ([(u64, u64); 7], u64, u8);
    thread_local! { static CACHE: RefCell<VecDeque<(Key, u64)>> = const { RefCell::new(VecDeque::new()) }; }
    let (is_inbox, settings_open, slots) = (s.nav_surface() == crate::tabs::actions::NavSurface::Inbox, s.settings_open(), &s.kernel.slots);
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
        u8::from(is_inbox) | (u8::from(settings_open) << 1),
    );
    if let Some(hit) = CACHE.with_borrow_mut(|e| { let i = e.iter().position(|(k, _)| *k == key)?; let v = e.remove(i)?; e.push_back(v); Some(v.1) }) {
        return hit;
    }
    let mut h = DefaultHasher::new();
    let shown_session_draft = settings_open
        && r.shown.as_deref().is_some_and(|sh| !sh.starts_with("draft_"))
        && !rune::Tracked::untracked(&s.composer).text.trim().is_empty();
    (parked_ver, settings_open, shown_session_draft).hash(&mut h);
    if is_inbox { (r.inbox, &r.inbox_server_cutoffs).hash(&mut h); }
    for t in rune::Tracked::untracked(&s.tabs).iter().filter(|t| t.is_draft()) {
        (t.id.as_str(), draft_has_content_untracked(s, &t.id)).hash(&mut h);
        hash_draft_title(draft_text_borrowed(s, r, &t.id), &mut h);
    }
    let out = h.finish();
    CACHE.with_borrow_mut(|e| { if e.len() >= 4 { e.pop_front(); } e.push_back((key, out)); });
    out
}

/// The inbox lists sessions, not tabs, so drafts get their own group (`inbox.tsx` `drafts`,
/// opencode#65525): the open draft and every other draft tab still holding words, newest first.
/// Without it a draft left for a session can't be reached again from the inbox.
pub(crate) fn draft_ids(s: &App) -> Vec<String> {
    s.tabs
        .iter()
        .rev()
        .filter(|t| t.is_draft() && s.tab_visible(t) && (matches!(&*s.route, Route::Draft(id) if *id == t.id) || draft_has_content_untracked(s, &t.id)))
        .map(|t| t.id.clone())
        .collect()
}

/// `InboxDraftCard`: the draft's first line (else "New session") with its project's avatar, and
/// the project under it; opens the draft, and its right-click menu discards it. The active draft
/// mounts inside `COMPOSER_EDITOR_REGION.sidebar_draft_region` so first-line edits splice both the
/// title and accessible label without rebuilding the root view; inactive drafts stay plain memoized
/// cards (`ib-{id}`).
pub(super) fn draft_card(s: &App, p: &Pal, tab: &crate::tabs::Tab, pos: usize, size: usize) -> El {
    let selected = matches!(&*s.route, Route::Draft(id) if *id == tab.id);
    // Keep the fixed-height wrapper on both selected and inactive cards so `ib-{id}` keeps one path.
    let wrap = col().key(format!("ib-wrap-{}", tab.id)).w_full().h(CARD_H);
    if selected
        && !s.settings_open()
        && let Some(slot) = s.kernel.slots.try_untracked(&crate::view::COMPOSER_EDITOR_REGION)
    {
        let tab_id = tab.id.clone();
        return wrap.retained(&slot.sidebar_draft_region, move |s: &App, cx: &mut rune::Cx<App>| {
            let p = &crate::view::WindowPalette::sync_retained(s, cx);
            let Some(tab) = s.tab(&tab_id) else {
                return el().key(format!("ib-{tab_id}")).h(CARD_H);
            };
            draft_card_inner(s, p, tab, pos, size, true)
        });
    }
    wrap.child(draft_card_inner(s, p, tab, pos, size, false))
}

fn draft_card_inner(s: &App, p: &Pal, tab: &crate::tabs::Tab, pos: usize, size: usize, record_title: bool) -> El {
    let selected = matches!(&*s.route, Route::Draft(id) if *id == tab.id);
    let project = (tab.server == *crate::servers::runtime::active(s)).then(|| s.project_at(&tab.directory)).flatten();
    let name = project_or_dir(project, &tab.directory);
    let title = crate::tabs::draft_title(draft_text_untracked(s, &tab.id));
    if record_title {
        crate::view::note_draft_title_rendered(s, &tab.id);
    }
    let _ = &*s.appearance_state.icons;
    let project_key = project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons)),
            (tab.id.as_str(), tab.server.as_str(), tab.directory.as_str(), project_key, name.as_str(), title.as_str()),
            (selected, pos, size),
        )
            .hash(&mut h);
        h.finish()
    };
    let mut key_buf = [0u8; 96];
    let total = 3 + tab.id.len();
    let card_key_cow: std::borrow::Cow<'_, str> = if total <= key_buf.len() {
        key_buf[..3].copy_from_slice(b"ib-");
        key_buf[3..total].copy_from_slice(tab.id.as_bytes());
        match std::str::from_utf8(&key_buf[..total]) {
            Ok(k) => std::borrow::Cow::Borrowed(k),
            Err(_) => std::borrow::Cow::Owned(format!("ib-{}", tab.id)),
        }
    } else {
        std::borrow::Cow::Owned(format!("ib-{}", tab.id))
    };
    let card_key: &str = &card_key_cow;
    rune::memo(card_key, row_ver, || {
        let (open, menu) = (tab.uid(), tab.uid());
        let sub = row().key("sub").w_full().h(16.0).pl(24.0).center_y().child(sub_label(p, name.clone()));
        inbox_card_base(s, p, card_key.to_owned(), title, project, &name, selected, selected, None, sub)
            .position_in_set(pos, size)
            .preserve_focus_on_press(true)
            .on_press(move |s: &mut App, tx: &mut Tx| s.select_tab(&open, tx))
            .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                let uid = menu.clone();
                tx.instant();
                popup::open(s, Menu::new(t!("sidebar.inbox.section.drafts")).item(Item::new("discard", t!("sidebar.inbox.discardDraft"))), press, tx, move |s: &mut App, picked, tx| {
                    if picked == Some("discard") {
                        tx.instant();
                        s.close_tab(&uid, tx);
                    }
                });
            })
    })
}
