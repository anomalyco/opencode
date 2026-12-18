//! The changes a script made to files (`session-ui/src/tools/tool-renderer.tsx`'s
//! `ScriptChanges`, `ScriptChangeGroup`, `opencode#66751`):
//! consecutive file changes (both diff-bearing accordions via [`super::files::stacked_script_changes`]
//! and non-diff 32 pt rows via [`super::files::counts_row_summary`]) share one stacked bordered
//! card with shared outer corners and 1 pt overlapped dividers. Repeated diff-bearing changes to
//! the same path merge under one row keyed by the id of its first change.

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{ToolFileSummary, ToolPayload, ToolStatus};
use rune::{El, col};

use super::{Call, Ctx, relative, sub_key, write_file_disclosure_key, write_script_file_disclosure_key};
use crate::TimelineHost;
use crate::disclosure::{Disclosure, Disclosures};
use crate::palette::Pal;

fn is_open_in(expanded: &Disclosures, key: &str, default_open: bool) -> bool {
    expanded.get(key).map_or(default_open, Disclosure::is_open)
}

#[inline(never)]
fn estimate_flat_output_row_in(
    expanded: &Disclosures,
    script_id: &str,
    cleaned_prefix: &str,
    raw_len: usize,
) -> f32 {
    if !expanded.contains(&sub_key(script_id, "output")) {
        return 20.0;
    }
    if raw_len > super::log::INLINE {
        return 120.0;
    }
    let slice =
        &cleaned_prefix[..cleaned_prefix.floor_char_boundary(cleaned_prefix.len().min(4096))];
    let lines = slice.lines().take(11).count().max(1);
    20.0 + (lines as f32 * 20.0).min(220.0)
}

/// Conservative lower-bound height (points) of a flat-execute `Output` row (`20 pt` collapsed, or
/// its console height capped at [`super::console::MAX_H`] when `tool:{script_id}/output` is open).
pub(crate) fn estimate_flat_output_row<S: TimelineHost>(
    s: &S,
    script_id: &str,
    cleaned_prefix: &str,
    raw_len: usize,
) -> f32 {
    estimate_flat_output_row_in(s.expanded(), script_id, cleaned_prefix, raw_len)
}

struct EstEntry<'a> {
    disc_id: &'a str,
    path: &'a str,
    add: u64,
    del: u64,
    chain: bool,
    lazy_msg: Option<&'a str>,
}

struct EstItem<'a> {
    disc_id: &'a str,
    path: &'a str,
    patch_add: u64,
    patch_del: u64,
    patch_count: usize,
    all_chain: bool,
    lazy_add: u64,
    lazy_del: u64,
    lazy_msg: Option<&'a str>,
}

