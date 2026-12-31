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
use opencode_ui::virtual_key::{format_u64, with_prefixed_key};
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
pub fn change_id(msg: &str, script: &str, index: usize) -> String {
    let mut buf = [0u8; 20];
    [msg, "-", script, "-file-", format_u64(index as u64, &mut buf)].concat()
}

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
pub(super) type ScriptChange<'a> = (&'a str, &'a str, usize, &'a ToolFileSummary, &'a ToolPayload);
pub(super) type OutputLookup<'a> = (&'a str, &'a ToolStatus, Option<usize>);

struct StackedArgs<'a> {
    probes: &'a [Call<'a>],
    tag: (u8, u64),
    last_in_card: bool,
    diffs: &'a [usize],
    list: &'a [ScriptChange<'a>],
    deleted: &'a std::collections::BTreeSet<&'a str>,
}

mod ops {
    use opencode_kit::model::ToolFileSummary;
    use rune::El;

    use super::{Call, Ctx, StackedArgs};
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;
    use crate::palette::Pal;

    pub(super) trait ScriptOps: 'static {
        fn is_expandable(&self, session: &str, msg: &str, file: &ToolFileSummary) -> bool;
        fn expanded(&self) -> &Disclosures;
        fn edit_default_open(&self) -> bool;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn script_file_version(&self, session: &str) -> u64;
        fn is_shutting(&self, key: &str) -> bool;
        fn cached_stacked_changes(&self, p: &Pal, cx: Ctx<'_>, args: &StackedArgs<'_>) -> El;
        fn counts_row_summary(
            &self,
            p: &Pal,
            cx: Ctx<'_>,
            key: String,
            file: &ToolFileSummary,
            shape: super::super::files::RowShape,
        ) -> El;
        fn output_row_header(&self, p: &Pal, id: &str, lines: usize) -> El;
        fn output_row_for_call(&self, p: &Pal, session: &str, c: &Call<'_>) -> El;
    }

    const _: Option<&dyn ScriptOps> = None;

    impl<S: TimelineHost> ScriptOps for S {
        fn is_expandable(&self, session: &str, msg: &str, file: &ToolFileSummary) -> bool {
            super::is_expandable(self, session, msg, file)
        }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn edit_default_open(&self) -> bool {
            <S as TimelineHost>::timeline_detail(self).expanded(crate::detail::Category::Edit)
        }
        fn session_directory(&self, session: &str) -> Option<&str> {
            <S as TimelineHost>::session_directory(self, session)
        }
        fn script_file_version(&self, session: &str) -> u64 {
            <S as TimelineHost>::script_file_version(self, session)
        }
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn cached_stacked_changes(&self, p: &Pal, cx: Ctx<'_>, args: &StackedArgs<'_>) -> El {
            super::super::cached_tag(self, p, cx, args.probes, args.tag, || {
                let items: Vec<(Call, &str, &ToolFileSummary)> = args
                    .diffs
                    .iter()
                    .zip(args.probes)
                    .map(|(&i, probe)| (*probe, args.list[i].0, args.list[i].3))
                    .collect();
                super::super::files::stacked_script_changes(
                    self, p, cx, &items, (true, args.last_in_card), args.deleted,
                )
            })
        }
        fn counts_row_summary(
            &self,
            p: &Pal,
            cx: Ctx<'_>,
            key: String,
            file: &ToolFileSummary,
            shape: super::super::files::RowShape,
        ) -> El {
            super::super::files::counts_row_summary(self, p, cx, key, file, shape)
        }
        fn output_row_header(&self, p: &Pal, id: &str, lines: usize) -> El {
            super::super::execute::output_row_header::<S>(p, id, lines, false, true)
        }
        fn output_row_for_call(&self, p: &Pal, session: &str, c: &Call<'_>) -> El {
            super::super::execute::output_row_for_call(self, p, session, c, true)
        }
    }
}

pub(super) fn format_change_key<'k>(key_buf: &'k mut String, msg: &str, script: &str, index: usize) -> &'k str {
    key_buf.clear();
    // Writing into a `String` cannot fail.
    write!(key_buf, "{}", ChangeId(msg, script, index)).ok();
    key_buf.as_str()
}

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
    output_after.get(format_change_key(key_buf, msg, script, index))
}

/// Between a patch group and whatever is beside it (`--timeline-gap-s`, `timeline-next.css`).
pub const CARD_GAP: f32 = 16.0;

/// Where each script's Output row goes in the flat `Execute` layout (`scriptOutputLayout`).
#[derive(Default)]
pub struct OutputPlacement<'a> {
    pub after_changes: std::collections::HashSet<&'a str>,
    pub output_after: std::collections::HashMap<String, ScriptOutputMeta<&'a str>>,
}

