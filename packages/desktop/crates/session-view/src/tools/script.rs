//! The changes a script made to files (`session-ui/src/tools/tool-renderer.tsx`'s
//! `ScriptChanges`, `ScriptChangeGroup`, `opencode#66751`):
//! consecutive file changes (both diff-bearing accordions via [`super::files::stacked_script_changes`]
//! and non-diff 32 pt rows via [`super::files::counts_row_summary`]) share one stacked bordered
//! card with shared outer corners and 1 pt overlapped dividers. Repeated diff-bearing changes to
//! the same path merge under one row keyed by the id of its first change.

use std::fmt::Write as _;

use opencode_kit::model::{ToolFileSummary, ToolPayload, ToolStatus};
use rune::{El, col};

use super::{Call, Ctx, sub_key};
use crate::TimelineHost;
use crate::palette::Pal;

/// Conservative lower-bound height (points) of a flat-execute `Output` row (`20 pt` collapsed, or
/// its console height capped at [`super::console::MAX_H`] when `tool:{script_id}/output` is open).
pub(crate) fn estimate_flat_output_row<S: TimelineHost>(
    s: &S,
    script_id: &str,
    cleaned_prefix: &str,
    raw_len: usize,
) -> f32 {
    if !s.expanded().contains(&sub_key(script_id, "output")) {
        return 20.0;
    }
    if raw_len > super::log::INLINE {
        return 120.0;
    }
    let slice = &cleaned_prefix[..cleaned_prefix.floor_char_boundary(cleaned_prefix.len().min(4096))];
    let lines = slice.lines().take(11).count().max(1);
    20.0 + (lines as f32 * 20.0).min(220.0)
}

fn estimate_entries_height<'a, S: TimelineHost>(
    s: &S,
    session: &str,
    entries: impl Iterator<Item = (&'a str, &'a str, u64, u64, bool)>,
) -> Option<f32> {
    let mut items: Vec<(&str, &str, u64, u64, usize, bool)> = Vec::new();
    for (disc_id, path, add, del, chain) in entries {
        match items.iter_mut().find(|i| i.1 == path) {
            Some(i) => {
                i.2 = i.2.saturating_add(add);
                i.3 = i.3.saturating_add(del);
                i.4 += 1;
                i.5 &= chain;
            }
            None => items.push((disc_id, path, add, del, 1, chain)),
        }
    }
    if items.is_empty() {
        return None;
    }
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    let mut h = 0.0f32;
    for (idx, (disc_id, path, add, del, count, all_chain)) in items.into_iter().enumerate() {
        h += if idx == 0 { 32.0 } else { 31.0 };
        let shown = super::session_relative(s, session, path);
        if crate::disclosure::is_open(s, &sub_key(disc_id, format!("file:{shown}")), default_open) {
            let min_lines = if count > 1 && all_chain { add.abs_diff(del) } else { add.saturating_add(del) };
            h += (min_lines.min(6) as f32 * 24.0 - 1.0).max(0.0);
        }
    }
    Some(h)
}

/// Conservative lower-bound height (points) of [`super::files::group`] for `calls`, deduplicating
/// repeated paths and returning `28.0` when pending/empty calls draw only a single trigger.
pub(crate) fn estimate_file_calls_height<S: TimelineHost>(s: &S, session: &str, calls: &[Call]) -> f32 {
    let Some(first) = calls.first() else { return 0.0 };
    estimate_entries_height(
        s,
        session,
        calls
            .iter()
            .flat_map(super::files::raw_entries)
            .map(|(path, a, d, ch)| (first.id, path, a, d, ch)),
    )
    .unwrap_or(28.0)
}

/// Conservative lower-bound height (points) of [`changes`] for `list`, matching block splits,
/// per-path deduplication, non-card count rows, and moved flat-execute `Output` rows.
pub(crate) fn estimate_changes_height<S: TimelineHost>(
    s: &S,
    session: &str,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> f32 {
    let mut total = 0.0f32;
    let mut key_buf = String::new();
    for (bi, block) in blocks(list, output_after).into_iter().enumerate() {
        if bi > 0 {
            total += CARD_GAP;
        }
        let last = list[block.end - 1];
        let mut diff_ids: Vec<String> = Vec::new();
        let mut diff_meta: Vec<(&str, u64, u64, bool)> = Vec::new();
        let mut count_rows = 0usize;
        for i in block {
            let (m, sc, idx, file, _) = list[i];
            if file.is_card() {
                diff_ids.push(change_id(m, sc, idx));
                diff_meta.push((&file.file, file.additions, file.deletions, file.chainable_patch));
            } else {
                count_rows += 1;
            }
        }
        let diff_h = estimate_entries_height(
            s,
            session,
            diff_ids.iter().zip(diff_meta).map(|(id, (path, a, d, ch))| (id.as_str(), path, a, d, ch)),
        );
        let mut card_h = diff_h.unwrap_or(0.0);
        if count_rows > 0 {
            let first_row = if diff_h.is_some() { 31.0 } else { 32.0 };
            card_h += first_row + (count_rows - 1) as f32 * 31.0;
        }
        total += card_h;
        if let Some((script_id, text)) =
            output_at(output_after, &mut key_buf, last.0, last.1, last.2)
        {
            total += (crate::timeline::rhythm::M - 2.0)
                + estimate_flat_output_row(s, script_id, text, text.len());
        }
    }
    total
}

/// The id of the change at offset `index` of script `script` in assistant message `msg`: its
/// card's call and disclosure key.
pub fn change_id(msg: &str, script: &str, index: usize) -> String {
    format!("{msg}-{script}-file-{index}")
}

/// The non-empty script `Output` placed after change `(msg, script, index)`. Builds the
/// [`change_id`] lookup key into the reused `key_buf` (no per-change `format!`) and skips it
/// entirely when no script places an `Output` row (`output_after` empty, the common case).
fn output_at<'m, 'a>(
    output_after: &'m std::collections::HashMap<String, (&'a str, String)>,
    key_buf: &mut String,
    msg: &str,
    script: &str,
    index: usize,
) -> Option<&'m (&'a str, String)> {
    if output_after.is_empty() {
        return None;
    }
    key_buf.clear();
    // Writing into a `String` cannot fail.
    write!(key_buf, "{msg}-{script}-file-{index}").ok();
    output_after
        .get(key_buf.as_str())
        .filter(|(_, t)| !t.is_empty())
}