#[inline(never)]
fn estimate_entries_height_in<'f>(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    fallback: &dyn Fn(&str, &str) -> crate::ScriptFileFallback<'f>,
    entries: &[EstEntry<'_>],
) -> Option<f32> {
    let mut items: Vec<EstItem<'_>> = Vec::new();
    for e in entries {
        match items.iter_mut().find(|i| i.path == e.path) {
            Some(i) => {
                if let Some(msg) = e.lazy_msg {
                    i.lazy_add = i.lazy_add.saturating_add(e.add);
                    i.lazy_del = i.lazy_del.saturating_add(e.del);
                    i.lazy_msg = Some(msg);
                } else {
                    i.patch_add = i.patch_add.saturating_add(e.add);
                    i.patch_del = i.patch_del.saturating_add(e.del);
                    i.patch_count += 1;
                    i.all_chain &= e.chain;
                }
            }
            None => items.push(if let Some(msg) = e.lazy_msg {
                EstItem {
                    disc_id: e.disc_id,
                    path: e.path,
                    patch_add: 0,
                    patch_del: 0,
                    patch_count: 0,
                    all_chain: true,
                    lazy_add: e.add,
                    lazy_del: e.del,
                    lazy_msg: Some(msg),
                }
            } else {
                EstItem {
                    disc_id: e.disc_id,
                    path: e.path,
                    patch_add: e.add,
                    patch_del: e.del,
                    patch_count: 1,
                    all_chain: e.chain,
                    lazy_add: 0,
                    lazy_del: 0,
                    lazy_msg: None,
                }
            }),
        }
    }
    if items.is_empty() {
        return None;
    }
    let (mut h, mut key_buf) = (0.0f32, String::new());
    for (idx, item) in items.into_iter().enumerate() {
        h += if idx == 0 { 32.0 } else { 31.0 };
        let shown = relative(item.path, session_dir);
        let k = write_file_disclosure_key(&mut key_buf, item.disc_id, shown);
        if is_open_in(expanded, k, default_open) {
            if item.patch_count > 0 {
                let min_lines = if item.patch_count > 1 && item.all_chain {
                    item.patch_add.abs_diff(item.patch_del)
                } else {
                    item.patch_add.saturating_add(item.patch_del)
                };
                h += if min_lines == 0 {
                    31.0
                } else {
                    (min_lines.min(6) as f32 * 24.0 - 1.0).max(0.0)
                };
            }
            if let Some(msg) = item.lazy_msg {
                h += match fallback(msg, item.path) {
                    crate::ScriptFileFallback::Text(content) if !content.is_empty() => {
                        let lines = content.lines().take(6).count().max(1);
                        (lines as f32 * 24.0 - 1.0).max(0.0)
                    }
                    crate::ScriptFileFallback::Diff(_) => {
                        let min_lines = item.lazy_add.saturating_add(item.lazy_del);
                        if min_lines == 0 {
                            31.0
                        } else {
                            (min_lines.min(6) as f32 * 24.0 - 1.0).max(0.0)
                        }
                    }
                    // `Loading`, `Unloaded`, empty `Text`, and binary/media/error fallbacks
                    // render a 32 pt `status_strip`; keep the lower-bound estimate conservative.
                    _ => 32.0,
                };
            }
        }
    }
    Some(h)
}

