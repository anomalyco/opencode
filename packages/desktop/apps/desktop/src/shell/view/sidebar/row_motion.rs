//! How a session row moves in the sidebar, in either sort (Recent's list and Manual's sections),
//! one model, Kit's: a row leaving a place fades out where it is while its slot folds shut, a row
//! arriving fades in where it lands while its slot folds open, and the rows around them glide on
//! `GLIDE`. Nothing flies across other rows. A drag is the one exception: the lifted row follows
//! the pointer and the rows it passes step aside on `GLIDE`.

use rune::{Spring, SpringPair, Transition};

/// What the rows move on: slots folding, neighbours gliding, rows stepping aside. Critical,
/// never bouncy.
pub(crate) const GLIDE: Spring = Spring::new(0.26, 0.0);

/// A row fading in where it lands or out where it was, with a slight 0.96 scale; nothing under
/// Reduce Motion.
pub(crate) fn fade(reduced_motion: bool) -> Transition {
    if reduced_motion {
        return Transition::none();
    }
    Transition::scale(0.96).springs(SpringPair::new(Spring::new(0.22, 0.0), Spring::new(0.20, 0.0)))
}

/// A section's rows folding shut or open, in either sort: a soft wipe from the top while they
/// fade, as the rows below glide on `GLIDE`; nothing under Reduce Motion.
pub(crate) fn fold(reduced_motion: bool) -> Transition {
    if reduced_motion {
        return Transition::none();
    }
    let mut t = Transition::reveal(rune::Edge::Top).springs(SpringPair::new(GLIDE, Spring::new(0.22, 0.0)));
    let wipe = Some(rune::Reveal { edge: rune::Edge::Top, feather: 10.0 });
    (t.insertion.reveal, t.removal.reveal) = (wipe, wipe);
    t.combined(Transition::opacity())
}

/// Which of `next`'s rows jumped since `prev`, the rows of one place (a section) in order: the
/// fewest rows whose leaving and arriving explains the new order, those off a longest increasing
/// run of their old places. When B replies and jumps above A, only B jumped; A just glides down
/// a row. Of two equal runs the one keeping the rows that moved down wins, so a row that moved up
/// is the one that jumped. Rows new to `next` aren't counted.
///
/// Returned slices borrow from `prev` (every jumped row came from `prev`), so callers can mutate
/// `next`'s backing storage without cloning the returned strings.
pub(crate) fn jumped<'a>(prev: &[&'a str], next: &[&str]) -> Vec<&'a str> {
    let placed: Vec<usize> = if prev.len() > 8 {
        let mut index = rustc_hash::FxHashMap::with_capacity_and_hasher(prev.len(), Default::default());
        for (at, &uid) in prev.iter().enumerate() {
            index.entry(uid).or_insert(at);
        }
        next.iter().filter_map(|&uid| index.get(uid).copied()).collect()
    } else {
        next.iter().filter_map(|&uid| prev.iter().position(|&p| p == uid)).collect()
    };
    // Patience sorting: `tails[k]` ends the run of length `k + 1` with the smallest old place.
    let mut tails: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = vec![None; placed.len()];
    for (i, &at) in placed.iter().enumerate() {
        let k = tails.partition_point(|&t| placed[t] < at);
        before[i] = k.checked_sub(1).map(|j| tails[j]);
        if k == tails.len() {
            tails.push(i);
        } else {
            tails[k] = i;
        }
    }
    let mut kept = vec![false; placed.len()];
    let mut at = tails.last().copied();
    while let Some(i) = at {
        kept[i] = true;
        at = before[i];
    }
    placed.iter().zip(kept).filter(|(_, kept)| !kept).map(|(&at, _)| prev[at]).collect()
}
