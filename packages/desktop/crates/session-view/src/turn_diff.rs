//! Changed files (Settings › Preferences › Timeline, `session-timeline-row.tsx`'s `TurnDiff`):
//! once a run ends, the files it changed, under "N Changed files" and the sum of their lines
//! added and removed, as the patch renderer's card of files, each opening to its diff. The host
//! loads the run's diff (`TimelineHost::turn_diff`); until then the header shows alone, and a
//! failure says Diff unavailable beside Retry. Past five files, Show all and Show less.

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, StrictLenientString, lenient_arms, strict_drain_map,
    strict_drain_seq,
};
use rune::{El, TextStyle, col, row, text};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;

const FLAG_ADD_NUM: u8 = 1 << 0;
const FLAG_DEL_NUM: u8 = 1 << 1;
const FLAG_ADD_U64: u8 = 1 << 2;
const FLAG_DEL_U64: u8 = 1 << 3;

/// Status of one file entry in `GET /api/session/:id/diff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TurnDiffStatus {
    Added,
    Deleted,
    Modified,
    /// Present in JSON with another status string (retained for count/header totals).
    Other,
}

/// Compact typed `FileDiff.Info` storing only the five fields read by [`crate::turn_diff`] and
/// `tools::files::shut_files` (`file`, `status`, `additions`, `deletions`, `patch`), replacing
/// per-file `serde_json::Value` `IndexMap` maps (`~1,050 B` -> `56 B` inline).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TurnDiffFile {
    pub file: Option<Box<str>>,
    patch: Option<Box<str>>,
    pub additions: u64,
    pub deletions: u64,
    patch_hash: u32,
    pub status: Option<TurnDiffStatus>,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<TurnDiffFile>() <= 56);

impl TurnDiffFile {
    const fn empty() -> Self {
        Self { file: None, patch: None, additions: 0, deletions: 0, patch_hash: 0, status: None, flags: 0 }
    }

    fn parse_status(s: &str) -> TurnDiffStatus {
        match s {
            "added" => TurnDiffStatus::Added,
            "deleted" => TurnDiffStatus::Deleted,
            "modified" => TurnDiffStatus::Modified,
            _ => TurnDiffStatus::Other,
        }
    }

    fn hash_patch(patch: Option<&str>) -> u32 {
        patch.map_or(0, |p| {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            p.hash(&mut h);
            let v = h.finish();
            (v ^ (v >> 32)) as u32
        })
    }

    /// Streams `GET /api/session/:id/diff` JSON bytes (`[...]` or `{"data":[...]}`) directly into
    /// compact typed [`TurnDiffFile`] entries without building a `serde_json::Value` DOM or
    /// allocating unused `before`/`after` bodies.
    pub fn parse_json_bytes(bytes: &[u8]) -> Result<Box<[Self]>, String> {
        let WireTurnDiffList(list) = opencode_kit::json::from_slice(bytes).map_err(|e| e.to_string())?;
        list.ok_or_else(|| "missing turn diff array".to_owned())
    }

    /// Borrowed unified diff patch text, kept read-only so `patch_hash` stays sound by construction.
    #[inline]
    pub fn patch(&self) -> Option<&str> {
        self.patch.as_deref()
    }

