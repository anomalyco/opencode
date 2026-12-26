//! Draft tabs as the navigation lists them: which drafts show, their first-line titles, and the
//! narrow untracked `RESTORE` stamp the sidebar's regions key on.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::model::{ListView, NavDraft, SharedSlice, ViewInput};
use crate::{App, Route};

const STAMP_CACHE_CAP: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ComposerLineEntry {
    cell_id: u64,
    version: u64,
    title_hash: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StampKey {
    cells: [(u64, u64); 6],
    parked_ver: u64,
    composer_title: Option<u64>,
    flags: u8,
}

thread_local! {
    static STAMP_CACHE: RefCell<[Option<(StampKey, u64)>; STAMP_CACHE_CAP]> =
        const { RefCell::new([None; STAMP_CACHE_CAP]) };
    static COMPOSER_LINE: RefCell<[Option<ComposerLineEntry>; STAMP_CACHE_CAP]> =
        const { RefCell::new([None; STAMP_CACHE_CAP]) };
    static REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_caches_on_rest() {
    STAMP_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                *cache = [None; STAMP_CACHE_CAP];
            }
        })
        .ok();
    COMPOSER_LINE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                *cache = [None; STAMP_CACHE_CAP];
            }
        })
        .ok();
}

#[inline]
fn ensure_rest_hook() {
    REST_HOOK
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_caches_on_rest);
            }
        })
        .ok();
}

/// Allocation-free 64-bit hash of the first non-empty line's collapsed words (matching
/// `crate::tabs::draft_title`), stopping at the first line break after it so line 2+ edits are
/// never scanned. Every `is_line_break` char is Unicode whitespace, so `None` matches
/// `text.trim().is_empty()`.
fn first_line_title_hash(text: &str) -> Option<u64> {
    let line = text
        .split(opencode_ui::style::is_line_break)
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let mut h = DefaultHasher::new();
    for word in line.split_whitespace() {
        word.hash(&mut h);
    }
    Some(h.finish())
}

fn composer_first_line_hash(s: &App) -> Option<u64> {
    let cell_id = rune::Tracked::id(&s.composer);
    let version = rune::Tracked::version(&s.composer);
    if let Some(hit) = COMPOSER_LINE
        .try_with(|cell| {
            let mut entries = cell.try_borrow_mut().ok()?;
            let idx = entries
                .iter()
                .position(|e| e.is_some_and(|entry| entry.cell_id == cell_id && entry.version == version))?;
            let entry = entries[idx]?;
            if idx != 0 {
                entries[..=idx].rotate_right(1);
            }
            Some(entry.title_hash)
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let title_hash = first_line_title_hash(rune::Tracked::untracked(&s.composer).text.as_str());
    ensure_rest_hook();
    let entry = ComposerLineEntry { cell_id, version, title_hash };
    COMPOSER_LINE
        .try_with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                // Keep one slot per composer cell so typing in one window cannot evict another.
                let slot = entries
                    .iter()
                    .position(|e| e.is_some_and(|prev| prev.cell_id == cell_id))
                    .unwrap_or(STAMP_CACHE_CAP - 1);
                entries[slot] = Some(entry);
                if slot != 0 {
                    entries[..=slot].rotate_right(1);
                }
            }
        })
        .ok();
    title_hash
}

fn composer_holds_untracked(s: &App, r: &crate::restore::Restore, key: &str) -> bool {
    r.shown.as_deref().map_or_else(
        || matches!(rune::Tracked::untracked(&s.route), Route::Session { id, .. } | Route::Draft(id) if id == key),
        |sh| sh == key,
    )
}

fn draft_has_content_with(
    s: &App,
    r: &crate::restore::Restore,
    key: &str,
    held: bool,
    composer_non_empty: impl FnOnce() -> bool,
) -> bool {
    if held {
        let attach = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked());
        return composer_non_empty()
            || !attach.files.is_empty()
            || !attach.paths.is_empty()
            || !attach.context.is_empty()
            || s.kernel.slots.untracked(&crate::quote::QUOTE).any()
            || r.has_any_draft_blobs(key);
    }
    r.drafts.contains_key(key)
        || r.parked.get(key).is_some_and(|p| !p.is_empty())
        || r.has_any_draft_blobs(key)
}

