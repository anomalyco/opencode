//! Non-generic height-estimation and fallback-expandability helpers outlined from [`super`].

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{ToolFileSummary, ToolPayload};

use super::super::{
    Call, execute, files, log, relative, sub_key, write_file_disclosure_key,
    write_script_file_disclosure_key,
};
use super::{CARD_GAP, ScriptOutputMeta, blocks, change_id, output_at};
use crate::TimelineHost;
use crate::disclosure::{Disclosure, Disclosures};

mod ops {
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;
    use crate::{ScriptFileFallback, TimelineHost};

    pub(super) trait ScriptHeightsOps: 'static {
        fn expanded(&self) -> &Disclosures;
        fn timeline_detail(&self) -> Detail;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn script_file_fallback(
            &self,
            session: &str,
            msg: &str,
            path: &str,
            request_load: bool,
        ) -> ScriptFileFallback<'_>;
    }

    const _: Option<&dyn ScriptHeightsOps> = None;

    impl<S: TimelineHost> ScriptHeightsOps for S {
        fn expanded(&self) -> &Disclosures {
            <S as TimelineHost>::expanded(self)
        }

        fn timeline_detail(&self) -> Detail {
            <S as TimelineHost>::timeline_detail(self)
        }

        fn session_directory(&self, session: &str) -> Option<&str> {
            <S as TimelineHost>::session_directory(self, session)
        }

        fn script_file_fallback(
            &self,
            session: &str,
            msg: &str,
            path: &str,
            request_load: bool,
        ) -> ScriptFileFallback<'_> {
            <S as TimelineHost>::script_file_fallback(self, session, msg, path, request_load)
        }
    }
}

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
    if raw_len > log::INLINE {
        return 120.0;
    }
    let slice =
        &cleaned_prefix[..cleaned_prefix.floor_char_boundary(cleaned_prefix.len().min(4096))];
    let lines = slice.lines().take(11).count().max(1);
    20.0 + (lines as f32 * 20.0).min(220.0)
}

#[inline(never)]
fn estimate_flat_output_row_ops(
    s: &dyn ops::ScriptHeightsOps,
    script_id: &str,
    cleaned_prefix: &str,
    raw_len: usize,
) -> f32 {
    estimate_flat_output_row_in(s.expanded(), script_id, cleaned_prefix, raw_len)
}

/// Conservative lower-bound height (points) of a flat-execute `Output` row (`20 pt` collapsed, or
/// its console height capped at [`crate::tools::CONSOLE_MAX_H`] when `tool:{script_id}/output` is open).
#[inline]
pub(crate) fn estimate_flat_output_row<S: TimelineHost>(
    s: &S,
    script_id: &str,
    cleaned_prefix: &str,
    raw_len: usize,
) -> f32 {
    estimate_flat_output_row_ops(s, script_id, cleaned_prefix, raw_len)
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

const LINEAR_PATH_LIMIT: usize = 16;

#[derive(Clone, Copy)]
enum DiscId<'a> {
    Change(&'a str, &'a str, usize),
    Tool(&'a str),
}

struct LowerBoundItem<'a> {
    disc_id: DiscId<'a>,
    path: &'a str,
    patch_add: u64,
    patch_del: u64,
    patch_count: usize,
    all_chain: bool,
    key_uncertain: bool,
}

