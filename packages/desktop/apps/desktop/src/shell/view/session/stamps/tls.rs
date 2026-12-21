//! UI-thread TLS stamp caches for [`super`] (`session_chrome_stamp`, `subagent_children_stamp`,
//! `transcript_refs_stamp`, `session_inbox_stamp`, and `with_session_scan`), with shared idle
//! trimming and export-time heap byte attribution.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::num::NonZeroU64;

pub(super) const MEDIA_FILES: u8 = 1 << 0;
pub(super) const MEDIA_MD: u8 = 1 << 1;
pub(super) const MEDIA_VIDEO: u8 = 1 << 2;
pub(super) const MEDIA_GALLERY: u8 = 1 << 3;
const MEDIA_TEXT_ALL: u8 = MEDIA_MD | MEDIA_VIDEO | MEDIA_GALLERY;

const SEEN_LBRACKET: u16 = 1 << 0;
const SEEN_LINK_MARKER: u16 = 1 << 1;
const SEEN_LT: u16 = 1 << 2;
const SEEN_LT_COLON: u16 = 1 << 3;
const SEEN_LT_GT: u16 = 1 << 4;
const SEEN_VIDEO_EXT: u16 = 1 << 5;
const SEEN_TICK: u16 = 1 << 6;
const SEEN_MEDIA_AFTER_TICK: u16 = 1 << 7;
const SEEN_CLOSED_MEDIA: u16 = 1 << 8;
const SEEN_LINK_DEF: u16 = 1 << 9;
/// Longest supported video or inline-media extension (`.jpeg`/`.webp`/`.avif`/`.webm`/`.opus`/`.flac`).
const MAX_MEDIA_EXT_LEN: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ChromeKey {
    pub(super) sessions_structural: (u64, u64),
    pub(super) running: (u64, u64),
    pub(super) stops: (u64, u64),
    pub(super) inboxes: (u64, u64),
    pub(super) starts: (u64, u64),
    pub(super) menus: (u64, u64),
    pub(super) checkout: (u64, u64),
    pub(super) projects: (u64, u64),
    pub(super) new_worktree: (u64, u64),
    pub(super) sandboxes: u64,
    pub(super) source: (u64, u64),
    pub(super) unsent: (u64, u64),
}

