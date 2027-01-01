//! Lists cut short at a limit: a parent's subagents and a project's sessions.

use super::{More, MoreOf, PROJECT_LIMIT, SessionEntry, ViewInput, listed_in_full_id};

/// The first `limit` of `children`, plus any that `must` show, preserving order
/// (`capChildren`, `packages/app/src/shell/navigation/view.ts`, `opencode#68891`).
pub(super) fn cap(children: &[usize], limit: usize, must: impl Fn(usize) -> bool) -> Vec<usize> {
    if children.len() <= limit {
        return children.to_vec();
    }
    let forced_count = children.iter().copied().filter(|&c| must(c)).count();
    let mut rest_budget = limit.saturating_sub(forced_count);
    let mut out = Vec::with_capacity(children.len().min(limit.max(forced_count)));
    for &c in children {
        if must(c) {
            out.push(c);
        } else if rest_budget > 0 {
            rest_budget -= 1;
            out.push(c);
        }
    }
    out
}

/// Cuts a project's `entries` to its first `PROJECT_LIMIT` sessions plus any that `must` show,
/// each with the subagents under it, and returns the rest. A `View all` row follows the last one
/// kept. Once pressed (`listed_in_full_id`) nothing is cut and the row reads `Show less`.
pub(super) fn cut_project(
    entries: &mut Vec<SessionEntry>,
    section: &str,
    input: &ViewInput,
    must: impl Fn(usize) -> bool,
) -> Vec<SessionEntry> {
    let roots: Vec<usize> = entries.iter().filter(|e| e.depth == 0).map(|e| e.idx).collect();
    let kept = cap(&roots, PROJECT_LIMIT, must);
    if kept.len() == roots.len() {
        return Vec::new();
    }
    let expanded = input.collapsed.contains(&listed_in_full_id(section));
    let mut cut = Vec::new();
    if !expanded {
        let mut kept = kept.into_iter().peekable();
        let mut keep = false;
        for e in std::mem::take(entries) {
            if e.depth == 0 {
                keep = kept.next_if_eq(&e.idx).is_some();
            }
            if keep { entries.push(e) } else { cut.push(e) }
        }
    }
    if let Some(last) = entries.last_mut() {
        last.more.push(More { of: MoreOf::Project { section: section.to_owned() }, count: roots.len(), depth: 0, expanded });
    }
    cut
}
