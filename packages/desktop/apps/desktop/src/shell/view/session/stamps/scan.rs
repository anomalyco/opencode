//! Incremental transcript-delta resolution, media-channel scanning, and cross-session reference
//! scanning helpers shared by [`super::transcript_refs_stamp`] and [`super::with_session_scan`].

use std::num::NonZeroU64;

use opencode_kit::model::{
    ColdChunk, Message, ProseText, ReasoningText, TextAppendProof, ToolPart, Transcript,
};

use super::tls::{is_no_gallery, is_no_session_ref, note_no_gallery, note_no_session_ref};

pub(super) const MEDIA_FILES: u8 = 1 << 0;
pub(super) const MEDIA_MD: u8 = 1 << 1;
pub(super) const MEDIA_VIDEO: u8 = 1 << 2;
pub(super) const MEDIA_GALLERY: u8 = 1 << 3;
/// Once both `MEDIA_MD` and `MEDIA_VIDEO` are set, `session_media_content_stamp` already marks
/// `rich = true` regardless of `MEDIA_GALLERY`, so text scanning needs no further bits.
const MEDIA_TEXT_DONE: u8 = MEDIA_MD | MEDIA_VIDEO;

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
const SEEN_LINK_DEF_OPEN: u16 = 1 << 10;
const SEEN_DEF_HAS_DEST: u16 = 1 << 11;
const SEEN_DEF_PAST_NL: u16 = 1 << 12;
const SEEN_DEF_HAS_QUOTE: u16 = 1 << 13;
const SEEN_LINE_HAS_NONWS: u16 = 1 << 14;
const SEEN_DEF_RESET_MASK: u16 = SEEN_DEF_HAS_DEST | SEEN_DEF_PAST_NL | SEEN_DEF_HAS_QUOTE;
/// Longest supported video or inline-media extension (`.jpeg`/`.webp`/`.avif`/`.webm`/`.opus`/`.flac`).
const MAX_MEDIA_EXT_LEN: usize = 4;

const MAX_REF_IDS: usize = 64;
// Covers `@session:ses_` (13 B) + max 32 B id body + preceding UTF-8 boundary char.
const OVERLAP_BYTES: usize = 48;

/// Anchor of the cold-chunk suffix used to detect pure prefix-only cold packing without rescan.
#[derive(Clone, Copy, Default)]
pub(super) struct ColdAnchor {
    len: usize,
    last_ptr: usize,
}

/// Previous scan metadata passed to [`resolve_scan_delta`].
#[derive(Clone, Copy)]
pub(super) struct ScanAnchor<'a> {
    pub(super) own_ver: u64,
    pub(super) msg_len: usize,
    pub(super) first_id: &'a str,
    pub(super) cold: ColdAnchor,
}