pub(super) struct ChromeEntry {
    pub(super) id: String,
    pub(super) key: ChromeKey,
    pub(super) transcript_ver: Option<(u64, u64)>,
    pub(super) reads: rune::Reads,
    pub(super) stamp: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SubagentChildrenKey {
    pub(super) sessions_structural: (u64, u64),
    pub(super) agent_rows: (u64, u64),
    pub(super) tier_gen: u64,
    pub(super) subagent_jobs: u64,
    pub(super) running: (u64, u64),
    pub(super) tiles: bool,
    pub(super) is_fixture: bool,
    pub(super) clock: (bool, bool, u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TranscriptRefsKey {
    pub(super) activity: SubagentChildrenKey,
    pub(super) session_states: (u64, u64),
    pub(super) stops: (u64, u64),
    pub(super) inboxes: (u64, u64),
    pub(super) starts: (u64, u64),
    pub(super) pending: (u64, u64),
    pub(super) source: (u64, u64),
    pub(super) unsent: (u64, u64),
    pub(super) live_t_ver: Option<(u64, u64)>,
}

pub(super) struct SubagentChildrenEntry {
    pub(super) lineage: (u64, u64),
    pub(super) shown: String,
    pub(super) indices: Vec<usize>,
    pub(super) cached_key: Option<SubagentChildrenKey>,
    pub(super) cached_scope: String,
    pub(super) cached_active: String,
    pub(super) cached_t_ver: (u64, u64),
    pub(super) model_less: Vec<(usize, u64)>,
    pub(super) cached_stamp: u64,
}

#[derive(Clone, Copy)]
pub(super) struct TailCursor {
    pub(super) part_idx: u32,
    pub(super) part_gen: u64,
    pub(super) append_epoch: u64,
    pub(super) scanned_bytes: usize,
}

pub(super) struct RefCacheEntry {
    pub(super) t_cell_id: u64,
    pub(super) shown: String,
    pub(super) own_ver: u64,
    pub(super) msg_len: usize,
    pub(super) first_id: String,
    pub(super) overflow: bool,
    pub(super) ids: Vec<String>,
    pub(super) ids_rev: u64,
    pub(super) tail_msg_id: String,
    pub(super) tail_cursors: Vec<TailCursor>,
    pub(super) stamp_key: Option<(u64, TranscriptRefsKey)>,
    pub(super) stamp_scope: String,
    pub(super) stamp_active: String,
    pub(super) cached_stamp: u64,
}

/// Verified append-only media scan cursor for the active streaming `Part::Text` of the tail message.
#[derive(Clone, Copy)]
pub(super) struct MediaTailCursor {
    pub(super) part_idx: usize,
    append_epoch: NonZeroU64,
    scanned_len: usize,
    first_tick: usize,
    seen: u16,
}

#[derive(Default)]
pub(super) struct SessionScanEntry {
    pub(super) t_cell_id: u64,
    pub(super) shown: String,
    pub(super) own_ver: u64,
    pub(super) msg_len: usize,
    pub(super) extras_gen: u64,
    pub(super) files_stamp: u64,
    pub(super) media_flags: u8,
    pub(super) tail_msg_id: String,
    pub(super) tail_part_gens: Vec<u64>,
    pub(super) tail_text: Option<MediaTailCursor>,
    pub(super) follow_shells: Vec<String>,
    pub(super) follow_overflow: bool,
    pub(super) last_follow_ver: u64,
    pub(super) last_follow_hash: u64,
}

thread_local! {
    static CHROME_CACHE: RefCell<VecDeque<ChromeEntry>> = const { RefCell::new(VecDeque::new()) };
    static SUBAGENT_CHILDREN_CACHE: RefCell<VecDeque<SubagentChildrenEntry>> =
        const { RefCell::new(VecDeque::new()) };
    static REF_CACHE: RefCell<VecDeque<RefCacheEntry>> = const { RefCell::new(VecDeque::new()) };
    static INBOX_STAMP_CACHE: RefCell<VecDeque<(u64, u64, String, u64)>> =
        const { RefCell::new(VecDeque::new()) };
    static SESSION_SCAN_CACHE: RefCell<VecDeque<SessionScanEntry>> =
        const { RefCell::new(VecDeque::new()) };
}

pub(super) fn with_chrome_cache<R>(f: impl FnOnce(&VecDeque<ChromeEntry>) -> R) -> R {
    CHROME_CACHE.with_borrow(f)
}

pub(super) fn with_chrome_cache_mut<R>(f: impl FnOnce(&mut VecDeque<ChromeEntry>) -> R) -> R {
    CHROME_CACHE.with_borrow_mut(f)
}

pub(super) fn with_subagent_children_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<SubagentChildrenEntry>) -> R,
) -> R {
    SUBAGENT_CHILDREN_CACHE.with_borrow_mut(f)
}

pub(super) fn with_ref_cache_mut<R>(f: impl FnOnce(&mut VecDeque<RefCacheEntry>) -> R) -> R {
    REF_CACHE.with_borrow_mut(f)
}

pub(super) fn with_inbox_stamp_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<(u64, u64, String, u64)>) -> R,
) -> R {
    INBOX_STAMP_CACHE.with_borrow_mut(f)
}

pub(super) fn with_session_scan_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<SessionScanEntry>) -> R,
) -> R {
    SESSION_SCAN_CACHE.with_borrow_mut(f)
}

fn trim_deque_retain<T>(cell: &RefCell<VecDeque<T>>, mut keep: impl FnMut(&mut T) -> bool) {
    if let Ok(mut q) = cell.try_borrow_mut() {
        q.retain_mut(|entry| keep(entry));
        q.shrink_to_fit();
    }
}

