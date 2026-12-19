//! The changes a script made to files (`session-ui/src/tools/tool-renderer.tsx`'s
//! `ScriptChanges`, `ScriptChangeGroup`, `opencode#66751`):
//! consecutive file changes (both diff-bearing accordions via [`super::files::stacked_script_changes`]
//! and non-diff 32 pt rows via [`super::files::counts_row_summary`]) share one stacked bordered
//! card with shared outer corners and 1 pt overlapped dividers. Repeated diff-bearing changes to
//! the same path merge under one row keyed by the id of its first change.

mod heights;

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{ToolFileSummary, ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, col};

use self::heights::block_has_open_fallback_in;
pub(crate) use self::heights::{
    estimate_changes_height, estimate_file_calls_height, estimate_files_row_lower_bound,
    estimate_flat_output_row, has_open_fallback, is_expandable,
};
use super::{Call, Ctx, sub_key};
use crate::TimelineHost;
use crate::palette::Pal;

/// Zero-allocation `Display` adapter for [`change_id`].
pub(crate) struct ChangeId<'a>(pub(crate) &'a str, pub(crate) &'a str, pub(crate) usize);

impl std::fmt::Display for ChangeId<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}-file-{}", self.0, self.1, self.2)
    }
}

/// The id of the change at offset `index` of script `script` in assistant message `msg`: its
/// card's call and disclosure key.
pub fn change_id(msg: &str, script: &str, index: usize) -> String { ChangeId(msg, script, index).to_string() }

/// Compact zero-decompression metadata for a non-empty flat-execute `Output` row placed after a
/// script file change (`OutputPlacement` and `GroupPlan`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptOutputMeta<Id = String> {
    pub script_id: Id,
    pub status: ToolStatus,
    pub clean_lines: Option<usize>,
    pub raw_len: usize,
}

impl ScriptOutputMeta<&str> {
    pub(crate) fn into_owned(self) -> ScriptOutputMeta<String> {
        ScriptOutputMeta {
            script_id: self.script_id.to_owned(),
            status: self.status,
            clean_lines: self.clean_lines,
            raw_len: self.raw_len,
        }
    }
}

/// The non-empty script `Output` metadata placed after change `(msg, script, index)`. Builds the
/// [`change_id`] lookup key into the reused `key_buf` (no per-change `format!`) and skips it
/// entirely when no script places an `Output` row (`output_after` empty, the common case).
fn output_at<'m, Id>(
    output_after: &'m std::collections::HashMap<String, ScriptOutputMeta<Id>>,
    key_buf: &mut String,
    msg: &str,
    script: &str,
    index: usize,
) -> Option<&'m ScriptOutputMeta<Id>> {
    if output_after.is_empty() {
        return None;
    }
    key_buf.clear();
    // Writing into a `String` cannot fail.
    write!(key_buf, "{}", ChangeId(msg, script, index)).ok();
    output_after.get(key_buf.as_str())
}

/// Between a patch group and whatever is beside it (`--timeline-gap-s`, `timeline-next.css`).
pub const CARD_GAP: f32 = 16.0;

/// Where each script's Output row goes under `full_codemode` (`scriptOutputLayout`).
#[derive(Default)]
pub struct OutputPlacement<'a> {
    pub after_changes: std::collections::HashSet<&'a str>,
    pub output_after: std::collections::HashMap<String, ScriptOutputMeta<&'a str>>,
}

/// Splits `list` into stacked card blocks, breaking only after a change that places a non-empty
/// script `Output` row below it.
fn blocks<Id>(
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<Id>>,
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
pub fn changes<S: TimelineHost, Id: AsRef<str>>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<Id>>,
) -> El {
    // A patchless deletion may render separately as a counts row. Use the final status
    // across the script, including changes after an Output row, for the file menu.
    let mut deleted = std::collections::BTreeSet::new();
    for (_, _, _, file, _) in list {
        if file.status == Some(opencode_kit::model::FileChangeStatus::Deleted) {
            deleted.insert(file.file.as_ref());
        } else {
            deleted.remove(file.file.as_ref());
        }
    }
    let mut out = col().key("script-changes").w_full();
    let mut has_above = false;
    let mut key_buf = String::new();
    for block in blocks(list, output_after) {
        let first_change = list[block.start];
        let (last_msg, last_script, last_index, _, last_payload) = list[block.end - 1];
        let block_key = change_id(first_change.0, first_change.1, first_change.2);
        let (diffs, counts): (Vec<usize>, Vec<usize>) =
            block.partition(|&i| is_expandable(s, cx.session, list[i].0, list[i].3));
        let has_diffs = !diffs.is_empty();
        let mut card = with_prefixed_key("change-", &block_key, |k| col().key(k)).w_full();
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
            let file_ver = if block_has_open_fallback_in(
                s.expanded(),
                s.timeline_detail().expanded(crate::detail::Category::Edit),
                s.session_directory(cx.session),
                list,
                &diffs,
            ) {
                s.script_file_version(cx.session)
            } else {
                0
            };
            let mut hash = rustc_hash::FxHasher::default();
            (file_ver, &deleted).hash(&mut hash);
            let tag = (u8::from(last_in_card), hash.finish());
            let drawn = super::cached_tag(s, p, cx, &probes, tag, || {
                let items: Vec<(Call, &str, &ToolFileSummary)> = diffs
                    .iter()
                    .zip(&probes)
                    .map(|(&i, probe)| (*probe, list[i].0, list[i].3))
                    .collect();
                super::files::stacked_script_changes(s, p, cx, &items, (true, last_in_card), &deleted)
            });
            card = card.child(with_prefixed_key("patch-", &ids[0], |k| col().key(k)).w_full().child(drawn));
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
            card = card.child(super::files::counts_row_summary(
                s,
                p,
                cx,
                format!("change-{id}"),
                file,
                shape,
            ));
        }
        out = out.child(if has_above { card.mt(CARD_GAP) } else { card });
        has_above = true;
        if let Some(meta) = output_at(
            output_after,
            &mut key_buf,
            last_msg,
            last_script,
            last_index,
        ) {
            let script_id = meta.script_id.as_ref();
            let k = sub_key(script_id, "output");
            let open = s.expanded().contains(&k);
            let shutting = crate::disclosure::is_shutting(s, &k);
            let output_el = if !open && !shutting && let Some(lines) = meta.clean_lines {
                super::execute::output_row_header::<S>(p, script_id, lines, false, true)
            } else {
                let call = Call::from_payload(script_id, "execute", &meta.status, last_payload);
                super::execute::output_row_for_call(s, p, cx.session, &call, true)
            };
            // `margin-top: calc(var(--timeline-gap-m) - var(--execute-line-trim))` (20 - 2 = 18 pt, `timeline-next.css:80`, `opencode#67434`).
            out = out.child(output_el.mt(crate::timeline::rhythm::M - 2.0));
        }
    }
    out
}
