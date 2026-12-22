//! Open patchless-fallback checks outlined from [`super`].

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{ToolFileSummary, ToolPayload};

use super::{LINEAR_PATH_LIMIT, find_key_index, is_open_in, ops, push_indexed};
use crate::TimelineHost;
use crate::disclosure::Disclosures;
use crate::tools::{relative, write_script_file_disclosure_key};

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
    let patchless: Option<HashSet<&str>> = (steps.len() > LINEAR_PATH_LIMIT).then(|| {
        let mut set = HashSet::new();
        for st in steps {
            if let crate::turns::Step::Change { file, .. } = st
                && !file.is_card()
            {
                let path: &str = &file.file;
                set.insert(path);
            }
        }
        set
    });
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
            let path: &str = &file.file;
            let shown = relative(path, session_dir);
            let k = write_script_file_disclosure_key(&mut key_buf, msg, script, *index, shown);
            if is_open_in(expanded, k, default_open)
                && match &patchless {
                    Some(set) => set.contains(path),
                    None => steps.iter().any(|other| {
                        matches!(
                            other,
                            crate::turns::Step::Change { file: f, .. }
                                if &*f.file == path && !f.is_card()
                        )
                    }),
                }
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
pub(in super::super) fn block_has_open_fallback_in(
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
    let mut index_by_path: Option<HashMap<&str, usize>> = None;
    for &i in expandable {
        let file = list[i].3;
        let path: &str = &file.file;
        match find_key_index(index_by_path.as_ref(), &first_by_path, path, |x| x.0) {
            Some(idx) => first_by_path[idx].2 |= !file.is_card(),
            None => push_indexed(
                &mut first_by_path,
                &mut index_by_path,
                path,
                (path, i, !file.is_card()),
                |x| x.0,
            ),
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