/// Evicts closed-session entries and shrinks excess capacity across session-page stamp TLS tables
/// on single-window idle rest or periodic maintenance while keeping every `keep_ids` session
/// (active route and open desktop tabs) warm so returning to an open tab avoids cold rescans, and
/// releases the sidebar age-width and narrow-chrome text-width `StampCache` allocations.
pub(crate) fn rest_trim(keep_ids: &[&str]) {
    let kept = |sid: &str| keep_ids.contains(&sid);
    CHROME_CACHE.with(|c| trim_deque_retain(c, |e| kept(&e.id)));
    SUBAGENT_CHILDREN_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            e.indices.shrink_to_fit();
            e.cached_scope.shrink_to_fit();
            e.cached_active.shrink_to_fit();
            e.model_less.shrink_to_fit();
            true
        });
    });
    REF_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            if e.ids.capacity() > e.ids.len().saturating_mul(2).saturating_add(8) {
                e.ids.shrink_to_fit();
            }
            if e.tail_cursors.capacity() > e.tail_cursors.len().saturating_mul(2).saturating_add(8)
            {
                e.tail_cursors.shrink_to_fit();
            }
            e.first_id.shrink_to_fit();
            e.stamp_scope.shrink_to_fit();
            e.stamp_active.shrink_to_fit();
            true
        });
    });
    INBOX_STAMP_CACHE.with(|c| trim_deque_retain(c, |(_, _, sid, _)| kept(sid)));
    SESSION_SCAN_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            if e.tail_part_gens.capacity()
                > e.tail_part_gens.len().saturating_mul(2).saturating_add(8)
            {
                e.tail_part_gens.shrink_to_fit();
            }
            if e.follow_shells.capacity()
                > e.follow_shells.len().saturating_mul(2).saturating_add(8)
            {
                e.follow_shells.shrink_to_fit();
            }
            true
        });
    });
    crate::shell::navigation::row::design::clear_age_width_cache();
    crate::shell::view::narrow::clear_text_w_cache();
}

/// Owned heap bytes retained by session-page stamp TLS caches (`chrome`, `subagent_children`,
/// `transcript_refs`, `session_inbox`, and `session_scan`) plus the sidebar age-width and
/// narrow-chrome text-width `StampCache` tables.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let chrome = CHROME_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<ChromeEntry>()),
            |acc, e| acc.saturating_add(e.id.capacity()),
        )
    });
    let subagents = SUBAGENT_CHILDREN_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<SubagentChildrenEntry>()),
            |acc, e| {
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.indices.capacity().saturating_mul(size_of::<usize>()))
                    .saturating_add(e.cached_scope.capacity())
                    .saturating_add(e.cached_active.capacity())
                    .saturating_add(e.model_less.capacity().saturating_mul(size_of::<(usize, u64)>()))
            },
        )
    });
    let refs = REF_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<RefCacheEntry>()),
            |acc, e| {
                let id_strings = e
                    .ids
                    .iter()
                    .fold(0usize, |a, s| a.saturating_add(s.capacity()));
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.ids.capacity().saturating_mul(size_of::<String>()))
                    .saturating_add(id_strings)
                    .saturating_add(e.first_id.capacity())
                    .saturating_add(e.tail_msg_id.capacity())
                    .saturating_add(e.stamp_scope.capacity())
                    .saturating_add(e.stamp_active.capacity())
                    .saturating_add(
                        e.tail_cursors
                            .capacity()
                            .saturating_mul(size_of::<TailCursor>()),
                    )
            },
        )
    });
    let inbox = INBOX_STAMP_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<(u64, u64, String, u64)>()),
            |acc, (_, _, sid, _)| acc.saturating_add(sid.capacity()),
        )
    });
    let scan = SESSION_SCAN_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<SessionScanEntry>()),
            |acc, e| {
                let shell_strings = e
                    .follow_shells
                    .iter()
                    .fold(0usize, |a, s| a.saturating_add(s.capacity()));
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.tail_msg_id.capacity())
                    .saturating_add(
                        e.tail_part_gens
                            .capacity()
                            .saturating_mul(size_of::<u64>()),
                    )
                    .saturating_add(
                        e.follow_shells
                            .capacity()
                            .saturating_mul(size_of::<String>()),
                    )
                    .saturating_add(shell_strings)
            },
        )
    });
    chrome
        .saturating_add(subagents)
        .saturating_add(refs)
        .saturating_add(inbox)
        .saturating_add(scan)
        .saturating_add(crate::shell::navigation::row::design::age_width_cache_bytes())
        .saturating_add(crate::shell::view::narrow::text_w_cache_bytes())
}