    /// Approximate heap bytes owned by this file's boxed strings (excluding inline `size_of`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.file.as_ref().map_or(0, |s| s.len()).saturating_add(self.patch.as_ref().map_or(0, |s| s.len()))
    }

    /// Numeric `additions` count when present in JSON (`rules::count`, matching `changedFileDiff`).
    #[inline]
    pub fn additions_count(&self) -> Option<u64> {
        (self.flags & FLAG_ADD_NUM != 0).then_some(self.additions)
    }

    /// Numeric `deletions` count when present in JSON (`rules::count`, matching `changedFileDiff`).
    #[inline]
    pub fn deletions_count(&self) -> Option<u64> {
        (self.flags & FLAG_DEL_NUM != 0).then_some(self.deletions)
    }

    /// Unsigned integer `additions` used in the run header sum (`f["additions"].as_u64().unwrap_or(0)`).
    #[inline]
    pub fn header_additions(&self) -> u64 {
        if self.flags & FLAG_ADD_U64 != 0 { self.additions } else { 0 }
    }

    /// Unsigned integer `deletions` used in the run header sum (`f["deletions"].as_u64().unwrap_or(0)`).
    #[inline]
    pub fn header_deletions(&self) -> u64 {
        if self.flags & FLAG_DEL_U64 != 0 { self.deletions } else { 0 }
    }

    /// Whether this entry qualifies as a changed-file row (`tools::files::changed`).
    #[inline]
    pub(crate) fn is_changed(&self) -> bool {
        let Some((additions, deletions)) = self.additions_count().zip(self.deletions_count()) else {
            return false;
        };
        self.file.as_deref().is_some_and(|p| !p.is_empty())
            && self.patch().is_some()
            && matches!(
                self.status,
                Some(TurnDiffStatus::Added | TurnDiffStatus::Deleted | TurnDiffStatus::Modified)
            )
            && (additions > 0 || deletions > 0)
    }
}

/// Strictly validating numeric diff-line counter: records `(rules::count, is_u64)` for JSON
/// numbers and drains non-numbers into `None`.
struct WireDiffCount(Option<(u64, bool)>);

