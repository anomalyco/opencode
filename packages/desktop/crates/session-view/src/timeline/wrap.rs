//! How a timeline row wraps what it shows: the spring it glides on, whether it folds open and
//! shut under its header, and the clip it keeps while it folds. A fold is the innermost row
//! containing the body that toggled that moves on the fold's spring; a container row above it
//! (`c-` tool groups) never feathers the rows it holds, so a child's fold can't fade or clip
//! the cards beside it (#1362).

use rune::{El, col, el};

use crate::TimelineHost;

use super::{RowContent, RowSpec, turn_words};

impl RowSpec {
    /// A row that folds open and shut under its header, held in `expanded` by its row key or
    /// the key its body toggles ([Self::disclosure]): a tool group, a row of thoughts, a call on
    /// its own row, a question, a notice, or the quiet Compacted divider's summary.
    pub(super) fn folds(&self) -> bool {
        // Activity groups (`c-`), thoughts on a row of their own (`th-`), calls on their own row
        // (`p-`), a turn's last error (`e-`), a notice (`n-`), a question (`q-`), and the quiet
        // Compacted divider's summary.
        self.key.starts_with("c-")
            || self.key.starts_with("th-")
            || self.key.starts_with("p-")
            || self.key.starts_with("e-")
            || self.key.starts_with("n-")
            || self.key.starts_with("q-")
            || matches!(self.content, RowContent::Compaction { piece: crate::compaction::Piece::Quiet, .. })
    }

