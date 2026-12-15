//! Validate a pending reveal against a refreshed transcript index.

use rune_kit::search::Fold;

use crate::FindHost;
use crate::scan::Answer;
use crate::transcript_index::{Index, Results};

/// Whether the active occurrence in `Answer::Complete` still exists with identical source ranges
/// in `open.index` (guards `PendingReveal` if an index-only update landed before `CommitReveal`).
pub(crate) fn active_occurrence_still_valid(s: &dyn FindHost) -> bool {
    let Some((shape, results, index, active)) = s.find().open().and_then(|o| match &o.answer {
        Answer::Complete { shape, results, .. } => Some((*shape, results, o.index.as_deref(), s.find().active_index())),
        _ => None,
    }) else {
        return false;
    };
    occurrence_valid_in_index(s, shape, results, index, active)
}

fn occurrence_valid_in_index(
    s: &dyn FindHost,
    answer_shape: u64,
    results: &Results,
    index: Option<&Index>,
    active: usize,
) -> bool {
    let Some(index) = index else { return true };
    if index.source.shape == answer_shape {
        return true;
    }
    let fold = Fold::for_language(s.search_fold_language());
    results.locate(active).is_some_and(|(hit, local)| {
        index.row_of(&hit.key).is_some_and(|r| index.matches(r, s.find().query(), fold).get(local) == hit.ranges.get(local))
    })
}