/// Verified incremental scan plan for a transcript relative to its prior [`ScanAnchor`].
#[derive(Clone, Copy)]
pub(super) enum ScanDelta {
    /// Wipe cached scan state and rescan `t.messages[0..]`.
    Full,
    /// Pure prefix cold-pack drained `t.messages[..packed]` into `t.cold_chunks()`; the
    /// remaining non-empty hot suffix is unchanged.
    ColdPacked,
    /// `t.messages[..shift]` were purely prepended; `t.messages[from..]` may have changed.
    Incremental { shift: usize, from: usize },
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

fn is_cold_prefix_pack(t: &Transcript, prev: ScanAnchor<'_>, own_ver: u64) -> bool {
    let chunks = t.cold_chunks();
    let Some(added) = chunks.len().checked_sub(prev.cold.len).filter(|&k| k > 0) else {
        return false;
    };
    let Ok(added_u64) = u64::try_from(added) else {
        return false;
    };
    if t.messages.is_empty()
        || prev.first_id.is_empty()
        || own_ver.checked_sub(prev.own_ver) != Some(added_u64)
    {
        return false;
    }
    if prev.cold.len > 0 && chunks[prev.cold.len - 1].ptr_id() != prev.cold.last_ptr {
        return false;
    }
    if chunks[prev.cold.len].first_id() != prev.first_id {
        return false;
    }
    let Some(packed) = chunks[prev.cold.len..]
        .iter()
        .try_fold(0usize, |acc, c| acc.checked_add(c.msg_count()))
        .filter(|&p| p > 0)
    else {
        return false;
    };
    t.messages.len().checked_add(packed) == Some(prev.msg_len)
}

/// Resolves the minimal sound [`ScanDelta`] for `t` given its previous [`ScanAnchor`] and the
/// `(prepended, dirty_from)` report from `App::transcript_change_since`. Fails closed to
/// [`ScanDelta::Full`] on any ambiguity, shrink other than a verified prefix-only cold pack,
/// or missing/unaccounted edit history.
pub(super) fn resolve_scan_delta(
    t: &Transcript,
    prev: ScanAnchor<'_>,
    own_ver: u64,
    change: Option<(usize, usize)>,
) -> ScanDelta {
    let Some((prepended, from)) = change else {
        return ScanDelta::Full;
    };
    if t.messages.len() < prev.msg_len {
        return if prepended == 0 && from == 0 && is_cold_prefix_pack(t, prev, own_ver) {
            ScanDelta::ColdPacked
        } else {
            ScanDelta::Full
        };
    }
    let shift = if prepended > 0
        && from > prepended
        && !prev.first_id.is_empty()
        && t.messages.get(prepended).is_some_and(|m| m.id() == prev.first_id)
        && prev.msg_len.checked_add(prepended).is_some_and(|n| {
            if from == usize::MAX {
                t.messages.len() == n
            } else {
                t.messages.len() >= n
            }
        }) {
        prepended
    } else {
        0
    };
    let from = if shift > 0 || prepended == 0 { from } else { 0 };
    if shift == 0 && from == 0 {
        ScanDelta::Full
    } else {
        ScanDelta::Incremental { shift, from }
    }
}

pub(super) fn update_scan_anchor(t: &Transcript, first_id: &mut String, cold: &mut ColdAnchor) {
    let first = t.messages.first().map_or("", Message::id);
    if first_id.as_str() != first {
        first_id.clear();
        first_id.push_str(first);
    }
    let chunks = t.cold_chunks();
    *cold = ColdAnchor { len: chunks.len(), last_ptr: chunks.last().map_or(0, ColdChunk::ptr_id) };
}

pub(super) fn scan_window_start(text: &str, prev_len: usize) -> usize {
    let mut win = text.floor_char_boundary(prev_len.saturating_sub(OVERLAP_BYTES));
    // Walk back past any ASCII alphanumeric run and `@session:` / `ses_` prefix so an
    // arbitrarily long `@session:ses_<alnum+>` mention is never split across a delta.
    let bytes = text.as_bytes();
    while win > 0 && bytes[win - 1].is_ascii_alphanumeric() {
        win -= 1;
    }
    text.floor_char_boundary(win.saturating_sub(16))
}

pub(super) fn push_ref_id(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, sid: &str) {
    if *overflow || sid.is_empty() || sid == shown || ids.iter().any(|x| x == sid) {
        return;
    }
    if ids.len() >= MAX_REF_IDS {
        *overflow = true;
        ids.clear();
        ids.shrink_to_fit();
    } else {
        ids.push(sid.to_owned());
    }
}

/// Scans `text` for session-ID mentions/chips. Returns `true` when already overflowed or when any
/// non-empty session ID appears (even if it equals `shown` or is already in `ids`), so callers may
/// insert `text` into the session-agnostic negative cache only on `false`.
pub(super) fn scan_ref_text(
    ids: &mut Vec<String>,
    overflow: &mut bool,
    shown: &str,
    text: &str,
) -> bool {
    if *overflow {
        return true;
    }
    if !text.contains("ses_") {
        return false;
    }
    let mut found = false;
    for (_, sid) in opencode_kit::mention::session_tokens(text) {
        if !sid.is_empty() {
            found = true;
            push_ref_id(ids, overflow, shown, sid);
        }
    }
    for (_, sid) in opencode_kit::mention::find_session_ids(text) {
        if !sid.is_empty() {
            found = true;
            push_ref_id(ids, overflow, shown, sid);
        }
    }
    found
}

pub(super) fn scan_prose_refs(
    ids: &mut Vec<String>,
    overflow: &mut bool,
    shown: &str,
    text: &ProseText,
) {
    if *overflow || !text.may_have_session_id() {
        return;
    }
    let key = (text.is_settled() && !text.is_empty()).then(|| (text.content_hash(), text.len()));
    if key.is_some_and(is_no_session_ref) {
        return;
    }
    if !text.with_str(|txt| scan_ref_text(ids, overflow, shown, txt))
        && let Some(k) = key
    {
        note_no_session_ref(k);
    }
}

pub(super) fn scan_reasoning_refs(
    ids: &mut Vec<String>,
    overflow: &mut bool,
    shown: &str,
    text: &ReasoningText,
) {
    if *overflow || !text.may_have_session_id() {
        return;
    }
    let key = (text.is_settled() && !text.is_empty()).then(|| (text.content_hash(), text.len()));
    if key.is_some_and(is_no_session_ref) {
        return;
    }
    // `ReasoningText` has no `with_str` accessor; `as_cow` borrows plain slots and the negative
    // cache skips repeat false-positive decompressions (e.g. `uses_`, `cases_`).
    if !scan_ref_text(ids, overflow, shown, &text.as_cow())
        && let Some(k) = key
    {
        note_no_session_ref(k);
    }
}

pub(super) fn scan_tool_refs(
    ids: &mut Vec<String>,
    overflow: &mut bool,
    shown: &str,
    tool: &ToolPart,
) {
    let sum = tool.payload.summary();
    if let Some(sid) = sum.subagent_session() {
        push_ref_id(ids, overflow, shown, sid);
    } else if let Some(err) = sum.error() {
        scan_ref_text(ids, overflow, shown, err);
    }
}

pub(super) fn scan_prose_full(text: &ProseText, want_gallery: bool, media_flags: &mut u8) {
    if *media_flags & MEDIA_MD == 0 && (text.may_have_image() || text.may_have_url()) {
        *media_flags |= MEDIA_MD;
    }
    if *media_flags & MEDIA_VIDEO == 0 && text.may_have_video_link() {
        *media_flags |= MEDIA_VIDEO;
    }
    if want_gallery
        && *media_flags & (MEDIA_GALLERY | MEDIA_VIDEO) == 0
        && text.may_have_inline_media()
    {
        let key =
            (text.is_settled() && !text.is_empty()).then(|| (text.content_hash(), text.len()));
        if key.is_some_and(is_no_gallery) {
            return;
        }
        if text.with_str(session_view::media::parse::has_media_mentions) {
            *media_flags |= MEDIA_GALLERY;
        } else if let Some(k) = key {
            note_no_gallery(k);
        }
    }
}

/// Scans only the newly appended suffix of a proof-verified live `Part::Text` for `MEDIA_MD`,
/// `MEDIA_VIDEO`, and (when `want_gallery`) `MEDIA_GALLERY`, falling back to [`scan_prose_full`]
/// for settled slots or whenever no matching append proof exists.
pub(super) fn scan_tail_text(
    text: &ProseText,
    proof: Option<TextAppendProof>,
    part_idx: usize,
    want_gallery: bool,
    media_flags: &mut u8,
    tail_text: &mut Option<MediaTailCursor>,
) {
    let clear_if_same = |tail: &mut Option<MediaTailCursor>| {
        if tail.is_some_and(|c| c.part_idx == part_idx) {
            *tail = None;
        }
    };
    if *media_flags & MEDIA_TEXT_DONE == MEDIA_TEXT_DONE {
        clear_if_same(tail_text);
        return;
    }
    let Some(live) = (!text.is_settled()).then(|| text.as_live_str()).flatten() else {
        clear_if_same(tail_text);
        scan_prose_full(text, want_gallery, media_flags);
        return;
    };
    let Some(p) = proof.filter(|p| p.prev_len <= live.len()) else {
        clear_if_same(tail_text);
        scan_prose_full(text, want_gallery, media_flags);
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
        scan_live_media_delta(live, prev_len, want_gallery, &mut seen, &mut first_tick, media_flags);
    }
    *tail_text = if *media_flags & MEDIA_TEXT_DONE == MEDIA_TEXT_DONE {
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
    want_gallery: bool,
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
    let want_gallery = want_gallery && *media_flags & (MEDIA_GALLERY | MEDIA_VIDEO) == 0;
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
    let mut def_colon_at: Option<usize> = None;
    let mut delta_hits_open_def = false;
    let mut delta_has_rparen = false;
    if prev_len > 0 && bytes[prev_len - 1] == b']' {
        if want_video && st & SEEN_LBRACKET != 0 && matches!(bytes[prev_len], b'(' | b':') {
            st |= SEEN_LINK_MARKER;
        }
        if want_gallery && bytes[prev_len] == b':' {
            if st & SEEN_LINK_DEF_OPEN != 0 {
                delta_hits_open_def = true;
            }
            st = (st & !SEEN_DEF_RESET_MASK) | SEEN_LINK_DEF | SEEN_LINK_DEF_OPEN;
            def_colon_at = Some(prev_len);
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
        let b = bytes[i];
        if want_gallery {
            if b == b'\n' {
                if st & SEEN_LINK_DEF_OPEN != 0 {
                    let blank = st & SEEN_LINE_HAS_NONWS == 0;
                    let done = (st & SEEN_DEF_HAS_DEST != 0 && st & SEEN_DEF_HAS_QUOTE == 0)
                        || (st & SEEN_DEF_HAS_DEST == 0 && st & SEEN_DEF_PAST_NL != 0)
                        || blank;
                    if done {
                        st &= !(SEEN_LINK_DEF_OPEN | SEEN_DEF_RESET_MASK);
                    } else {
                        st |= SEEN_DEF_PAST_NL;
                    }
                }
                st &= !SEEN_LINE_HAS_NONWS;
            } else if !matches!(b, b' ' | b'\t' | b'\r') {
                st |= SEEN_LINE_HAS_NONWS;
                let is_def_start = b == b']' && bytes.get(i + 1) == Some(&b':');
                if st & SEEN_LINK_DEF_OPEN != 0 && def_colon_at != Some(i) {
                    delta_hits_open_def = true;
                    if !is_def_start {
                        st |= SEEN_DEF_HAS_DEST;
                        if matches!(b, b'"' | b'\'' | b'(') {
                            st |= SEEN_DEF_HAS_QUOTE;
                        }
                    }
                }
                if b == b')' && st & SEEN_LINK_DEF != 0 {
                    delta_has_rparen = true;
                }
            }
        }
        match b {
            b'[' if want_video => st |= SEEN_LBRACKET,
            b']' if (want_video || want_gallery) && i + 1 < len => {
                if want_video && st & SEEN_LBRACKET != 0 && matches!(bytes[i + 1], b'(' | b':') {
                    st |= SEEN_LINK_MARKER;
                }
                if want_gallery && bytes[i + 1] == b':' {
                    st = (st & !SEEN_DEF_RESET_MASK) | SEEN_LINK_DEF | SEEN_LINK_DEF_OPEN;
                    def_colon_at = Some(i + 1);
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
    // Re-check only while a `]:` link reference definition can still be invalidated by trailing
    // non-whitespace (e.g. `[r]: /url` + ` extra`) or when `)` can close a nested inline link
    // that steals a reference label, rather than re-parsing on every token after it seals.
    if want_gallery
        && st & SEEN_CLOSED_MEDIA != 0
        && (delta_hits_open_def || (st & SEEN_LINK_DEF != 0 && delta_has_rparen))
    {
        need_gallery_check = true;
    }
    if need_gallery_check
        && *media_flags & MEDIA_VIDEO == 0
        && session_view::media::parse::has_media_mentions(s)
    {
        *media_flags |= MEDIA_GALLERY;
    }
    *seen = st;
    *first_tick = tick;
}
