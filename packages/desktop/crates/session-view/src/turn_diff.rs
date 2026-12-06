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

/// What the host has of a run's diff.
pub enum State<'a> {
    Loading,
    /// The server's `FileDiff.Info` list.
    Ready(&'a [Value]),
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
                (a + f["additions"].as_u64().unwrap_or(0), r + f["deletions"].as_u64().unwrap_or(0))
            });
            (adds, dels).hash(&mut h);
            let present = |f: &Value, k: &str| f.get(k).filter(|v| v.is_number()).map(crate::activity::rules::count);
            let shown = if all_or_shutting { *d } else { &d[..d.len().min(LIMIT)] };
            shown.len().hash(&mut h);
            for f in shown {
                (
                    f["file"].as_str(),
                    f["status"].as_str(),
                    present(f, "additions"),
                    present(f, "deletions"),
                    f["patch"].as_str(),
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
    let count = diffs.map_or(files.len(), <[Value]>::len);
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
    let (adds, dels) = diffs.into_iter().flatten().fold((0, 0), |(a, d), f| (a + f["additions"].as_u64().unwrap_or(0), d + f["deletions"].as_u64().unwrap_or(0)));
    let mut head = row().key("turn-diff-head").w_full().h(24.0).gap(8.0).center_y()
        .child(text(opencode_i18n::plural!("ui.sessionTurn.diffs.changed", count)).font(TITLE.features("'tnum' 1")).color(p.text));
    if adds + dels > 0 {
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
            .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                s.retry_turn_diff(&session, &from);
            }));
        let more = overflow.then(|| text(if all { opencode_i18n::t!("ui.sessionTurn.diffs.showLess") } else { opencode_i18n::t!("ui.sessionTurn.diffs.showAll") }).key("turn-diff-all").role("button").font(ACTION).color(p.accent).radius(4.0).focus_default(p)
            .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                crate::disclosure::press_fold(s, tx, &show_all, &fold_key, &fold_key, 0.0);
            }));
        head = head.child(rune::spacer()).child(row().gap(12.0).center_y().children(retry).children(more));
    }
    let mut c = col().key("session-turn-diffs").w_full().gap(8.0).pt(pt).child(head);
    if let Some(d) = diffs {
        // The first five files always stand. Shutting, only the ones past them fold away, in a
        // wrapper of no height under the row's clip: the row springs from N files to five rather
        // than collapsing to none and springing back. Borrow `d` directly instead of cloning
        // every `FileDiff.Info` JSON entry into a temporary `Vec<Value>`.
        let slice = if all || shutting { d } else { &d[..d.len().min(LIMIT)] };
        let call_id = format!("turn-diff-{id}");
        let cx = crate::tools::Ctx { session, live: false, sticky: crate::style::sticky_top() };
        c = c.child(crate::tools::shut_files(s, p, cx, &call_id, slice, LIMIT, shutting && !all));
    }
    c
}