pub(super) fn scan_prose_full(text: &opencode_kit::model::ProseText, media_flags: &mut u8) {
    if *media_flags & MEDIA_MD == 0 && (text.may_have_image() || text.may_have_url()) {
        *media_flags |= MEDIA_MD;
    }
    if *media_flags & MEDIA_VIDEO == 0 && text.may_have_video_link() {
        *media_flags |= MEDIA_VIDEO;
    }
    if *media_flags & MEDIA_GALLERY == 0
        && text.may_have_inline_media()
        && text.with_str(session_view::media::parse::has_media_mentions)
    {
        *media_flags |= MEDIA_GALLERY;
    }
}

/// Scans only the newly appended suffix of a proof-verified live `Part::Text` for `MEDIA_MD`,
/// `MEDIA_VIDEO`, and `MEDIA_GALLERY`, falling back to [`scan_prose_full`] for settled slots or
/// whenever no matching append proof exists.
pub(super) fn scan_tail_text(
    text: &opencode_kit::model::ProseText,
    proof: Option<opencode_kit::model::TextAppendProof>,
    part_idx: usize,
    media_flags: &mut u8,
    tail_text: &mut Option<MediaTailCursor>,
) {
    let clear_if_same = |tail: &mut Option<MediaTailCursor>| {
        if tail.is_some_and(|c| c.part_idx == part_idx) {
            *tail = None;
        }
    };
    if *media_flags & MEDIA_TEXT_ALL == MEDIA_TEXT_ALL {
        clear_if_same(tail_text);
        return;
    }
    let Some(live) = (!text.is_settled()).then(|| text.as_live_str()).flatten() else {
        clear_if_same(tail_text);
        scan_prose_full(text, media_flags);
        return;
    };
    let Some(p) = proof.filter(|p| p.prev_len <= live.len()) else {
        clear_if_same(tail_text);
        scan_prose_full(text, media_flags);
        return;
    };
    let (prev_len, mut seen, mut first_tick) = match *tail_text {
        Some(c)
            if c.part_idx == part_idx
                && c.append_epoch == p.epoch
                && live.len() >= c.scanned_len =>
        {
            (c.scanned_len, c.seen, c.first_tick)
        }
        _ => (0, 0, 0),
    };
    if live.len() > prev_len {
        scan_live_media_delta(live, prev_len, &mut seen, &mut first_tick, media_flags);
    }
    *tail_text = if *media_flags & MEDIA_TEXT_ALL == MEDIA_TEXT_ALL {
        None
    } else {
        Some(MediaTailCursor {
            part_idx,
            append_epoch: p.epoch,
            scanned_len: live.len(),
            first_tick,
            seen,
        })
    };
}

fn has_inline_media_ext(tail: &[u8]) -> bool {
    use opencode_kit::path::{
        INLINE_AUDIO_EXTENSIONS, INLINE_IMAGE_EXTENSIONS, INLINE_VIDEO_EXTENSIONS,
    };
    if tail.len() < 3 || !tail[0].is_ascii_alphabetic() {
        return false;
    }
    [
        INLINE_IMAGE_EXTENSIONS.as_slice(),
        INLINE_VIDEO_EXTENSIONS.as_slice(),
        INLINE_AUDIO_EXTENSIONS.as_slice(),
    ]
    .into_iter()
    .flatten()
    .any(|ext| {
        let b = ext.as_bytes();
        tail.get(..b.len()).is_some_and(|h| h.eq_ignore_ascii_case(b))
            && !tail.get(b.len()).is_some_and(u8::is_ascii_alphanumeric)
    })
}

