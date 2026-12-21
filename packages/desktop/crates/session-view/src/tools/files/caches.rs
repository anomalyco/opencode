//! Bounded UI-thread TLS caches for file tool cards (`OPEN_DIFFS`, `CHAINED_DIFFS`,
//! `EDIT_COUNTS`, and `CHAINED_COUNTS`), trimmed on rest, maintenance, and tab close/switch.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use rune_kit::diff::FileDiff;

use super::super::{Call, TEXT_CONTEXT};

type CountsCache = VecDeque<((Box<str>, u64), Option<(u64, u64)>)>;

const OPEN_DIFFS_CAP: usize = 32;
const OPEN_DIFFS_MAX_BYTES: usize = 4 << 20;
const OPEN_DIFFS_MAINT_CAP: usize = 2;
const OPEN_DIFFS_MAINT_BYTES: usize = 512 << 10;
type OpenDiffKey = (Box<str>, u64, Box<str>);

const CHAINED_DIFFS_CAP: usize = 16;
const CHAINED_DIFFS_MAX_BYTES: usize = 2 << 20;
const CHAINED_DIFFS_MAINT_CAP: usize = 2;
const CHAINED_DIFFS_MAINT_BYTES: usize = 512 << 10;
type ChainedDiffKey = (Box<str>, Box<str>, u64);

thread_local! {
    static EDIT_COUNTS: RefCell<CountsCache> = const { RefCell::new(VecDeque::new()) };
    static CHAINED_COUNTS: RefCell<VecDeque<(u64, (u64, u64))>> = const { RefCell::new(VecDeque::new()) };
    static OPEN_DIFFS: RefCell<VecDeque<(OpenDiffKey, usize, Rc<FileDiff>)>> = const { RefCell::new(VecDeque::new()) };
    static OPEN_DIFFS_REST: Cell<bool> = const { Cell::new(false) };
    static CHAINED_DIFFS: RefCell<VecDeque<(ChainedDiffKey, usize, Option<Rc<FileDiff>>)>> = const { RefCell::new(VecDeque::new()) };
    static CHAINED_DIFFS_REST: Cell<bool> = const { Cell::new(false) };
}

fn rest_open_diffs() {
    rest_trim(true);
}

fn trim_chained_diffs(full_rest: bool) {
    CHAINED_DIFFS.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
            cache.shrink_to_fit();
            return;
        }
        // Enforce strict byte cap even for a single entry on maintenance/tab-switch trims.
        cache.retain(|(_, bytes, _)| *bytes <= CHAINED_DIFFS_MAINT_BYTES);
        let mut total: usize = cache.iter().map(|(_, b, _)| *b).fold(0, usize::saturating_add);
        while (cache.len() > CHAINED_DIFFS_MAINT_CAP || total > CHAINED_DIFFS_MAINT_BYTES)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        if cache.is_empty() {
            cache.shrink_to_fit();
        } else if cache.capacity() > cache.len().max(2).saturating_mul(2) {
            let len = cache.len();
            cache.shrink_to(len);
        }
    });
}

fn rest_chained_diffs() {
    trim_chained_diffs(true);
}

pub(in super::super) fn rest_trim(full_rest: bool) {
    super::super::byte_lru_rest_trim(
        &OPEN_DIFFS,
        full_rest,
        OPEN_DIFFS_MAINT_CAP,
        OPEN_DIFFS_MAINT_BYTES,
    );
    trim_chained_diffs(full_rest);
    if full_rest {
        EDIT_COUNTS.with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); });
        CHAINED_COUNTS.with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); });
    }
}

pub(in super::super) fn forget_sessions(session_ids: &[String]) {
    if session_ids.is_empty() {
        return;
    }
    CHAINED_DIFFS.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        let prev = cache.len();
        cache.retain(|((sid, _, _), _, _)| !session_ids.iter().any(|s| s == sid.as_ref()));
        if cache.len() != prev {
            if cache.is_empty() {
                cache.shrink_to_fit();
            } else if cache.capacity() > cache.len().max(2).saturating_mul(2) {
                let len = cache.len();
                cache.shrink_to(len);
            }
        }
    });
    rest_trim(false);
}

pub(in super::super) fn counts_cache_bytes() -> usize {
    let edit = EDIT_COUNTS.with(|c| {
        c.try_borrow().map_or(0, |v| {
            v.iter().fold(
                v.capacity().saturating_mul(std::mem::size_of::<((Box<str>, u64), Option<(u64, u64)>)>()),
                |a, ((id, _), _)| a.saturating_add(id.len()),
            )
        })
    });
    let chained = CHAINED_COUNTS.with(|c| {
        c.try_borrow().map_or(0, |v| {
            v.capacity().saturating_mul(std::mem::size_of::<(u64, (u64, u64))>())
        })
    });
    edit.saturating_add(chained)
}

pub(in super::super) fn open_diffs_cache_bytes() -> usize {
    super::super::byte_lru_cache_bytes(&OPEN_DIFFS)
        .saturating_add(super::super::byte_lru_cache_bytes(&CHAINED_DIFFS))
}