fn draft_has_content_untracked(s: &App, key: &str) -> bool {
    let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
    let held = composer_holds_untracked(s, r, key);
    draft_has_content_with(s, r, key, held, || composer_first_line_hash(s).is_some())
}

fn draft_text_borrowed<'a>(s: &'a App, r: &'a crate::restore::Restore, id: &str) -> Option<&'a str> {
    let held = composer_holds_untracked(s, r, id);
    if held
        && let Some(edit) = s.kernel.slots.untracked(&crate::queue::QUEUE_OPS).edit_any(id)
    {
        return Some(edit.stash.entry.text.as_str()).filter(|t| !t.trim().is_empty());
    }
    if held {
        composer_first_line_hash(s).map(|_| rune::Tracked::untracked(&s.composer).text.as_str())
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

/// Untracked `RESTORE` and live-draft stamp, LRU-memoized on version counters and the cached
/// first-line composer hash with zero allocations: draft-tab presence and first-line titles, so
/// unrelated `restore.persist` writes and line 2+ edits never invalidate the sidebar.
pub(crate) fn drafts_restore_stamp(s: &App) -> u64 {
    let (settings_open, slots) = (s.settings_open(), &s.kernel.slots);
    let r = slots.untracked(&crate::restore::RESTORE);
    let parked_ver = r.parked_drafts_version();
    let read_live = settings_open
        || matches!(rune::Tracked::untracked(&s.route), Route::Draft(_))
        || r.shown.as_deref().is_some_and(|sh| sh.starts_with("draft_"));
    let (live, mut composer_title) = if read_live {
        let attach = s.composer_ext.attach.queue_tracked();
        (
            [
                (rune::Tracked::id(attach), rune::Tracked::version(attach)),
                (slots.cell_id(&crate::quote::QUOTE), slots.version(&crate::quote::QUOTE)),
                (slots.cell_id(&crate::queue::QUEUE_OPS), slots.version(&crate::queue::QUEUE_OPS)),
            ],
            Some(composer_first_line_hash(s)),
        )
    } else {
        ([(0, 0); 3], None)
    };
    let key = StampKey {
        cells: [
            (slots.cell_id(&crate::restore::RESTORE), slots.version(&crate::restore::RESTORE)),
            live[0],
            live[1],
            live[2],
            (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
            (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        ],
        parked_ver,
        composer_title: composer_title.flatten(),
        flags: u8::from(settings_open) | (u8::from(read_live) << 1),
    };
    if let Some(hit) = STAMP_CACHE
        .try_with(|cell| {
            let mut entries = cell.try_borrow_mut().ok()?;
            let idx = entries.iter().position(|e| e.is_some_and(|(k, _)| k == key))?;
            let (_, val) = entries[idx]?;
            if idx != 0 {
                entries[..=idx].rotate_right(1);
            }
            Some(val)
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let mut h = DefaultHasher::new();
    let shown_session_draft = settings_open
        && r.shown.as_deref().is_some_and(|sh| !sh.starts_with("draft_"))
        && composer_title.flatten().is_some();
    (parked_ver, settings_open, shown_session_draft).hash(&mut h);
    for t in rune::Tracked::untracked(&s.tabs).iter().filter(|t| t.is_draft()) {
        let held = composer_holds_untracked(s, r, &t.id);
        let has_content = draft_has_content_with(s, r, &t.id, held, || {
            composer_title.get_or_insert_with(|| composer_first_line_hash(s)).is_some()
        });
        (t.id.as_str(), has_content).hash(&mut h);
        let title_hash = if held {
            match slots.untracked(&crate::queue::QUEUE_OPS).edit_any(&t.id) {
                Some(edit) => first_line_title_hash(&edit.stash.entry.text),
                None => *composer_title.get_or_insert_with(|| composer_first_line_hash(s)),
            }
        } else {
            r.draft_first_line(&t.id).and_then(first_line_title_hash)
        };
        title_hash.hash(&mut h);
    }
    let out = h.finish();
    ensure_rest_hook();
    STAMP_CACHE
        .try_with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries[STAMP_CACHE_CAP - 1] = Some((key, out));
                entries.rotate_right(1);
            }
        })
        .ok();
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

/// Collects `ViewInput.drafts` using `server_included` to filter draft tabs by server, preserving
/// `Tracked` reads inside [`draft_ids`]. Callers inside a tracked region that do not want those
/// subscriptions must wrap the call in `Paused::new()`.
pub(super) fn collect_drafts_with(
    s: &App,
    now: i64,
    mut server_included: impl FnMut(&ServerKey) -> bool,
) -> Vec<NavDraft> {
    let ids = draft_ids(s);
    if ids.is_empty() {
        return Vec::new();
    }
    let mut draft_tabs: FxHashMap<&str, &crate::tabs::Tab> =
        FxHashMap::with_capacity_and_hasher(ids.len(), Default::default());
    for tab in rune::Tracked::untracked(&s.tabs).iter() {
        if tab.is_draft() {
            draft_tabs.entry(tab.id.as_str()).or_insert(tab);
        }
    }
    let mut drafts = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(&t) = draft_tabs.get(id.as_str()) else {
            continue;
        };
        if !server_included(&t.server) {
            continue;
        }
        // Single-line draft preview (`packages/app/src/shell/navigation/source.ts:146`).
        let preview = crate::tabs::draft_title(draft_text_untracked(s, &t.id));
        let project_id = (t.server == *s.checkout.active_untracked())
            .then(|| s.project_at(&t.directory).map(|project| Box::from(project.id.as_str())))
            .flatten();
        let mut key = String::with_capacity("draft:".len() + t.id.len());
        key.push_str("draft:");
        key.push_str(&t.id);
        drafts.push(NavDraft {
            key: key.into_boxed_str(),
            uid: Box::from(t.uid_str()),
            id: id.into_boxed_str(),
            server: t.server.clone(),
            project_id,
            preview: preview.into_boxed_str(),
            updated: now,
        });
    }
    drafts
}

/// Collects only `ViewInput.drafts` (matching `source::collect_input`) without scanning sessions or
/// parked server checkouts. Callers inside a tracked region must wrap this in `Paused::new()`.
fn collect_drafts(s: &App, now: i64) -> Vec<NavDraft> {
    let mut filter = None;
    collect_drafts_with(s, now, |key| {
        filter.get_or_insert_with(|| super::source::ServerFilter::new(s)).includes(key)
    })
}

/// Refreshes only `ViewInput.drafts` and patches `ListView`'s `Drafts` section when only
/// `draft_stamp` changed on the same `Route::Draft`. Returns `None` when the collected drafts are
/// unchanged so the caller reuses `prev_input` and `prev_list` without allocating.
pub(super) fn patch_cached_drafts(
    s: &App,
    prev_input: &ViewInput,
    prev_list: &ListView,
    settings: &NavigationSettings,
) -> Option<(Rc<ViewInput>, Rc<ListView>)> {
    let next_drafts = {
        let _paused = rune::tracked::Paused::new();
        collect_drafts(s, prev_input.now)
    };
    if prev_input.drafts[..] == next_drafts[..] {
        return None;
    }
    if prev_input.drafts.iter().chain(&next_drafts).any(|draft| draft.project_id.is_some()) {
        return None;
    }
    let mut next_input = prev_input.clone();
    next_input.drafts = SharedSlice::from(next_drafts);
    let next_input = Rc::new(next_input);
    let next_list = Rc::new(
        super::view_model::try_patch_drafts(prev_list, &next_input.drafts).unwrap_or_else(|| {
            super::view_model::project(&next_input, settings, Some(prev_list), super::pin_drag::dropped(s))
        }),
    );
    Some((next_input, next_list))
}