fn scan_live_media_delta(
    s: &str,
    prev_len: usize,
    seen: &mut u16,
    first_tick: &mut usize,
    media_flags: &mut u8,
) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if *media_flags & MEDIA_MD == 0 {
        let md_win = &s[s.floor_char_boundary(prev_len.saturating_sub(2))..];
        if md_win.contains("![") || md_win.contains("://") {
            *media_flags |= MEDIA_MD;
        }
    }
    let want_video = *media_flags & MEDIA_VIDEO == 0;
    let want_gallery = *media_flags & MEDIA_GALLERY == 0;
    if !want_video && !want_gallery {
        return;
    }
    let mut st = *seen;
    if want_video
        && st & SEEN_VIDEO_EXT == 0
        && opencode_kit::path::mentions_video(
            &s[s.floor_char_boundary(prev_len.saturating_sub(MAX_MEDIA_EXT_LEN))..],
        )
    {
        st |= SEEN_VIDEO_EXT;
    }
    if prev_len > 0 && bytes[prev_len - 1] == b']' {
        if want_video && st & SEEN_LBRACKET != 0 && matches!(bytes[prev_len], b'(' | b':') {
            st |= SEEN_LINK_MARKER;
        }
        if want_gallery && bytes[prev_len] == b':' {
            st |= SEEN_LINK_DEF;
        }
    }
    if want_gallery
        && st & SEEN_TICK != 0
        && st & SEEN_MEDIA_AFTER_TICK == 0
        && (prev_len.saturating_sub(MAX_MEDIA_EXT_LEN).max(*first_tick + 1)..prev_len).any(|j| {
            bytes[j] == b'.'
                && bytes[j - 1] != b'`'
                && !bytes[j - 1].is_ascii_whitespace()
                && has_inline_media_ext(&bytes[j + 1..])
        })
    {
        st |= SEEN_MEDIA_AFTER_TICK;
    }
    let mut tick = *first_tick;
    let mut need_gallery_check = false;
    let mut i = prev_len;
    while i < len {
        match bytes[i] {
            b'[' if want_video => st |= SEEN_LBRACKET,
            b']' if (want_video || want_gallery) && i + 1 < len => {
                if want_video && st & SEEN_LBRACKET != 0 && matches!(bytes[i + 1], b'(' | b':') {
                    st |= SEEN_LINK_MARKER;
                }
                if want_gallery && bytes[i + 1] == b':' {
                    st |= SEEN_LINK_DEF;
                }
            }
            b'<' if want_video => st |= SEEN_LT,
            b':' if want_video && st & SEEN_LT != 0 => st |= SEEN_LT_COLON,
            b'>' if want_video && st & SEEN_LT != 0 => st |= SEEN_LT_GT,
            b'`' if want_gallery => {
                if st & SEEN_TICK == 0 {
                    st |= SEEN_TICK;
                    tick = i;
                } else if st & SEEN_MEDIA_AFTER_TICK != 0 {
                    // Stay latched across subsequent backticks so split multi-backtick closers
                    // (e.g. ``photo.png` + `) re-check once the full delimiter run completes.
                    st |= SEEN_CLOSED_MEDIA;
                    need_gallery_check = true;
                }
            }
            b'.' if want_gallery
                && st & SEEN_TICK != 0
                && st & SEEN_MEDIA_AFTER_TICK == 0
                && i > 0
                && bytes[i - 1] != b'`'
                && !bytes[i - 1].is_ascii_whitespace()
                && has_inline_media_ext(&bytes[i + 1..]) =>
            {
                st |= SEEN_MEDIA_AFTER_TICK;
            }
            _ => {}
        }
        i += 1;
    }
    if want_video
        && st & SEEN_LBRACKET != 0
        && st & SEEN_VIDEO_EXT != 0
        && (st & SEEN_LINK_MARKER != 0
            || st & (SEEN_LT_COLON | SEEN_LT_GT) == (SEEN_LT_COLON | SEEN_LT_GT))
    {
        *media_flags |= MEDIA_VIDEO;
    }
    // Re-check on every append once both a backtick-closed media candidate and `]:` exist, since
    // trailing text (e.g. `[r]: /url` + ` extra`) can invalidate a link reference definition.
    if want_gallery && st & SEEN_CLOSED_MEDIA != 0 && st & SEEN_LINK_DEF != 0 {
        need_gallery_check = true;
    }
    if need_gallery_check && session_view::media::parse::has_media_mentions(s) {
        *media_flags |= MEDIA_GALLERY;
    }
    *seen = st;
    *first_tick = tick;
}
