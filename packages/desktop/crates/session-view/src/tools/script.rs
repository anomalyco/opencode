//! The changes a script made to files (`session-ui/src/tools/tool-renderer.tsx`'s
//! `ScriptChanges`, `ScriptChangeGroup`, `opencode#66751`):
//! consecutive file changes (both diff-bearing accordions via [`super::files::stacked_script_changes`]
//! and non-diff 32 pt rows via [`super::files::counts_row_summary`]) share one stacked bordered
//! card with shared outer corners and 1 pt overlapped dividers. Repeated diff-bearing changes to
//! the same path merge under one row keyed by the id of its first change.

use opencode_kit::model::{ToolFileSummary, ToolPayload, ToolStatus};
use rune::{El, col};

use super::{Call, Ctx};
use crate::TimelineHost;
use crate::palette::Pal;

/// The id of the change at offset `index` of script `script` in assistant message `msg`: its
/// card's call and disclosure key.
pub fn change_id(msg: &str, script: &str, index: usize) -> String {
    format!("{msg}-{script}-file-{index}")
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
    for (i, &(msg, script, index, _, _)) in list.iter().enumerate() {
        let id = change_id(msg, script, index);
        if output_after.get(&id).is_some_and(|(_, t)| !t.is_empty()) {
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
    for block in blocks(list, output_after) {
        let first_change = list[block.start];
        let last_change = list[block.end - 1];
        let block_key = change_id(first_change.0, first_change.1, first_change.2);
        let last_id = change_id(last_change.0, last_change.1, last_change.2);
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
        if let Some((script_id, text)) = output_after.get(&last_id).filter(|(_, t)| !t.is_empty()) {
            // `margin-top: calc(var(--timeline-gap-m) - var(--execute-line-trim))` (20 - 2 = 18 pt, `timeline-next.css:80`, `opencode#67434`).
            out = out.child(super::execute::output_row(s, p, cx.session, script_id, text, true).mt(crate::timeline::rhythm::M - 2.0));
        }
    }
    out
}