#[inline(never)]
fn estimate_files_row_lower_bound_in(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    steps: &[crate::turns::Step<'_>],
) -> Option<f32> {
    use std::borrow::Cow;
    if steps.is_empty() {
        return None;
    }
    let (mut total, mut key_buf) = (0.0f32, String::new());
    let mut i = 0usize;
    let mut runs = 0usize;
    while i < steps.len() {
        if runs > 0 {
            total += CARD_GAP;
        }
        runs += 1;
        let is_change = matches!(steps[i], crate::turns::Step::Change { .. });
        let n = steps[i..]
            .iter()
            .take_while(|st| matches!(st, crate::turns::Step::Change { .. }) == is_change)
            .count();
        let run = &steps[i..i + n];
        i += n;
        // (disc_id, path, patch_add, patch_del, patch_count, all_chain, key_uncertain)
        let mut items: Vec<(Cow<'_, str>, &str, u64, u64, usize, bool, bool)> = Vec::new();
        let mut deleted_plain: Vec<&str> = Vec::new();
        if is_change {
            for st in run {
                let crate::turns::Step::Change {
                    msg,
                    script,
                    index,
                    file,
                    ..
                } = st
                else {
                    continue;
                };
                if !file.is_card() {
                    if file.status == Some(opencode_kit::model::FileChangeStatus::Deleted) {
                        if !items.iter().any(|it| it.1 == &*file.file)
                            && !deleted_plain.contains(&&*file.file)
                        {
                            deleted_plain.push(&file.file);
                        }
                    } else if !items.iter().any(|it| it.1 == &*file.file) {
                        // Patchless Added/Modified is expandable in `script::changes` and owns the
                        // first-change disclosure key when a later patch-bearing edit merges in.
                        let uncertain = deleted_plain.contains(&&*file.file);
                        items.push((
                            Cow::Owned(change_id(msg, script, *index)),
                            &file.file,
                            0,
                            0,
                            0,
                            true,
                            uncertain,
                        ));
                    }
                    continue;
                }
                match items.iter_mut().find(|it| it.1 == &*file.file) {
                    Some(it) => {
                        it.2 = it.2.saturating_add(file.additions);
                        it.3 = it.3.saturating_add(file.deletions);
                        it.4 += 1;
                        it.5 &= file.chainable_patch;
                    }
                    None => {
                        let uncertain = deleted_plain.contains(&&*file.file);
                        items.push((
                            Cow::Owned(change_id(msg, script, *index)),
                            &file.file,
                            file.additions,
                            file.deletions,
                            1,
                            file.chainable_patch,
                            uncertain,
                        ));
                    }
                }
            }
        } else {
            let first_id = run.first().and_then(|st| st.tool_ref().map(|t| t.id))?;
            for st in run {
                let Some(t) = st.tool_ref() else { return None };
                let sum = t.summary();
                if sum.files_len().unwrap_or(0) == 0 {
                    return None;
                }
                for f in sum.files() {
                    if !f.patch_card {
                        continue;
                    }
                    match items.iter_mut().find(|it| it.1 == &*f.file) {
                        Some(it) => {
                            it.2 = it.2.saturating_add(f.additions);
                            it.3 = it.3.saturating_add(f.deletions);
                            it.4 += 1;
                            it.5 &= f.chainable_patch;
                        }
                        None => items.push((
                            Cow::Borrowed(first_id),
                            &f.file,
                            f.additions,
                            f.deletions,
                            1,
                            f.chainable_patch,
                            false,
                        )),
                    }
                }
            }
        }
        let mut run_h = 0.0f32;
        for (idx, (disc_id, path, add, del, count, chain, uncertain)) in items.iter().enumerate() {
            run_h += if idx == 0 { 32.0 } else { 31.0 };
            if *count > 0 && !*uncertain {
                let shown = relative(path, session_dir);
                let k = write_file_disclosure_key(&mut key_buf, disc_id, shown);
                if is_open_in(expanded, k, default_open) {
                    let min_lines = if *count > 1 && *chain {
                        add.abs_diff(*del)
                    } else {
                        add.saturating_add(*del)
                    };
                    run_h += (min_lines.min(180) as f32 * 24.0 - 1.0).max(0.0);
                }
            }
        }
        let plain_headers = deleted_plain
            .iter()
            .copied()
            .filter(|&p| !items.iter().any(|it| it.1 == p))
            .count();
        if plain_headers > 0 {
            let first_h = if items.is_empty() { 32.0 } else { 31.0 };
            run_h += first_h + (plain_headers - 1) as f32 * 31.0;
        }
        total += run_h.max(28.0);
        if total >= 4096.0 {
            return Some(4096.0);
        }
    }
    Some(total)
}

/// Conservative lower-bound height (points) of a settled `Calls::Files` timeline row
/// (matching `turns::blocks::file_runs` deduplication and `tools::diff::ROW = 24.0` minimum line
/// height) without parsing raw tool JSON or touching async `FILES`/`TurnDiffs` stores. Returns
/// `None` if any file call lacks pre-indexed `ToolFileSummary` metadata.
pub(crate) fn estimate_files_row_lower_bound<S: TimelineHost>(
    s: &S,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> Option<f32> {
    estimate_files_row_lower_bound_in(
        s.expanded(),
        s.timeline_detail().expanded(crate::detail::Category::Edit),
        s.session_directory(session),
        steps,
    )
}

#[inline(never)]
fn estimate_file_calls_height_in(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    calls: &[Call],
) -> f32 {
    let Some(first) = calls.first() else {
        return 0.0;
    };
    let entries: Vec<EstEntry<'_>> = calls
        .iter()
        .flat_map(super::files::raw_entries)
        .map(|(path, add, del, chain)| EstEntry {
            disc_id: first.id,
            path,
            add,
            del,
            chain,
            lazy_msg: None,
        })
        .collect();
    let no_fb = |_: &str, _: &str| crate::ScriptFileFallback::Unloaded;
    estimate_entries_height_in(expanded, default_open, session_dir, &no_fb, &entries)
        .unwrap_or(28.0)
}

/// Conservative lower-bound height (points) of [`super::files::group`] for `calls`, deduplicating
/// repeated paths and returning `28.0` when pending/empty calls draw only a single trigger.
pub(crate) fn estimate_file_calls_height<S: TimelineHost>(
    s: &S,
    session: &str,
    calls: &[Call],
) -> f32 {
    estimate_file_calls_height_in(
        s.expanded(),
        s.timeline_detail().expanded(crate::detail::Category::Edit),
        s.session_directory(session),
        calls,
    )
}

#[inline(never)]
fn estimate_changes_height_in<'f>(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    fallback: &dyn Fn(&str, &str) -> crate::ScriptFileFallback<'f>,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta>,
) -> f32 {
    let mut total = 0.0f32;
    let mut key_buf = String::new();
    for (bi, block) in blocks(list, output_after).into_iter().enumerate() {
        if bi > 0 {
            total += CARD_GAP;
        }
        let last = list[block.end - 1];
        let mut diff_ids: Vec<String> = Vec::new();
        let mut diff_meta: Vec<(&str, u64, u64, bool, Option<&str>)> = Vec::new();
        let mut count_rows = 0usize;
        for i in block {
            let (m, sc, idx, file, _) = list[i];
            let expandable = file.is_card()
                || match file.status {
                    Some(opencode_kit::model::FileChangeStatus::Deleted) => {
                        matches!(fallback(m, &file.file), crate::ScriptFileFallback::Diff(_))
                    }
                    _ => true,
                };
            if expandable {
                diff_ids.push(change_id(m, sc, idx));
                let lazy_msg = (!file.is_card()).then_some(m);
                diff_meta.push((
                    &file.file,
                    file.additions,
                    file.deletions,
                    file.is_card() && file.chainable_patch,
                    lazy_msg,
                ));
            } else {
                count_rows += 1;
            }
        }
        let entries: Vec<EstEntry<'_>> = diff_ids
            .iter()
            .zip(diff_meta)
            .map(|(id, (path, add, del, chain, lazy_msg))| EstEntry {
                disc_id: id.as_str(),
                path,
                add,
                del,
                chain,
                lazy_msg,
            })
            .collect();
        let diff_h =
            estimate_entries_height_in(expanded, default_open, session_dir, fallback, &entries);
        let mut card_h = diff_h.unwrap_or(0.0);
        if count_rows > 0 {
            let first_row = if diff_h.is_some() { 31.0 } else { 32.0 };
            card_h += first_row + (count_rows - 1) as f32 * 31.0;
        }
        total += card_h;
        if let Some(meta) = output_at(output_after, &mut key_buf, last.0, last.1, last.2) {
            let script_id = meta.script_id.as_str();
            let out_h = if !expanded.contains(&sub_key(script_id, "output")) {
                20.0
            } else if let Some(lines) = meta.clean_lines {
                let cap = if meta.raw_len > super::log::INLINE { 100.0 } else { 220.0 };
                20.0 + (lines.clamp(1, 11) as f32 * 20.0).min(cap)
            } else {
                let call = Call::from_payload(script_id, "execute", &meta.status, last.4);
                let prefix = super::execute::flat_output_prefix(&call, 4096);
                if meta.raw_len > super::log::INLINE {
                    let lines = prefix.lines().take(5).count().max(1);
                    20.0 + (lines as f32 * 20.0).min(100.0)
                } else {
                    estimate_flat_output_row_in(expanded, script_id, &prefix, meta.raw_len)
                }
            };
            total += (crate::timeline::rhythm::M - 2.0) + out_h;
        }
    }
    total
}

/// Conservative lower-bound height (points) of [`changes`] for `list`, matching block splits,
/// per-path deduplication, non-card count rows, and moved flat-execute `Output` rows.
pub(crate) fn estimate_changes_height<S: TimelineHost>(
    s: &S,
    session: &str,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta>,
) -> f32 {
    let fallback = |msg: &str, path: &str| s.script_file_fallback(session, msg, path, false);
    estimate_changes_height_in(
        s.expanded(),
        s.timeline_detail().expanded(crate::detail::Category::Edit),
        s.session_directory(session),
        &fallback,
        list,
        output_after,
    )
}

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

/// Whether a script file change renders as an expandable accordion row rather than a static
/// `counts_row_summary`. Every inline-patch change, every patchless `Added` (`Created`) or
/// `Modified` change (loaded lazily on expand), and any patchless `Deleted` change with a turn
/// diff available is expandable.
pub(crate) fn is_expandable<S: TimelineHost>(
    s: &S,
    session: &str,
    msg: &str,
    file: &ToolFileSummary,
) -> bool {
    if file.is_card() {
        return true;
    }
    match file.status {
        Some(opencode_kit::model::FileChangeStatus::Deleted) => {
            matches!(
                s.script_file_fallback(session, msg, &file.file, false),
                crate::ScriptFileFallback::Diff(_)
            )
        }
        _ => true,
    }
}

#[inline(never)]
fn has_open_fallback_in(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    steps: &[crate::turns::Step<'_>],
) -> bool {
    let mut any_patchless = false;
    for st in steps {
        if let crate::turns::Step::Change { file, .. } = st
            && !file.is_card()
        {
            if file.status == Some(opencode_kit::model::FileChangeStatus::Deleted) {
                return true;
            }
            any_patchless = true;
        }
    }
    if !any_patchless {
        return false;
    }
    if !default_open && !expanded.any_script_file_active() {
        return false;
    }
    let mut key_buf = String::new();
    for st in steps {
        if let crate::turns::Step::Change {
            msg,
            script,
            index,
            file,
            ..
        } = st
        {
            let shown = relative(&file.file, session_dir);
            let k = write_script_file_disclosure_key(&mut key_buf, msg, script, *index, shown);
            if is_open_in(expanded, k, default_open)
                && steps.iter().any(|other| matches!(other, crate::turns::Step::Change { file: f, .. } if f.file == file.file && !f.is_card()))
            {
                return true;
            }
        }
    }
    false
}

/// Whether `steps` contains an open patchless script file row (or a patchless `Deleted` row
/// whose expandability can change once turn diffs arrive), so enclosing row memos subscribe to
/// [`TimelineHost::script_file_version`] only when needed.
pub(crate) fn has_open_fallback<S: TimelineHost>(
    s: &S,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> bool {
    has_open_fallback_in(
        s.expanded(),
        s.timeline_detail().expanded(crate::detail::Category::Edit),
        s.session_directory(session),
        steps,
    )
}

#[inline(never)]
fn block_has_open_fallback_in(
    expanded: &Disclosures,
    default_open: bool,
    session_dir: Option<&str>,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    expandable: &[usize],
) -> bool {
    if !expandable.iter().any(|&i| !list[i].3.is_card()) {
        return false;
    }
    if !default_open && !expanded.any_script_file_active() {
        return false;
    }
    let mut first_by_path: Vec<(&str, usize, bool)> = Vec::new();
    for &i in expandable {
        let file = list[i].3;
        match first_by_path.iter_mut().find(|x| x.0 == &*file.file) {
            Some(entry) => entry.2 |= !file.is_card(),
            None => first_by_path.push((&file.file, i, !file.is_card())),
        }
    }
    let mut key_buf = String::new();
    first_by_path.into_iter().any(|(path, first_i, has_lazy)| {
        if !has_lazy {
            return false;
        }
        let (m, sc, idx, ..) = list[first_i];
        let shown = relative(path, session_dir);
        let k = write_script_file_disclosure_key(&mut key_buf, m, sc, idx, shown);
        is_open_in(expanded, k, default_open)
    })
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
