//! Changed files (Settings › Preferences › Timeline, `session-timeline-row.tsx`'s `TurnDiff`):
//! once a run ends, the files it changed, under "N Changed files" and the sum of their lines
//! added and removed, as the patch renderer's card of files, each opening to its diff. The host
//! loads the run's diff (`TimelineHost::turn_diff`); until then the header shows alone, and a
//! failure says Diff unavailable beside Retry. Past five files, Show all and Show less.

use rune::{El, TextStyle, Tx, col, row, text};
use serde_json::Value;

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
    /// Parses a single `FileDiff.Info` JSON object, taking ownership of `file` and `patch`
    /// strings without extra clones.
    pub fn from_value(mut value: Value) -> Self {
        let Some(map) = value.as_object_mut() else {
            return Self { file: None, patch: None, additions: 0, deletions: 0, patch_hash: 0, status: None, flags: 0 };
        };
        let take_str = |m: &mut serde_json::Map<String, Value>, k: &str| match m.shift_remove(k) {
            Some(Value::String(s)) => Some(s.into_boxed_str()),
            _ => None,
        };
        let status = match map.get("status").and_then(Value::as_str) {
            Some("added") => Some(TurnDiffStatus::Added),
            Some("deleted") => Some(TurnDiffStatus::Deleted),
            Some("modified") => Some(TurnDiffStatus::Modified),
            Some(_) => Some(TurnDiffStatus::Other),
            None => None,
        };
        let mut flags = 0u8;
        let additions = match map.get("additions") {
            Some(v) if v.is_number() => {
                flags |= FLAG_ADD_NUM;
                if v.as_u64().is_some() {
                    flags |= FLAG_ADD_U64;
                }
                crate::activity::rules::count(v)
            }
            _ => 0,
        };
        let deletions = match map.get("deletions") {
            Some(v) if v.is_number() => {
                flags |= FLAG_DEL_NUM;
                if v.as_u64().is_some() {
                    flags |= FLAG_DEL_U64;
                }
                crate::activity::rules::count(v)
            }
            _ => 0,
        };
        let file = take_str(map, "file");
        let patch = take_str(map, "patch");
        let patch_hash = patch.as_deref().map_or(0, |p| {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            p.hash(&mut h);
            let v = h.finish();
            (v ^ (v >> 32)) as u32
        });
        Self { file, patch, additions, deletions, patch_hash, status, flags }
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

/// Allocation-free content stamp of a [`State`] for `RowContent::TurnDiff` memoization.
pub(crate) fn state_stamp(state: &State<'_>, all_or_shutting: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    match state {
        State::Loading => 0u8.hash(&mut h),
        State::Failed => 1u8.hash(&mut h),
        State::Ready(d) => {
            (2u8, d.len()).hash(&mut h);
            // The header totals additions and deletions across all files even when collapsed.
            let (adds, dels) = d.iter().fold((0u64, 0u64), |(a, r), f| {
                (a.saturating_add(f.header_additions()), r.saturating_add(f.header_deletions()))
            });
            (adds, dels).hash(&mut h);
            let shown = if all_or_shutting { *d } else { &d[..d.len().min(LIMIT)] };
            shown.len().hash(&mut h);
            for f in shown {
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

/// Like [`view`], reusing an already-fetched [`State`] so a memo miss avoids a second lookup.
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_state<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, from: &str, files: &[String], pt: f32, state: State<'_>) -> El {
    let diffs = match state {
        State::Ready(d) => Some(d),
        _ => None,
    };
    let count = diffs.map_or(files.len(), <[TurnDiffFile]>::len);
    if count == 0 {
        return col();
    }
    let show_all = format!("turn-diff:{id}");
    // Owned for the Show all press below: the handler outlives this frame.
    let fold_key = format!("td-{id}");
    // Shutting, the button says "Show all" at once while the files past the first five stay
    // listed under the row's clip, their height dropped so the row springs to five from the press.
    let shutting = crate::disclosure::is_shutting(s, &show_all);
    let all = s.expanded().contains(&show_all);
    let failed = matches!(state, State::Failed);
    let (adds, dels) = diffs.into_iter().flatten().fold((0u64, 0u64), |(a, d), f| {
        (a.saturating_add(f.header_additions()), d.saturating_add(f.header_deletions()))
    });
    let mut head = row().key("turn-diff-head").w_full().h(24.0).gap(8.0).center_y()
        .child(text(opencode_i18n::plural!("ui.sessionTurn.diffs.changed", count)).font(TITLE.features("'tnum' 1")).color(p.text));
    if adds > 0 || dels > 0 {
        head = head.child(row().key("changes").gap(8.0).center_y()
            .child(text(format!("+{adds}")).dir(rune::Direction::Ltr).font(COUNT).color(p.success))
            .child(text(format!("-{dels}")).dir(rune::Direction::Ltr).font(COUNT).color(p.danger)));
    }
    if failed {
        head = head.child(text(opencode_i18n::t!("ui.sessionTurn.diffs.failed")).key("turn-diff-error").font(NOTE).color(p.faint).truncate().shrink().min_w(0.0));
    }
    let overflow = count > LIMIT;
    if failed || overflow {
        let (session, from) = (session.to_owned(), from.to_owned());
        let retry = failed.then(|| text(opencode_i18n::t!("ui.sessionTurn.diffs.retry")).key("turn-diff-retry").role("button").label_static(opencode_i18n::t!("ui.sessionTurn.diffs.retry")).font(ACTION).color(p.accent).radius(4.0).focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                s.retry_turn_diff(&session, &from);
            }));
        let more = overflow.then(|| text(if all { opencode_i18n::t!("ui.sessionTurn.diffs.showLess") } else { opencode_i18n::t!("ui.sessionTurn.diffs.showAll") }).key("turn-diff-all").role("button").font(ACTION).color(p.accent).radius(4.0).focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                crate::disclosure::press_fold(s, tx, &show_all, &fold_key, &fold_key, 0.0);
            }));
        head = head.child(rune::spacer()).child(row().gap(12.0).center_y().children(retry).children(more));
    }
    let mut c = col().key("session-turn-diffs").w_full().gap(8.0).pt(pt).child(head);
    if let Some(d) = diffs {
        // The first five files always stand. Shutting, only the ones past them fold away, in a
        // wrapper of no height under the row's clip: the row springs from N files to five rather
        // than collapsing to none and springing back.
        let slice = if all || shutting { d } else { &d[..d.len().min(LIMIT)] };
        let call_id = format!("turn-diff-{id}");
        let cx = crate::tools::Ctx { session, live: false, sticky: crate::style::sticky_top() };
        c = c.child(crate::tools::shut_files(s, p, cx, &call_id, slice, LIMIT, shutting && !all));
    }
    c
}