impl<'de> Deserialize<'de> for WireDiffCount {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireDiffCount;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<WireDiffCount, E> {
                Ok(WireDiffCount(None))
            }
            fn visit_none<E: de::Error>(self) -> Result<WireDiffCount, E> {
                Ok(WireDiffCount(None))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<WireDiffCount, E> {
                Ok(WireDiffCount(None))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<WireDiffCount, E> {
                Ok(WireDiffCount(None))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<WireDiffCount, E> {
                Ok(WireDiffCount(Some((v, true))))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<WireDiffCount, E> {
                let count = u64::try_from(v).unwrap_or(0);
                Ok(WireDiffCount(Some((count, v >= 0))))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<WireDiffCount, E> {
                let count = if v.is_finite() && v >= 0.0 { v as u64 } else { 0 };
                Ok(WireDiffCount(Some((count, false))))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireDiffCount, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireDiffCount(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireDiffCount, A::Error> {
                strict_drain_map(map)?;
                Ok(WireDiffCount(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireTurnDiffFile(TurnDiffFile);

impl<'de> Deserialize<'de> for WireTurnDiffFile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireTurnDiffFile, WireTurnDiffFile(TurnDiffFile::empty()));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireTurnDiffFile, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireTurnDiffFile(TurnDiffFile::empty()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireTurnDiffFile, A::Error> {
                let mut file: Option<Box<str>> = None;
                let mut patch: Option<Box<str>> = None;
                let mut status: Option<TurnDiffStatus> = None;
                let mut additions: Option<(u64, bool)> = None;
                let mut deletions: Option<(u64, bool)> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "file" => file = map.next_value::<StrictLenientString>()?.0.map(String::into_boxed_str),
                        "patch" => patch = map.next_value::<StrictLenientString>()?.0.map(String::into_boxed_str),
                        "status" => status = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().map(TurnDiffFile::parse_status),
                        "additions" => additions = map.next_value::<WireDiffCount>()?.0,
                        "deletions" => deletions = map.next_value::<WireDiffCount>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let mut flags = 0u8;
                let additions = match additions {
                    Some((n, is_u64)) => {
                        flags |= FLAG_ADD_NUM;
                        if is_u64 {
                            flags |= FLAG_ADD_U64;
                        }
                        n
                    }
                    None => 0,
                };
                let deletions = match deletions {
                    Some((n, is_u64)) => {
                        flags |= FLAG_DEL_NUM;
                        if is_u64 {
                            flags |= FLAG_DEL_U64;
                        }
                        n
                    }
                    None => 0,
                };
                let patch_hash = TurnDiffFile::hash_patch(patch.as_deref());
                Ok(WireTurnDiffFile(TurnDiffFile { file, patch, additions, deletions, patch_hash, status, flags }))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireTurnDiffSeq(Option<Box<[TurnDiffFile]>>);

impl<'de> Deserialize<'de> for WireTurnDiffSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireTurnDiffSeq, WireTurnDiffSeq(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireTurnDiffSeq, A::Error> {
                strict_drain_map(map)?;
                Ok(WireTurnDiffSeq(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireTurnDiffSeq, A::Error> {
                let mut out = Vec::new();
                while let Some(WireTurnDiffFile(entry)) = seq.next_element()? {
                    out.push(entry);
                }
                Ok(WireTurnDiffSeq(Some(out.into_boxed_slice())))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireTurnDiffList(Option<Box<[TurnDiffFile]>>);

impl<'de> Deserialize<'de> for WireTurnDiffList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireTurnDiffList, WireTurnDiffList(None));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireTurnDiffList, A::Error> {
                let mut out = Vec::new();
                while let Some(WireTurnDiffFile(entry)) = seq.next_element()? {
                    out.push(entry);
                }
                Ok(WireTurnDiffList(Some(out.into_boxed_slice())))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireTurnDiffList, A::Error> {
                let mut data = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        data = map.next_value::<WireTurnDiffSeq>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(WireTurnDiffList(data))
            }
        }
        d.deserialize_any(V)
    }
}

/// What the host has of a run's diff.
pub enum State<'a> {
    Loading,
    /// The server's `FileDiff.Info` list in compact typed form.
    Ready(&'a [TurnDiffFile]),
    Failed,
}

/// How many files show until Show all (`turnDiffFileLimit`).
const LIMIT: usize = 5;
/// Inline capacity for counting distinct changed paths without heap allocation.
const INLINE_SEEN: usize = 32;
/// "N Changed files": 14 at 530, tabular (`text-14-medium`).
const TITLE: TextStyle = TextStyle::new(14.0, 530.0).lh(21.0);
/// Retry and Show all: 14 at 440 in the accent.
const ACTION: TextStyle = TextStyle::new(14.0, 440.0).lh(21.0);
/// `diff-changes` compact: 11 at 440, 0.05 tracking, on one line.
const COUNT: TextStyle = TextStyle::new(11.0, 440.0).lh(11.0).tracking(0.05);
/// Diff unavailable: 13 at 440 on the compact line.
const NOTE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

/// Order-independent stamp of expanded diff-gap disclosures under one `TurnDiff` row (`id`).
pub(crate) fn gap_stamp(expanded: &crate::disclosure::Disclosures, session: &str, id: &str) -> u64 {
    expanded.stamp_matching(|k| {
        k.strip_prefix(crate::disclosure::DIFF_GAP_PREFIX)
            .and_then(|r| r.strip_prefix(session))
            .and_then(|r| r.strip_prefix(":tool:turn-diff-"))
            .and_then(|r| r.strip_prefix(id))
            .is_some_and(|r| r.starts_with('/'))
    })
}

struct ChangedSummary<'a> {
    unique: usize,
    adds: u64,
    dels: u64,
    first: [&'a str; LIMIT],
    first_len: usize,
    /// Index just past the last changed entry whose path belongs to `first_paths()`.
    first_end: usize,
    /// Whether a changed entry outside `first_paths()` appeared before `first_end`.
    first_split: bool,
}

impl<'a> ChangedSummary<'a> {
    fn first_paths(&self) -> &[&'a str] {
        &self.first[..self.first_len]
    }

    fn includes_first(&self, f: &TurnDiffFile) -> bool {
        f.is_changed() && f.file.as_deref().is_some_and(|p| self.first_paths().contains(&p))
    }
}

fn summarize_changed(files: &[TurnDiffFile]) -> ChangedSummary<'_> {
    let mut seen = [""; INLINE_SEEN];
    let mut seen_len = 0usize;
    let mut extra: Option<rustc_hash::FxHashSet<&str>> = None;
    let mut first = [""; LIMIT];
    let mut first_len = 0usize;
    let mut first_end = 0usize;
    let mut first_split = false;
    let mut saw_other = false;
    let mut adds = 0u64;
    let mut dels = 0u64;

    for (idx, f) in files.iter().enumerate() {
        if !f.is_changed() {
            continue;
        }
        let Some(path) = f.file.as_deref() else {
            continue;
        };
        adds = adds.saturating_add(f.header_additions());
        dels = dels.saturating_add(f.header_deletions());
        if first[..first_len].contains(&path) {
            first_end = idx + 1;
            if saw_other {
                first_split = true;
            }
            continue;
        }
        if first_len < LIMIT {
            first[first_len] = path;
            first_len += 1;
            first_end = idx + 1;
            if seen_len < INLINE_SEEN {
                seen[seen_len] = path;
                seen_len += 1;
            }
            continue;
        }
        saw_other = true;
        if seen[..seen_len].contains(&path) {
            continue;
        }
        if seen_len < INLINE_SEEN {
            seen[seen_len] = path;
            seen_len += 1;
        } else {
            extra.get_or_insert_with(rustc_hash::FxHashSet::default).insert(path);
        }
    }

    let unique = seen_len + extra.as_ref().map_or(0, rustc_hash::FxHashSet::len);
    ChangedSummary { unique, adds, dels, first, first_len, first_end, first_split }
}

/// Content stamp of a [`State`] for `RowContent::TurnDiff` memoization (allocation-free up to
/// `INLINE_SEEN` unique changed paths).
pub(crate) fn state_stamp(state: &State<'_>, all_or_shutting: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    match state {
        State::Loading => 0u8.hash(&mut h),
        State::Failed => 1u8.hash(&mut h),
        State::Ready(d) => {
            let summary = summarize_changed(d);
            // The header totals additions and deletions across all changed files even when collapsed.
            (2u8, summary.unique, summary.adds, summary.dels).hash(&mut h);
            let include_all = all_or_shutting || summary.unique <= LIMIT;
            let scan = if include_all { *d } else { &d[..summary.first_end] };
            let mut shown_len = 0usize;
            for f in scan {
                let keep = if include_all { f.is_changed() } else { summary.includes_first(f) };
                if !keep {
                    continue;
                }
                shown_len += 1;
                (
                    f.file.as_deref(),
                    f.status,
                    f.additions_count(),
                    f.deletions_count(),
                    f.patch.as_deref().map(str::len),
                    f.patch_hash,
                )
                    .hash(&mut h);
            }
            shown_len.hash(&mut h);
        }
    }
    h.finish()
}

/// The run that ended at message `id`, from prompt `from`, which changed `files`, `pt` under
/// the row above.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, from: &str, files: &[String], pt: f32) -> El {
    let state = s.turn_diff(session, from);
    view_state(s, p, session, id, from, files, pt, state)
}

struct ViewStateArgs<'a> {
    session: &'a str,
    id: &'a str,
    from: &'a str,
    files: &'a [String],
    pt: f32,
    state: State<'a>,
}

struct ShutFilesArgs<'a> {
    session: &'a str,
    call_id: &'a str,
    sticky: f32,
    shutting_closed: bool,
}

mod ops {
    use rune::{El, Tx};

    use super::{LIMIT, ShutFilesArgs, TurnDiffFile};
    use crate::TimelineHost;
    use crate::palette::Pal;

    pub(super) trait TurnDiffOps: 'static {
        fn is_shutting(&self, key: &str) -> bool;
        fn expanded_contains(&self, key: &str) -> bool;
        fn wire_retry(&self, el: El, session: String, from: String) -> El;
        fn wire_toggle(&self, el: El, show_all: String, fold_key: String) -> El;
        fn shut_files(&self, p: &Pal, a: ShutFilesArgs<'_>, slice: &[TurnDiffFile]) -> El;
    }

    const _: Option<&dyn TurnDiffOps> = None;

    impl<S: TimelineHost> TurnDiffOps for S {
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn expanded_contains(&self, key: &str) -> bool { <S as TimelineHost>::expanded(self).contains(key) }
        fn wire_retry(&self, el: El, session: String, from: String) -> El {
            el.on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                s.retry_turn_diff(&session, &from);
            })
        }
        fn wire_toggle(&self, el: El, show_all: String, fold_key: String) -> El {
            el.on_press(move |s: &mut S, tx: &mut Tx| {
                crate::disclosure::press_fold(s, tx, &show_all, &fold_key, &fold_key, 0.0);
            })
        }
        fn shut_files(&self, p: &Pal, a: ShutFilesArgs<'_>, slice: &[TurnDiffFile]) -> El {
            let cx = crate::tools::Ctx { session: a.session, live: false, sticky: a.sticky };
            crate::tools::shut_files(self, p, cx, a.call_id, slice, LIMIT, a.shutting_closed)
        }
    }
}

#[inline(never)]
fn view_state_inner(s: &dyn ops::TurnDiffOps, p: &Pal, a: ViewStateArgs<'_>) -> El {
    let ViewStateArgs { session, id, from, files, pt, state } = a;
    let ready = match state {
        State::Ready(d) => Some((d, summarize_changed(d))),
        State::Loading | State::Failed => None,
    };
    let count = ready.as_ref().map_or(files.len(), |(_, summary)| summary.unique);
    if count == 0 {
        return col();
    }
    let show_all = format!("turn-diff:{id}");
    // Owned for the Show all press below: the handler outlives this frame.
    let fold_key = format!("td-{id}");
    // Shutting, the button says "Show all" at once while the files past the first five stay
    // listed under the row's clip, their height dropped so the row springs to five from the press.
    let shutting = s.is_shutting(&show_all);
    let all = s.expanded_contains(&show_all);
    let failed = matches!(state, State::Failed);
    let (adds, dels) = ready.as_ref().map_or((0, 0), |(_, summary)| (summary.adds, summary.dels));
    let mut head = row().key("turn-diff-head").w_full().h(24.0).gap(8.0).center_y()
        .child(text(opencode_i18n::plural!("ui.sessionTurn.diffs.changed", count)).font(TITLE.features("'tnum' 1")).color(p.text));
    if adds > 0 || dels > 0 {
        head = head.child(row().key("changes").gap(8.0).center_y()
            .child(rune::el::text_fmt(format_args!("+{adds}")).dir(rune::Direction::Ltr).font(COUNT).color(p.success))
            .child(rune::el::text_fmt(format_args!("-{dels}")).dir(rune::Direction::Ltr).font(COUNT).color(p.danger)));
    }
    if failed {
        head = head.child(text(opencode_i18n::t!("ui.sessionTurn.diffs.failed")).key("turn-diff-error").font(NOTE).color(p.faint).truncate().shrink().min_w(0.0));
    }
    let overflow = ready.as_ref().is_some_and(|(_, summary)| summary.unique > LIMIT);
    if failed || overflow {
        let retry = failed.then(|| {
            let b = text(opencode_i18n::t!("ui.sessionTurn.diffs.retry")).key("turn-diff-retry").role("button").label_static(opencode_i18n::t!("ui.sessionTurn.diffs.retry")).font(ACTION).color(p.accent).radius(4.0).focus_default(p);
            s.wire_retry(b, session.to_owned(), from.to_owned())
        });
        let more = overflow.then(|| {
            let b = text(if all { opencode_i18n::t!("ui.sessionTurn.diffs.showLess") } else { opencode_i18n::t!("ui.sessionTurn.diffs.showAll") }).key("turn-diff-all").role("button").font(ACTION).color(p.accent).radius(4.0).focus_default(p);
            s.wire_toggle(b, show_all, fold_key)
        });
        head = head.child(rune::spacer()).child(row().gap(12.0).center_y().children(retry).children(more));
    }
    let mut c = col().key("session-turn-diffs").w_full().gap(8.0).pt(pt).child(head);
    if let Some((d, summary)) = ready {
        // The first five unique changed files always stand (keeping any later duplicate-path
        // entries for those five merged). Shutting, only the ones past them fold away, in a
        // wrapper of no height under the row's clip: the row springs from N files to five rather
        // than collapsing to none and springing back.
        let filtered: Vec<TurnDiffFile>;
        let slice = if all || shutting || !overflow {
            d
        } else if !summary.first_split {
            &d[..summary.first_end]
        } else {
            filtered = d[..summary.first_end].iter().filter(|f| summary.includes_first(f)).cloned().collect();
            &filtered
        };
        let call_id = format!("turn-diff-{id}");
        c = c.child(s.shut_files(
            p,
            ShutFilesArgs { session, call_id: &call_id, sticky: crate::style::sticky_top(), shutting_closed: shutting && !all },
            slice,
        ));
    }
    c
}

/// Like [`view`], reusing an already-fetched [`State`] so a memo miss avoids a second lookup.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_state<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, from: &str, files: &[String], pt: f32, state: State<'_>) -> El {
    let args = ViewStateArgs { session, id, from, files, pt, state };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_state_inner(s, p, args) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::view_state(s, p, args) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::DiffRenderLoadState;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use split_bridge::{
    load_state, mark_deferred, recovery_button, request_load, subscribe_ready,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use std::rc::Rc;

    use opencode_ui::virtual_key::with_prefixed_key;
    use rune::{El, Tracked, Tx, col, row, text};

    use super::{COUNT, LIMIT, NOTE, State, TITLE, ViewStateArgs, summarize_changed, view_state_inner};
    use crate::TimelineHost;
    use crate::diagram::DetailsSplitBridge;
    use crate::focus::FocusExt;
    use crate::palette::Pal;
    use crate::style::UI;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum DiffRenderLoadState {
        #[default]
        Idle,
        Loading,
        Ready,
        Failed { stale: bool },
    }

    #[derive(Clone, Copy)]
    struct TurnDiffHooks {
        view_state: fn(&dyn Any, &Pal, ViewStateArgs<'_>) -> El,
    }

    thread_local! {
        static HOOKS: Cell<Option<TurnDiffHooks>> = const { Cell::new(None) };
        static READY_GEN: Tracked<()> = Tracked::new(());
        static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        static LOAD_STATE: Cell<DiffRenderLoadState> = const { Cell::new(DiffRenderLoadState::Idle) };
        static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
        static HOST_WIRE_RECOVERY: Cell<Option<fn(El, bool) -> El>> = const { Cell::new(None) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    }

    fn set_load_state(next: DiffRenderLoadState) {
        if LOAD_STATE.replace(next) != next {
            MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
            READY_GEN.with(Tracked::touch);
        }
    }

    fn wire_recovery_for<S: TimelineHost>(btn: El, stale: bool) -> El {
        btn.on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if stale {
                if let Some(reload) = HOST_RELOAD.get() {
                    reload(s);
                }
            } else {
                request_retry();
            }
        })
    }

    fn view_state_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, a: ViewStateArgs<'_>) -> El {
        h.downcast_ref::<S>().map_or_else(col, |s| view_state_inner(s, p, a))
    }

    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn register_diff_render_host<S: TimelineHost>(wake: fn(), reload: fn(&mut dyn Any)) {
            HOST_WAKE.set(Some(wake));
            HOST_RELOAD.set(Some(reload));
            HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
        }

        #[doc(hidden)]
        pub fn set_diff_render_state(next: DiffRenderLoadState) {
            set_load_state(next);
        }

        #[doc(hidden)]
        pub fn has_diff_render_request() -> bool {
            LOAD_REQ.get() || RETRY_REQ.get()
        }

        #[doc(hidden)]
        pub fn take_diff_render_requests() -> (bool, bool) {
            (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
        }

        #[doc(hidden)]
        pub fn install_turn_diff_hooks<S: TimelineHost>() -> bool {
            HOOKS.set(Some(TurnDiffHooks { view_state: view_state_hook::<S> }));
            DEFERRED_RENDERED.replace(false)
        }
    }

    #[inline]
    pub(crate) fn load_state() -> DiffRenderLoadState { LOAD_STATE.get() }

    #[inline]
    pub(crate) fn mark_deferred() { DEFERRED_RENDERED.set(true); }

    #[inline]
    pub(crate) fn subscribe_ready() {
        READY_GEN.with(|cell| Tracked::token(cell).record());
        MEMO_GEN.with(rune::memo::track_generation);
    }

    pub(crate) fn request_load() {
        if LOAD_STATE.get() == DiffRenderLoadState::Idle
            && !LOAD_REQ.replace(true)
            && let Some(wake) = HOST_WAKE.get()
        {
            wake();
        }
    }

    fn request_retry() {
        if !matches!(LOAD_STATE.get(), DiffRenderLoadState::Failed { stale: false }) {
            return;
        }
        RETRY_REQ.set(true);
        LOAD_REQ.set(true);
        set_load_state(DiffRenderLoadState::Loading);
        if let Some(wake) = HOST_WAKE.get() {
            wake();
        }
    }

    pub(crate) fn recovery_button(p: &Pal, stale: bool) -> El {
        let label = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
        let btn = row()
            .role("button").label_static(label).h(20.0).px(6.0).center().radius(4.0)
            .hover(p.hover).press(p.pressed).focus_default(p)
            .child(text(label).font(UI).color(p.text));
        match HOST_WIRE_RECOVERY.get() {
            Some(wire) => wire(btn, stale),
            None => btn,
        }
    }

    pub(super) fn view_state<S: TimelineHost>(s: &S, p: &Pal, a: ViewStateArgs<'_>) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.view_state)(s, p, a);
        }
        let ready = match a.state {
            State::Ready(d) => Some(summarize_changed(d)),
            State::Loading | State::Failed => None,
        };
        let count = ready.as_ref().map_or(a.files.len(), |sum| sum.unique);
        if count == 0 {
            return col();
        }
        let (adds, dels) = ready.as_ref().map_or((0, 0), |sum| (sum.adds, sum.dels));
        let has_ready = ready.is_some();
        mark_deferred();
        request_load();
        let load = load_state();
        let inputs = (
            p.theme, p.generation, p.dark, opencode_i18n::locale().id(),
            opencode_i18n::direction() as u8, count, (adds, dels), has_ready, load,
        );
        let inner = with_prefixed_key("dr-td-", a.id, |key| {
            rune::region_with(key, inputs, || {
                subscribe_ready();
                unloaded_turn_face(p, count, (adds, dels), has_ready, load)
            })
        });
        col().key("session-turn-diffs").w_full().pt(a.pt).child(inner)
    }

    fn unloaded_turn_face(p: &Pal, count: usize, (adds, dels): (u64, u64), has_ready: bool, load: DiffRenderLoadState) -> El {
        let mut head = row().key("turn-diff-head").w_full().h(24.0).gap(8.0).center_y()
            .child(text(opencode_i18n::plural!("ui.sessionTurn.diffs.changed", count)).font(TITLE.features("'tnum' 1")).color(p.text));
        if adds > 0 || dels > 0 {
            head = head.child(row().key("changes").gap(8.0).center_y()
                .child(rune::el::text_fmt(format_args!("+{adds}")).dir(rune::Direction::Ltr).font(COUNT).color(p.success))
                .child(rune::el::text_fmt(format_args!("-{dels}")).dir(rune::Direction::Ltr).font(COUNT).color(p.danger)));
        }
        let failed = matches!(load, DiffRenderLoadState::Failed { .. });
        head = match load {
            DiffRenderLoadState::Failed { stale } => head
                .child(text(opencode_i18n::t!("ui.sessionTurn.diffs.failed")).key("turn-diff-error").font(NOTE).color(p.faint).truncate().shrink().min_w(0.0))
                .child(rune::spacer()).child(recovery_button(p, stale).key("action")),
            DiffRenderLoadState::Idle | DiffRenderLoadState::Loading | DiffRenderLoadState::Ready => head
                .child(text(opencode_i18n::t!("common.loading")).key("turn-diff-loading").font(NOTE).color(p.faint)),
        };
        let mut out = col().w_full().gap(8.0).child(head);
        if has_ready && !failed {
            let shown = count.min(LIMIT) as f32;
            out = out.child(rune::el().key("turn-diff-skeleton").w_full().h(shown * 32.0 + 2.0).radius(8.0).fill(p.text.alpha(if p.dark { 0.03 } else { 0.04 })));
        }
        out
    }
}