/// Between a patch group and whatever is beside it (`--timeline-gap-s`, `timeline-next.css`).
pub const CARD_GAP: f32 = 16.0;

/// Where each script's Output row goes under `full_codemode` (`scriptOutputLayout`).
#[derive(Default)]
pub struct OutputPlacement<'a> {
    pub after_changes: std::collections::HashSet<&'a str>,
    pub output_after: std::collections::HashMap<String, (&'a str, String)>,
}

/// Splits `list` into stacked card blocks, breaking only after a change that places a non-empty
/// script `Output` row below it.
fn blocks(
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    let mut key_buf = String::new();
    for (i, &(msg, script, index, _, _)) in list.iter().enumerate() {
        if output_at(output_after, &mut key_buf, msg, script, index).is_some() {
            out.push(start..i + 1);
            start = i + 1;
        }
    }
    if start < list.len() {
        out.push(start..list.len());
    }
    out
}

/// A script's changes, `(msg, script, index, file_summary, script_payload)` in order
/// (`ScriptChanges`, `tool-renderer.tsx:1178-1292`, `opencode#66751`). Consecutive changes share
/// one stacked card, with diff-bearing accordions first (merging repeated edits to the same path
/// and extracting `script_payload.file_patch(raw_index)` only when a file row opens or chains) and non-diff
/// counts rows sorted to the bottom directly from [`ToolFileSummary`]; a non-empty script `Output`
/// row splits blocks and sits `M - 2` below its block.
pub fn changes<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let mut out = col().key("script-changes").w_full();
    let mut has_above = false;
    let mut key_buf = String::new();
    for block in blocks(list, output_after) {
        let first_change = list[block.start];
        let (last_msg, last_script, last_index, ..) = list[block.end - 1];
        let block_key = change_id(first_change.0, first_change.1, first_change.2);
        let (diffs, counts): (Vec<usize>, Vec<usize>) = block.partition(|&i| list[i].3.is_card());
        let has_diffs = !diffs.is_empty();
        let mut card = col().key(format!("change-{block_key}")).w_full();
        if has_diffs {
            let ids: Vec<String> = diffs
                .iter()
                .map(|&i| {
                    let (m, sc, idx, _, _) = list[i];
                    change_id(m, sc, idx)
                })
                .collect();
            let probes: Vec<Call> = diffs
                .iter()
                .zip(&ids)
                .map(|(&i, id)| Call::from_payload(id, "patch", &ToolStatus::Completed, list[i].4))
                .collect();
            let last_in_card = counts.is_empty();
            let tag = u8::from(last_in_card);
            let drawn = super::cached_tag(s, p, cx, &probes, tag, || {
                let items: Vec<(Call, &ToolFileSummary)> = diffs
                    .iter()
                    .zip(&probes)
                    .map(|(&i, probe)| (*probe, list[i].3))
                    .collect();
                super::files::stacked_script_changes(s, p, cx, &items, (true, last_in_card))
            });
            card = card.child(col().key(format!("patch-{}", ids[0])).w_full().child(drawn));
        }
        let count_len = counts.len();
        for (ci, at) in counts.into_iter().enumerate() {
            let (msg, script, index, file, _) = list[at];
            let id = change_id(msg, script, index);
            let shape = super::files::RowShape {
                first: !has_diffs && ci == 0,
                last: ci + 1 == count_len,
                overlap: has_diffs || ci > 0,
            };
            card = card.child(super::files::counts_row_summary(s, p, cx, format!("change-{id}"), file, shape));
        }
        out = out.child(if has_above { card.mt(CARD_GAP) } else { card });
        has_above = true;
        if let Some((script_id, text)) = output_at(
            output_after,
            &mut key_buf,
            last_msg,
            last_script,
            last_index,
        ) {
            // `margin-top: calc(var(--timeline-gap-m) - var(--execute-line-trim))` (20 - 2 = 18 pt, `timeline-next.css:80`, `opencode#67434`).
            out = out.child(super::execute::output_row(s, p, cx.session, script_id, text, true).mt(crate::timeline::rhythm::M - 2.0));
        }
    }
    out
}