    /// The disclosure key the fold a row holds open toggles: a thought row's own row (`th-`)
    /// opens `r-{msg}-{index}`, a question row (`q-`) opens `question-{id}`, a call's row
    /// (`p-`) opens its call (`tool:{id}`), a notice's event row (`n-`) opens `ev-{id}`, a
    /// changed-files row (`td-`) opens its `turn-diff:{id}`, and a turn's group keeps what its
    /// block was built with (`RowContent::Turn`'s `fold`: a group of thoughts alone opens by
    /// its first thought's row, work alone by its events row).
    pub(super) fn disclosure(&self) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        if let RowContent::Turn { fold, .. } = &self.content
            && !fold.is_empty()
        {
            return Cow::Borrowed(fold.as_str());
        }
        let fit = |head: &str, next: &str| self.key.strip_prefix(head).map(|rest| Cow::Owned(format!("{next}{rest}")));
        fit("th-", "r-")
            .or_else(|| fit("q-", "question-"))
            .or_else(|| fit("p-", "tool:"))
            .or_else(|| fit("n-", "ev-"))
            .or_else(|| fit("td-", "turn-diff:"))
            .unwrap_or(Cow::Borrowed(self.key.as_str()))
    }

    /// Whether the fold this row holds is springing shut, so the row clips what it shows while
    /// its height falls: the disclosure's own state, or a failed question's tool error card,
    /// which folds by the call's key (`tool:{id}`) rather than the question's.
    fn shutting<S: TimelineHost>(&self, s: &S) -> bool {
        if crate::disclosure::is_shutting(s, &self.disclosure()) {
            return true;
        }
        if let Some(id) = self.key.strip_prefix("p-") {
            let base = crate::tools::key(id);
            return crate::disclosure::is_shutting(s, &format!("{base}/output"))
                || crate::disclosure::is_shutting(s, &format!("{base}-error"));
        }
        self.key.strip_prefix("q-").is_some_and(|id| crate::disclosure::is_shutting(s, &crate::tools::key(id)))
    }

    /// The disclosure key of the fold a prompt row holds open: its long prompt (`fold.rs`), or
    /// one of its clamped quotes (`user_quotes`), for a row that glides on the fold's spring
    /// rather than the stack's. `Some(closing)` while one of them is folding shut, to clip it.
    pub(super) fn prompt_fold<S: TimelineHost>(&self, s: &S) -> Option<bool> {
        let id = self.key.strip_prefix("u-")?;
        if !matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. }) {
            return None;
        }
        let expanded = s.expanded();
        if expanded.none_touched() {
            return None;
        }
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        let prompt_present = prompt_state.is_some();
        let prompt_shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
        let quote_open = expanded.iter().any(|k| k.strip_prefix("quote-open:").and_then(|r| r.strip_prefix(id)).is_some_and(|r| r.starts_with(':')));
        let quote_shutting = expanded.any_shutting_parts("quote-open:", id, ":");
        (prompt_present || quote_open || quote_shutting).then_some(prompt_shutting || quote_shutting)
    }

    pub(super) fn wrap<S: TimelineHost>(&self, s: &S, el: El) -> El {
        self.wrap_row(s, None, el, None, crate::style::content_w(), 0.0)
    }

    pub(super) fn wrap_at<S: TimelineHost>(&self, s: &S, max_w: f32, pl: f32, el: El) -> El {
        self.wrap_row(s, None, el, None, max_w, pl)
    }

    pub(super) fn wrap_tail<S: TimelineHost>(&self, s: &S, el: El, fold: super::tail::TailFold) -> El {
        self.wrap_row(s, None, el, Some(fold), crate::style::content_w(), 0.0)
    }

    /// A prompt's row: [`Self::wrap`] with its turn heading first, so a reader reaches the
    /// heading, then the prompt.
    pub(super) fn wrap_turn<S: TimelineHost>(&self, s: &S, turn: (usize, usize), more: bool, text: &str, bubble: El) -> El {
        if !s.assistive() {
            return self.wrap(s, bubble);
        }
        // Out of layout and drawing nothing: the row's top line, for a reader's heading keys.
        // The count and place are in its words, true whether the other turns are mounted or not.
        let heading = el()
            .key("turn-heading")
            .absolute(0.0, 0.0)
            .w_full()
            .h(1.0)
            .role("heading")
            .level(2)
            .label(turn_words(turn, more, text));
        self.wrap_row(s, Some(heading), bubble, None, crate::style::content_w(), 0.0)
    }

    fn wrap_row<S: TimelineHost>(&self, s: &S, heading: Option<El>, el: El, tail_fold: Option<super::tail::TailFold>, max_w: f32, pl: f32) -> El {
        // The room between two rows is the upper row's, under what it shows (`rhythm`).
        let row = col().w_full().max_w(max_w).pb(self.room_under(s));
        let row = if pl > 0.0 { row.pl(pl) } else { row };
        let row = row.children(heading).child(el);
        let row = if matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. }) && s.smooth_timeline() {
            row.joined_row_face("bubble")
        } else { row };
        let k = s.knobs();
        if self.streaming {
            row.streaming(true).on_growth_settled_tx(crate::working::on_growth_settled::<S>)
        } else if matches!(self.content, RowContent::TurnTail { .. }) {
            // The running turn's tail glides on the actions spring for normal status/footer
            // transitions, and on the disclosure fold spring (matching standalone `th-` thoughts)
            // for as long as its live thinking body is open or shutting.
            match tail_fold.unwrap_or(super::tail::TailFold::Actions) {
                super::tail::TailFold::Closing => {
                    row.clip_soft(0.0).fold_glide(crate::disclosure::fold(k)).fold_feather(k.get(&crate::disclosure::FOLD_FEATHER))
                }
                super::tail::TailFold::Open => {
                    row.fold_glide(crate::disclosure::fold(k)).fold_feather(0.0)
                }
                super::tail::TailFold::Actions => {
                    row.fold_glide(crate::knobs::actions_tail(k))
                }
            }
        } else if let Some(closing) = self.prompt_fold(s) {
            // A long prompt or a clamped quote folding glides on the fold's own spring, so it
            // matches the disclosures beside it instead of the stack's slower arrival.
            let row = if closing { row.clip_soft(0.0) } else { row };
            row.fold_glide(crate::disclosure::fold(k)).fold_feather(0.0)
        } else if matches!(self.content, RowContent::PendingFooter) {
            // Moves on the exact same SLIDE spring as the steer bubbles above it; soft 12 pt
            // feather ensures delivery unmount never hard-slices the label while collapsing.
            row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(12.0)
        } else if matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. }) {
            // Joined steers collapse meta-room 28 -> 0 pt smoothly on the house glide spring.
            row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
        } else if self.folds() {
            // A fold glides on its own quick spring, however long it is. Shutting, what it showed
            // hangs below the header until it unmounts, and Rune clips a row only while its height
            // moves: a short group lands first, and its steps flashed over the rows below (t1107).
            // An open group is a container: a tool or file toggling inside it moves its height, so
            // it feathers nothing and its cards and trailing Output rows are never faded or
            // clipped by a child's fold (#1362). Only the row folding itself shut feathers.
            let closing = self.shutting(s);
            let rising_tall = s.expanded().opening_tail_skip(&self.disclosure()).is_some_and(|skip| skip > 0);
            let row = if closing { row.clip_soft(0.0) } else { row };
            let feather = if closing { k.get(&crate::disclosure::FOLD_FEATHER) } else { 0.0 };
            let spring = if rising_tall { crate::knobs::growth(k) } else { crate::disclosure::fold(k) };
            row.fold_glide(spring).fold_feather(feather)
        } else if matches!(self.content, RowContent::TurnDiff { .. }) {
            // Changed files open and shut their own height (`turn_diff`), so the row is their
            // innermost owner and glides on the fold's spring. Shutting, the files past the
            // first five fold away under its clip while the row springs from N files to five.
            let closing = crate::disclosure::is_shutting(s, &self.disclosure());
            let row = if closing { row.clip_soft(0.0) } else { row };
            row.fold_glide(crate::disclosure::fold(k)).fold_feather(k.get(&crate::disclosure::FOLD_FEATHER))
        } else {
            // Finished content opens in one quick glide, which a pinned timeline follows.
            row.arrives_whole()
        }
    }
}