enum PathSet<'a> {
    Linear(Vec<&'a str>),
    Hashed(HashSet<&'a str>),
}

impl<'a> PathSet<'a> {
    #[inline]
    fn new(indexed: bool) -> Self {
        if indexed { Self::Hashed(HashSet::new()) } else { Self::Linear(Vec::new()) }
    }

    #[inline]
    fn contains(&self, path: &str) -> bool {
        match self {
            Self::Linear(paths) => paths.iter().any(|&p| p == path),
            Self::Hashed(paths) => paths.contains(path),
        }
    }

    #[inline]
    fn insert(&mut self, path: &'a str) {
        match self {
            Self::Linear(paths) => {
                if !paths.iter().any(|&p| p == path) {
                    paths.push(path);
                }
            }
            Self::Hashed(paths) => {
                paths.insert(path);
            }
        }
    }

    #[inline]
    fn count_absent(&self, is_present: impl Fn(&str) -> bool) -> usize {
        match self {
            Self::Linear(paths) => paths.iter().copied().filter(|&p| !is_present(p)).count(),
            Self::Hashed(paths) => paths.iter().copied().filter(|&p| !is_present(p)).count(),
        }
    }
}

#[inline]
fn find_path_index(
    index: Option<&HashMap<&str, usize>>,
    items: &[LowerBoundItem<'_>],
    path: &str,
) -> Option<usize> {
    match index {
        Some(map) => map.get(path).copied(),
        None => items.iter().position(|it| it.path == path),
    }
}

#[inline]
fn push_lower_bound_item<'a>(
    items: &mut Vec<LowerBoundItem<'a>>,
    index: Option<&mut HashMap<&'a str, usize>>,
    item: LowerBoundItem<'a>,
) {
    let path = item.path;
    let idx = items.len();
    items.push(item);
    if let Some(map) = index {
        map.entry(path).or_insert(idx);
    }
}

#[inline(never)]
fn estimate_files_row_lower_bound_in(
    s: &dyn ops::ScriptHeightsOps,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> Option<f32> {
    let expanded = s.expanded();
    let none_touched = expanded.none_touched();
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    let session_dir = s.session_directory(session);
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
        let indexed = run.len() > LINEAR_PATH_LIMIT;
        let mut items: Vec<LowerBoundItem<'_>> = Vec::new();
        let mut index_by_path: Option<HashMap<&str, usize>> = indexed.then(HashMap::new);
        let mut deleted_plain = PathSet::new(is_change && indexed);
        if is_change {
            for st in run {
                let crate::turns::Step::Change { msg, script, index, file, .. } = st else {
                    continue;
                };
                let path: &str = &file.file;
                if !file.is_card() {
                    if find_path_index(index_by_path.as_ref(), &items, path).is_none() {
                        if file.status == Some(opencode_kit::model::FileChangeStatus::Deleted) {
                            deleted_plain.insert(path);
                        } else {
                            // Patchless Added/Modified is expandable in `script::changes` and owns
                            // the first-change disclosure key when a later patch-bearing edit
                            // merges in.
                            let key_uncertain = deleted_plain.contains(path);
                            push_lower_bound_item(
                                &mut items,
                                index_by_path.as_mut(),
                                LowerBoundItem {
                                    disc_id: DiscId::Change(msg, script, *index),
                                    path,
                                    patch_add: 0,
                                    patch_del: 0,
                                    patch_count: 0,
                                    all_chain: true,
                                    key_uncertain,
                                },
                            );
                        }
                    }
                    continue;
                }
                match find_path_index(index_by_path.as_ref(), &items, path) {
                    Some(idx) => {
                        let it = &mut items[idx];
                        it.patch_add = it.patch_add.saturating_add(file.additions);
                        it.patch_del = it.patch_del.saturating_add(file.deletions);
                        it.patch_count += 1;
                        it.all_chain &= file.chainable_patch;
                    }
                    None => {
                        let key_uncertain = deleted_plain.contains(path);
                        push_lower_bound_item(
                            &mut items,
                            index_by_path.as_mut(),
                            LowerBoundItem {
                                disc_id: DiscId::Change(msg, script, *index),
                                path,
                                patch_add: file.additions,
                                patch_del: file.deletions,
                                patch_count: 1,
                                all_chain: file.chainable_patch,
                                key_uncertain,
                            },
                        );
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
                let step_files = sum.files();
                if index_by_path.is_none()
                    && items.len().saturating_add(step_files.len()) > LINEAR_PATH_LIMIT
                {
                    let mut map = HashMap::with_capacity(items.len());
                    for (idx, it) in items.iter().enumerate() {
                        map.entry(it.path).or_insert(idx);
                    }
                    index_by_path = Some(map);
                }
                for f in step_files {
                    if !f.patch_card {
                        continue;
                    }
                    let path: &str = &f.file;
                    match find_path_index(index_by_path.as_ref(), &items, path) {
                        Some(idx) => {
                            let it = &mut items[idx];
                            it.patch_add = it.patch_add.saturating_add(f.additions);
                            it.patch_del = it.patch_del.saturating_add(f.deletions);
                            it.patch_count += 1;
                            it.all_chain &= f.chainable_patch;
                        }
                        None => push_lower_bound_item(
                            &mut items,
                            index_by_path.as_mut(),
                            LowerBoundItem {
                                disc_id: DiscId::Tool(first_id),
                                path,
                                patch_add: f.additions,
                                patch_del: f.deletions,
                                patch_count: 1,
                                all_chain: f.chainable_patch,
                                key_uncertain: false,
                            },
                        ),
                    }
                }
            }
        }
        let mut run_h = 0.0f32;
        for (idx, item) in items.iter().enumerate() {
            run_h += if idx == 0 { 32.0 } else { 31.0 };
            if item.patch_count > 0 && !item.key_uncertain {
                let open = if none_touched {
                    default_open
                } else {
                    let shown = relative(item.path, session_dir);
                    let k = match item.disc_id {
                        DiscId::Change(msg, script, index) => write_script_file_disclosure_key(
                            &mut key_buf,
                            msg,
                            script,
                            index,
                            shown,
                        ),
                        DiscId::Tool(id) => write_file_disclosure_key(&mut key_buf, id, shown),
                    };
                    is_open_in(expanded, k, default_open)
                };
                if open {
                    let min_lines = if item.patch_count > 1 && item.all_chain {
                        item.patch_add.abs_diff(item.patch_del)
                    } else {
                        item.patch_add.saturating_add(item.patch_del)
                    };
                    run_h += (min_lines.min(180) as f32 * 24.0 - 1.0).max(0.0);
                }
            }
        }
        let plain_headers = deleted_plain
            .count_absent(|p| find_path_index(index_by_path.as_ref(), &items, p).is_some());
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
#[inline]
pub(crate) fn estimate_files_row_lower_bound<S: TimelineHost>(
    s: &S,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> Option<f32> {
    estimate_files_row_lower_bound_in(s, session, steps)
}

#[inline(never)]
fn estimate_file_calls_height_in(
    s: &dyn ops::ScriptHeightsOps,
    session: &str,
    calls: &[Call],
) -> f32 {
    let expanded = s.expanded();
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    let session_dir = s.session_directory(session);
    let Some(first) = calls.first() else {
        return 0.0;
    };
    let entries: Vec<EstEntry<'_>> = calls
        .iter()
        .flat_map(files::raw_entries)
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

/// Conservative lower-bound height (points) of [`crate::tools::file_group`] for `calls`, deduplicating
/// repeated paths and returning `28.0` when pending/empty calls draw only a single trigger.
#[inline]
pub(crate) fn estimate_file_calls_height<S: TimelineHost>(
    s: &S,
    session: &str,
    calls: &[Call],
) -> f32 {
    estimate_file_calls_height_in(s, session, calls)
}

#[inline(never)]
fn estimate_changes_height_in(
    s: &dyn ops::ScriptHeightsOps,
    session: &str,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta>,
) -> f32 {
    let fallback_fn = |msg: &str, path: &str| s.script_file_fallback(session, msg, path, false);
    let fallback = &fallback_fn;
    let expanded = s.expanded();
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    let session_dir = s.session_directory(session);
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
                let cap = if meta.raw_len > log::INLINE { 100.0 } else { 220.0 };
                20.0 + (lines.clamp(1, 11) as f32 * 20.0).min(cap)
            } else {
                let call = Call::from_payload(script_id, "execute", &meta.status, last.4);
                let prefix = execute::flat_output_prefix(&call, 4096);
                if meta.raw_len > log::INLINE {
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

/// Conservative lower-bound height (points) of [`super::changes`] for `list`, matching block splits,
/// per-path deduplication, non-card count rows, and moved flat-execute `Output` rows.
#[inline]
pub(crate) fn estimate_changes_height<S: TimelineHost>(
    s: &S,
    session: &str,
    list: &[(&str, &str, usize, &ToolFileSummary, &ToolPayload)],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta>,
) -> f32 {
    estimate_changes_height_in(s, session, list, output_after)
}

#[inline(never)]
fn is_expandable_in(
    s: &dyn ops::ScriptHeightsOps,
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

/// Whether a script file change renders as an expandable accordion row rather than a static
/// `counts_row_summary`. Every inline-patch change, every patchless `Added` (`Created`) or
/// `Modified` change (loaded lazily on expand), and any patchless `Deleted` change with a turn
/// diff available is expandable.
#[inline]
pub(crate) fn is_expandable<S: TimelineHost>(
    s: &S,
    session: &str,
    msg: &str,
    file: &ToolFileSummary,
) -> bool {
    is_expandable_in(s, session, msg, file)
}

#[inline(never)]
fn has_open_fallback_in(
    s: &dyn ops::ScriptHeightsOps,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> bool {
    let expanded = s.expanded();
    let default_open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    let session_dir = s.session_directory(session);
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
#[inline]
pub(crate) fn has_open_fallback<S: TimelineHost>(
    s: &S,
    session: &str,
    steps: &[crate::turns::Step<'_>],
) -> bool {
    has_open_fallback_in(s, session, steps)
}

#[inline(never)]
pub(super) fn block_has_open_fallback_in(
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