/// Splits `list` into stacked card blocks, breaking only after a change that places a non-empty
/// script `Output` row below it.
fn blocks<Id>(
    list: &[ScriptChange<'_>],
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

pub(super) fn blocks_by(list: &[ScriptChange<'_>], has_any: bool, contains: &dyn Fn(&str) -> bool) -> Vec<std::ops::Range<usize>> {
    if !has_any {
        return if list.is_empty() { Vec::new() } else { std::iter::once(0..list.len()).collect() };
    }
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    let mut key_buf = String::new();
    for (i, &(msg, script, index, _, _)) in list.iter().enumerate() {
        if contains(format_change_key(&mut key_buf, msg, script, index)) {
            out.push(start..i + 1);
            start = i + 1;
        }
    }
    if start < list.len() {
        out.push(start..list.len());
    }
    out
}

pub(super) struct OutputAfter<'m> {
    pub(super) has_any: bool,
    pub(super) contains: &'m dyn Fn(&str) -> bool,
    pub(super) get: &'m dyn Fn(&str) -> Option<OutputLookup<'m>>,
}

/// A script's changes, `(msg, script, index, file_summary, script_payload)` in order
/// (`ScriptChanges`, `tool-renderer.tsx:1178-1292`, `opencode#66751`). Consecutive changes share
/// one stacked card, with diff-bearing accordions first (merging repeated edits to the same path
/// and extracting `script_payload.file_patch(raw_index)` only when a file row opens or chains) and non-diff
/// counts rows sorted to the bottom directly from [`ToolFileSummary`]; a non-empty script `Output`
/// row splits blocks and sits `M - 2` below its block.
#[inline]
pub fn changes<S: TimelineHost, Id: AsRef<str>>(
    s: &S, p: &Pal, cx: Ctx, list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<Id>>,
) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        changes_inner(s, p, cx, list, OutputAfter {
            has_any: !output_after.is_empty(),
            contains: &|k| output_after.contains_key(k),
            get: &|k| output_after.get(k).map(|m| (m.script_id.as_ref(), &m.status, m.clean_lines)),
        })
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::files::script_changes(s, p, cx, list, OutputAfter {
            has_any: !output_after.is_empty(),
            contains: &|k| output_after.contains_key(k),
            get: &|k| output_after.get(k).map(|m| (m.script_id.as_ref(), &m.status, m.clean_lines)),
        })
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn changes_impl<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    list: &[ScriptChange<'_>],
    output: OutputAfter<'_>,
) -> El {
    changes_inner(s, p, cx, list, output)
}

#[inline(never)]
fn changes_inner(
    s: &dyn ops::ScriptOps,
    p: &Pal,
    cx: Ctx<'_>,
    list: &[ScriptChange<'_>],
    output: OutputAfter<'_>,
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
    for block in blocks_by(list, output.has_any, output.contains) {
        let first_change = list[block.start];
        let (last_msg, last_script, last_index, _, last_payload) = list[block.end - 1];
        let block_key = change_id(first_change.0, first_change.1, first_change.2);
        let (diffs, counts): (Vec<usize>, Vec<usize>) =
            block.partition(|&i| s.is_expandable(cx.session, list[i].0, list[i].3));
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
                s.edit_default_open(),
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
            let drawn = s.cached_stacked_changes(
                p,
                cx,
                &StackedArgs { probes: &probes, tag, last_in_card, diffs: &diffs, list, deleted: &deleted },
            );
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
            card = card.child(s.counts_row_summary(p, cx, ["change-", &id].concat(), file, shape));
        }
        out = out.child(if has_above { card.mt(CARD_GAP) } else { card });
        has_above = true;
        if output.has_any
            && let Some((script_id, status, clean_lines)) =
                (output.get)(format_change_key(&mut key_buf, last_msg, last_script, last_index))
        {
            let k = sub_key(script_id, "output");
            let open = s.expanded().contains(&k);
            let shutting = s.is_shutting(&k);
            let output_el = if !open && !shutting && let Some(lines) = clean_lines {
                s.output_row_header(p, script_id, lines)
            } else {
                let call = Call::from_payload(script_id, "execute", status, last_payload);
                s.output_row_for_call(p, cx.session, &call)
            };
            // `margin-top: calc(var(--timeline-gap-m) - var(--execute-line-trim))` (20 - 2 = 18 pt, `timeline-next.css:80`, `opencode#67434`).
            out = out.child(output_el.mt(crate::timeline::rhythm::M - 2.0));
        }
    }
    out
}