fn file_diff_bytes(fd: &FileDiff) -> usize {
    let hunks = fd.hunks.iter().fold(0usize, |acc, hk| {
        let lines = hk.lines.iter().fold(0usize, |a, l| {
            a.saturating_add(std::mem::size_of_val(l))
                .saturating_add(l.text.len())
                .saturating_add(l.changes.len().saturating_mul(std::mem::size_of::<std::ops::Range<usize>>()))
        });
        acc.saturating_add(std::mem::size_of_val(hk))
            .saturating_add(hk.section.len())
            .saturating_add(lines)
    });
    let side_bytes = |side: rune_kit::diff::Side| {
        fd.text(side).map_or(0, |t| {
            let lines = t.as_bytes().iter().filter(|&&b| b == b'\n').count()
                + usize::from(!t.is_empty() && !t.ends_with('\n'));
            t.len().saturating_add(lines.saturating_mul(std::mem::size_of::<(u32, u32)>()))
        })
    };
    std::mem::size_of_val(fd)
        .saturating_add(hunks)
        .saturating_add(fd.old_path.as_ref().map_or(0, String::len))
        .saturating_add(fd.new_path.as_ref().map_or(0, String::len))
        .saturating_add(side_bytes(rune_kit::diff::Side::Old))
        .saturating_add(side_bytes(rune_kit::diff::Side::New))
}

pub(super) fn cached_edit_counts(c: &Call, path: &str) -> Option<(u64, u64)> {
    let hash = c.summary().input.input_hash;
    super::super::fifo_cache(&EDIT_COUNTS, 64, |(id, h)| *h == hash && id.as_ref() == c.id, || {
        let inp = c.payload.input();
        let counts = match (inp["oldString"].as_str(), inp["newString"].as_str()) {
            (Some(old), Some(new)) => {
                let fd = FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT);
                let (a, d) = (fd.additions() as u64, fd.deletions() as u64);
                (a + d > 0).then_some((a, d))
            }
            _ => None,
        };
        ((c.id.into(), hash), counts)
    })
}

pub(super) fn cached_chained_counts(key: u64, build: impl FnOnce() -> (u64, u64)) -> (u64, u64) {
    super::super::fifo_cache(&CHAINED_COUNTS, 16, |k| *k == key, || (key, build()))
}

pub(in super::super) fn cached_fallback_diff(
    tag: &str,
    hash: u64,
    path: &str,
    build: impl FnOnce() -> FileDiff,
) -> Rc<FileDiff> {
    super::super::byte_lru_cache(
        &OPEN_DIFFS,
        &OPEN_DIFFS_REST,
        rest_open_diffs,
        OPEN_DIFFS_CAP,
        OPEN_DIFFS_MAX_BYTES,
        |(id, h, p)| *h == hash && id.as_ref() == tag && p.as_ref() == path,
        || {
            let fd = build();
            let bytes = tag.len().saturating_add(path.len()).saturating_add(file_diff_bytes(&fd));
            ((tag.into(), hash, path.into()), bytes, Rc::new(fd))
        },
    )
}

pub(super) fn cached_open_input_diff(c: &Call, path: &str) -> Rc<FileDiff> {
    let hash = c.summary().input.input_hash;
    super::super::byte_lru_cache(
        &OPEN_DIFFS,
        &OPEN_DIFFS_REST,
        rest_open_diffs,
        OPEN_DIFFS_CAP,
        OPEN_DIFFS_MAX_BYTES,
        |(id, h, p)| *h == hash && id.as_ref() == c.id && p.as_ref() == path,
        || {
            let inp = c.payload.input();
            let (old, new) = if c.name == "write" {
                ("", inp["content"].as_str().unwrap_or(""))
            } else {
                (inp["oldString"].as_str().unwrap_or(""), inp["newString"].as_str().unwrap_or(""))
            };
            let fd = FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT);
            let bytes = c.id.len().saturating_add(path.len()).saturating_add(file_diff_bytes(&fd));
            ((c.id.into(), hash, path.into()), bytes, Rc::new(fd))
        },
    )
}

/// Memoizes chained multi-edit diffs by `(session_id, path, call_ids_digest)` in a strictly
/// bounded LRU (`<= 2 MiB` hard cap) so open multi-edit file cards reuse the same `Rc<FileDiff>`
/// and hit Tier-1 `Weak<FileDiff>` in `diff_cache::prepare` instead of re-running Myers diffing
/// and dual-hashing on every commit. Single entries exceeding `CHAINED_DIFFS_MAX_BYTES` are
/// returned uncached so the cache never breaches its byte ceiling.
pub(super) fn cached_chained_diff(
    session: &str,
    path: &str,
    digest: u64,
    build: impl FnOnce() -> Option<FileDiff>,
) -> Option<Rc<FileDiff>> {
    CHAINED_DIFFS_REST.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_chained_diffs);
        }
    });
    if let Some(hit) = CHAINED_DIFFS.with_borrow_mut(|cache| {
        let pos = cache
            .iter()
            .position(|((sid, p, d), _, _)| *d == digest && sid.as_ref() == session && p.as_ref() == path)?;
        let entry = cache.remove(pos)?;
        let out = entry.2.clone();
        cache.push_back(entry);
        Some(out)
    }) {
        return hit;
    }
    let fd = build().map(Rc::new);
    let bytes = session
        .len()
        .saturating_add(path.len())
        .saturating_add(fd.as_deref().map_or(0, file_diff_bytes));
    if bytes > CHAINED_DIFFS_MAX_BYTES {
        return fd;
    }
    CHAINED_DIFFS.with_borrow_mut(|cache| {
        let mut total: usize = cache.iter().map(|(_, b, _)| *b).fold(0, usize::saturating_add);
        while (cache.len() >= CHAINED_DIFFS_CAP || total.saturating_add(bytes) > CHAINED_DIFFS_MAX_BYTES)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        cache.push_back(((session.into(), path.into(), digest), bytes, fd.clone()));
    });
    fd
}