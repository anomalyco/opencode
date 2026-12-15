//! Query matching and ranking for the project, worktree, server, and branch switcher steps.

use rune_kit::search::{FoldScratch, FoldSearcher};

use crate::search_fold;

/// Query folded once under the active locale for a full filter pass, reusing scratch buffers.
pub(super) struct QueryMatcher {
    searcher: Option<(String, FoldSearcher, FoldScratch)>,
}

impl QueryMatcher {
    pub(super) fn new(query: &str) -> Self {
        let trimmed = query.trim();
        let searcher = (!trimmed.is_empty()).then(|| (trimmed.to_owned(), FoldSearcher::new(search_fold(), trimmed), FoldScratch::new()));
        Self { searcher }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.searcher.is_none()
    }

    /// Whether any field matches as written, run together across separators (`bloodmo`), or word
    /// by word (`motion blood`). Keeps letter-by-letter fuzzy matching off so unranked steps
    /// (branches, worktrees, servers, and the home row) don't match unrelated names.
    pub(super) fn matches_any(&mut self, fields: &[&str]) -> bool {
        self.is_empty() || self.score_fields(fields, false).is_some()
    }

    /// How well a project row's `fields` match, the best of them (`None`: none does). Its first
    /// field, a project name, may match by its letters in order (`bldmo` finds `blood-motion`);
    /// the rest, folders and servers, only as written, run together across separators or word by
    /// word, so a long path doesn't match every short query.
    pub(super) fn score(&mut self, fields: &[&str]) -> Option<i32> {
        self.score_fields(fields, true)
    }

    fn score_fields(&mut self, fields: &[&str], fuzzy_first: bool) -> Option<i32> {
        let Some((query, searcher, scratch)) = &mut self.searcher else { return None };
        fields
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                opencode_search::score(f, query, fuzzy_first && i == 0)
                    .or_else(|| searcher.contains(f, scratch).then_some(opencode_search::SUBSTRING))
            })
            .max()
    }
}

/// The `items` that match `q`, best first; equal scores, and every item of an empty query, keep
/// their order.
pub(super) fn filter_ranked<T>(q: &str, items: impl IntoIterator<Item = T>, mut score: impl FnMut(&T) -> Option<i32>) -> Vec<T> {
    if q.trim().is_empty() {
        return items.into_iter().collect();
    }
    let mut scored: Vec<(i32, T)> = items.into_iter().filter_map(|t| score(&t).map(|s| (s, t))).collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, t)| t).collect()
}
