//! How a timeline row wraps what it shows: the spring it glides on, whether it folds open and
//! shut under its header, and the clip it keeps while it folds. A fold is the innermost row
//! containing the body that toggled that moves on the fold's spring. An open tool group softens
//! only its moving bottom inset, leaving the rail and the cards beside a fold clear (#1362).

use rune::{El, col, el};

use crate::TimelineHost;
use crate::detail::Category;

use super::{RowContent, RowSpec, TurnRowKind, turn_words};

/// Bottom feather (points) for compact single-line 28 pt rows (`Subagent`, `CompactionQueued`,
/// and closed `folds()` triggers) so a 24 pt stack mask neither buries a 28 pt arrival nor leaves
/// a 0 pt razor cut.
const COMPACT_FEATHER: f32 = 10.0;
/// Bottom feather (points) for subtle 16 pt turn hairline dividers (`d-*`).
const DIVIDER_FEATHER: f32 = 6.0;

/// How a foldable row ([`RowSpec::folds`]) clips and feathers its moving bottom edge.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FoldEdge {
    /// Open container or multi-line error: leave nested folds to their own rows.
    Open,
    /// Springing shut (`Disclosure::Shutting`): clips and feathers over `FOLD_FEATHER`.
    Closing,
    /// Closed single-line 28 pt trigger: enters with a proportional 10 pt bottom feather.
    Closed,
}

impl RowSpec {
    /// Whether this row is still live inside `proj` and must bypass the settled stamp cache.
    #[inline]
    pub(super) fn is_live_turn_row(&self, proj: &super::Projection) -> bool {
        match &self.content {
            RowContent::Turn { start, end, detail, .. } => {
                let turn_live = proj.turn_bounds(*start, *end, detail.live).1;
                turn_live && (detail.live || detail.shimmers)
            }
            RowContent::TurnText { live, .. } => *live,
            RowContent::TurnTail { .. }
            | RowContent::Pending { .. }
            | RowContent::PendingFooter
            | RowContent::PendingNotice(..)
            | RowContent::CompactionQueued(_) => true,
            _ => false,
        }
    }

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
    /// block was built with (`TurnRowKind::Group`'s / `TurnRowKind::Fallback`'s `fold`: a group of
    /// thoughts alone opens by its first thought's row, work alone by its events row).
    pub(super) fn disclosure(&self) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        if let RowContent::Turn { detail, .. } = &self.content
            && let super::TurnRowKind::Group { fold: Some(fold), .. }
            | super::TurnRowKind::Fallback { fold: Some(fold) } = &detail.kind
        {
            return Cow::Borrowed(fold);
        }
        if let RowContent::PendingNotice(id, _, _) = &self.content {
            return Cow::Owned(format!("ev-{id}"));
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
        if let Some(id) = self.key.strip_prefix("c-ev-")
            && crate::disclosure::is_shutting(s, &format!("ev-{id}"))
        {
            return true;
        }
        if let Some(id) = self.key.strip_prefix("p-") {
            let base = crate::tools::key(id);
            return crate::disclosure::is_shutting(s, &format!("{base}/output"))
                || crate::disclosure::is_shutting(s, &format!("{base}-error"));
        }
        self.key.strip_prefix("q-").is_some_and(|id| crate::disclosure::is_shutting(s, &crate::tools::key(id)))
    }

    /// Only a group with its own disclosure has a rail and a virtual stack of steps.
    /// Thought-only and work-only groups fold by a different key.
    /// The group can finish streaming before its last step has finished sliding in.
    fn tool_group(&self) -> bool {
        let RowContent::Turn { detail, .. } = &self.content else { return false };
        match detail.kind {
            TurnRowKind::Group { fold: None, .. } => true,
            TurnRowKind::Fallback { fold: None } => self.key.starts_with("c-") && !self.key.starts_with("c-ev-"),
            _ => false,
        }
    }

    /// Classifies a foldable row's bottom-edge feather phase (`Open`, `Closing`, or `Closed`).
    /// Multi-line rows (`e-`, `Calls::Files`) and any unmatched disclosure default to `Open`
    /// (`0.0` feather) so outer rows never clip or fade nested cards (#1362).
    fn fold_edge_state<S: TimelineHost>(&self, s: &S, body_open: Option<bool>) -> FoldEdge {
        if self.shutting(s) {
            return FoldEdge::Closing;
        }
        if let Some(open) = body_open {
            return if open { FoldEdge::Open } else { FoldEdge::Closed };
        }
        let detail = s.timeline_detail();
        let closed = if self.key.starts_with("th-") {
            !crate::disclosure::is_open(s, &self.disclosure(), detail.expanded(Category::Thinking))
        } else if self.key.starts_with("c-") {
            let d = self.disclosure();
            let ev_open = self.key.strip_prefix("c-ev-").is_some_and(|id| s.expanded().contains(&format!("ev-{id}")));
            !crate::disclosure::is_open(s, &d, d.starts_with("r-") && detail.expanded(Category::Thinking)) && !ev_open
        } else if self.key.starts_with("n-")
            || matches!(self.content, RowContent::Compaction { piece: crate::compaction::Piece::Quiet, .. })
        {
            !s.expanded().contains(&self.disclosure())
        } else {
            // `e-` (`RowContent::Error`) and any unmatched disclosure stay at `0.0` feather (#1362).
            false
        };
        if closed { FoldEdge::Closed } else { FoldEdge::Open }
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
        self.wrap_row(s, None, el, None, None, crate::style::content_w(), 0.0, self.streaming, None)
    }

    pub(super) fn wrap_text<S: TimelineHost>(
        &self,
        s: &S,
        max_w: f32,
        pl: f32,
        streaming: bool,
        landing: Option<crate::working::LandingOwner>,
        el: El,
    ) -> El {
        self.wrap_row(s, None, el, None, None, max_w, pl, streaming, landing)
    }

    pub(super) fn wrap_question<S: TimelineHost>(
        &self,
        s: &S,
        id: &str,
        status: &opencode_kit::model::ToolStatus,
        payload: &opencode_kit::model::ToolPayload,
        el: El,
    ) -> El {
        let open = crate::question_row::is_open(s, id, status, payload);
        self.wrap_row(s, None, el, None, Some(open), crate::style::content_w(), 0.0, self.streaming, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_calls<S: TimelineHost>(
        &self,
        s: &S,
        session: &str,
        kind: crate::turns::Calls,
        steps: &[crate::turns::Step<'_>],
        live: bool,
        after_changes: bool,
        el: El,
    ) -> El {
        let open = match kind {
            crate::turns::Calls::Files => true,
            crate::turns::Calls::Reads => s.expanded().contains(&self.disclosure()),
            crate::turns::Calls::One => steps.first().and_then(crate::turns::Step::tool_ref).is_some_and(|t| {
                !t.files.is_empty() || {
                    let cx = crate::tools::Ctx { session, live, sticky: 0.0 };
                    let call = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
                    crate::tools::shows_body_with(s, cx, &call, after_changes)
                }
            }),
        };
        self.wrap_row(s, None, el, None, Some(open), crate::style::content_w(), 0.0, self.streaming, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_block<S: TimelineHost>(
        &self,
        s: &S,
        session: &str,
        blocks: &[crate::turns::Block<'_>],
        block: usize,
        live: bool,
        flat_exec: bool,
        el: El,
    ) -> El {
        match blocks.get(block) {
            Some(crate::turns::Block::Question { id, status, payload, .. }) => {
                self.wrap_question(s, id, status, payload, el)
            }
            Some(crate::turns::Block::Calls { kind, steps, .. }) => {
                let after = *kind == crate::turns::Calls::One
                    && flat_exec
                    && steps.first().and_then(crate::turns::Step::tool_ref).is_some_and(|t| {
                        crate::turns::script_output_for_blocks(blocks, true).after_changes.contains(t.id)
                    });
                self.wrap_calls(s, session, *kind, steps, live, after, el)
            }
            _ => self.wrap(s, el),
        }
    }

    pub(super) fn wrap_tail<S: TimelineHost>(&self, s: &S, el: El, fold: super::tail::TailFold) -> El {
        self.wrap_row(s, None, el, Some(fold), None, crate::style::content_w(), 0.0, self.streaming, None)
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
        self.wrap_row(s, Some(heading), bubble, None, None, crate::style::content_w(), 0.0, self.streaming, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_row<S: TimelineHost>(
        &self,
        s: &S,
        heading: Option<El>,
        el: El,
        tail_fold: Option<super::tail::TailFold>,
        body_open: Option<bool>,
        max_w: f32,
        pl: f32,
        streaming: bool,
        landing: Option<crate::working::LandingOwner>,
    ) -> El {
        // Inter-turn and pre-divider spacing lives in standalone `RowContent::Gap` rows so
        // collapsible rows clip cleanly at their own bottom edge without overhanging padding.
        let row = col().w_full().max_w(max_w);
        let row = if pl > 0.0 { row.pl(pl) } else { row };
        let row = row.children(heading).child(el);
        if s.software_decorative_reduced() {
            return if streaming {
                row
            } else if matches!(self.content, RowContent::PendingFooter) {
                row.fold_glide(rune::Spring::NONE).fold_feather(0.0).transition(rune::Transition::none())
            } else if matches!(
                self.content,
                RowContent::TurnTail { .. }
                    | RowContent::User { .. }
                    | RowContent::Pending { .. }
                    | RowContent::TurnFooter { .. }
                    | RowContent::TurnDiff { .. }
                    | RowContent::CompactionQueued(_)
                    | RowContent::TurnDivider(_)
            ) || self.folds()
                || self.key.starts_with("a-")
                || self.prompt_fold(s).is_some()
            {
                row.fold_glide(rune::Spring::NONE).fold_feather(0.0)
            } else {
                row
            };
        }
        let smooth = s.smooth_timeline();
        let mut row = if matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. }) && smooth {
            row.joined_row_face("bubble")
        } else { row };
        let k = s.knobs();
        let claiming = landing.as_ref().is_some_and(|owner| s.working_state().settling_owner(owner));
        // While settling the row is unshaped: write its laid-out target and release Copy immediately
        // when drawn already rests at target, or wake once on first paint if never drawn yet.
        if claiming
            && let Some(owner) = &landing
            && let Some([drawn, target]) = s.ends().recall.marks(&owner.session).drawn_and_target(&owner.row_key)
        {
            let owner = owner.clone();
            row = row.on_layout_tx(move |s: &mut S, rect, tx| {
                target.set(rect);
                let [_, _, dw, dh] = drawn.get();
                if dh > 0.0 && dw > 0.0 && (dh - rect[3]).abs() < 0.001 && (dw - rect[2]).abs() < 0.001 {
                    crate::working::on_growth_settled_row::<S>(s, tx, owner.clone());
                } else {
                    tx.live_only();
                    if dh <= 0.0 || dw <= 0.0 {
                        tx.wake_after(std::time::Duration::ZERO);
                    }
                }
            });
        }
        // Register the owning row's handler while settling, even after it stops streaming: the
        // ordinary text row would otherwise drop the callback before its final growth lands.
        if streaming || claiming {
            let owner = landing.clone();
            let row = if streaming { row.streaming(true) } else { row };
            row.on_growth_settled_tx(move |s: &mut S, tx: &mut rune::Tx| {
                if let Some(owner) = &owner {
                    crate::working::on_growth_settled_row::<S>(s, tx, owner.clone());
                }
            })
        } else if matches!(self.content, RowContent::TurnTail { .. }) {
            // The running turn's tail glides on `growth(k)` (`0.32 s`) in smooth mode (matching
            // arriving closed/compact rows) or `actions_tail(k)` (`0.34 s`) in plain mode for
            // normal status/footer transitions, on `SLIDE` with zero feather while landing under a
            // newly submitted prompt (matching `Gap` and `User` so `[gap, u-msg, tail]` link into
            // one sequential growth run), and on the disclosure fold spring (matching standalone
            // `th-` thoughts) for as long as its live thinking body is open or shutting.
            match tail_fold.unwrap_or(super::tail::TailFold::Actions) {
                super::tail::TailFold::Landing => {
                    row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
                }
                super::tail::TailFold::Actions => {
                    let spring = if smooth { crate::knobs::growth(k) } else { crate::knobs::actions_tail(k) };
                    row.fold_glide(spring)
                }
            }
        } else if matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. })
            && (!smooth || s.reduced_motion())
        {
            // An instant close forgets the disclosure, so prompt_fold can already be None.
            row.fold_glide(rune::Spring::NONE).fold_feather(0.0)
        } else if let Some(closing) = self.prompt_fold(s) {
            // A long prompt or a clamped quote folding glides on the fold's own spring, so it
            // matches the disclosures beside it instead of the stack's slower arrival.
            let row = if closing { row.clip_soft(0.0) } else { row };
            let spring = if crate::disclosure::springing(s) { crate::disclosure::fold(k) } else { rune::Spring::NONE };
            row.fold_glide(spring).fold_feather(0.0)
        } else if matches!(self.content, RowContent::PendingFooter) {
            // Moves on the exact same SLIDE spring as the steer bubbles above it; soft 12 pt
            // feather ensures delivery unmount never hard-slices the label while collapsing.
            // Enter holds opacity at 0 while `presence < 0.45` so the first rising steer bubble
            // clears the footer band before "Pending" eases in, keeps opacity at 1.0 while mounted
            // across subsequent steers, and fades smoothly out on delivery unmount.
            let row = row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(12.0);
            if smooth && !s.reduced_motion() {
                let mut tr = rune::Transition::opacity()
                    .springs(rune::SpringPair::new(opencode_ui::roll::SLIDE, rune::Spring::new(0.16, 0.0)));
                tr.insertion.opacity_window = (0.45, 1.0);
                row.transition(tr)
            } else {
                row.transition(rune::Transition::none())
            }
        } else if matches!(self.content, RowContent::User { .. } | RowContent::Pending { .. }) {
            // A prompt rising in the timeline instead of above it needs a soft
            // reveal at the growth edge. The feather disappears at rest.
            row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(12.0)
        } else if matches!(self.content, RowContent::TurnFooter { .. }) {
            // Sealed footers grow their bottom room without feathering Copy/meta.
            row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
        } else if self.folds() {
            // Interactive open/close glides on the quick disclosure fold spring (`0.20 s`).
            // Shutting, what it showed hangs below the header until it unmounts, and Rune clips a
            // row only while its height moves: a short group lands first, and its steps flashed
            // over the rows below (t1107). A closed row keeps a 10 pt feather; in smooth
            // mode it glides on `growth(k)` (`0.32 s`, matching `TurnTail`) so newly arriving
            // closed tool rows never outrun a shrinking `TurnTail` or reverse rows downward.
            let disc_state = s.expanded().get(&self.disclosure());
            let rising_tall = matches!(disc_state, Some(crate::disclosure::Disclosure::OpeningTail { skip, .. }) if skip > 0);
            let shutting_tail = matches!(disc_state, Some(crate::disclosure::Disclosure::Shutting { skip, .. }) if skip > 0);
            let fold_edge = k.get(&crate::disclosure::FOLD_FEATHER);
            let edge = self.fold_edge_state(s, body_open);
            let (row, feather) = match edge {
                FoldEdge::Closing => (row.clip_soft(0.0), if shutting_tail { 0.0 } else { fold_edge }),
                // A new virtual step can land at full height while the group still grows.
                // Then only this clip crosses the ink. Stay inside the rail's bottom inset
                // so neither the rail nor the preceding step dims as the edge starts moving.
                FoldEdge::Open if matches!(disc_state, Some(crate::disclosure::Disclosure::Open))
                    && self.tool_group() && !s.reduced_motion() => (row, crate::style::TRIGGER_INSET.min(fold_edge)),
                FoldEdge::Open => (row, 0.0),
                FoldEdge::Closed => (row, COMPACT_FEATHER.min(fold_edge)),
            };
            // Prepending a measured prefix isn't a second open. Land the outer
            // extent with the inner rows; stick_bottom or the detached keep
            // then consumes exactly this delta without cutting a live sibling.
            let spring = if matches!(disc_state, Some(crate::disclosure::Disclosure::SettlingTail { .. })) {
                rune::Spring::NONE
            } else if rising_tall || (smooth && edge == FoldEdge::Closed) {
                crate::knobs::growth(k)
            } else {
                crate::disclosure::fold(k)
            };
            row.fold_glide(spring).fold_feather(feather)
        } else if matches!(self.content, RowContent::TurnDiff { .. }) {
            // Changed files open and shut their own height (`turn_diff`), so the row is their
            // innermost owner and glides on the fold's spring. Shutting, the files past the
            // first five fold away under its clip while the row springs from N files to five.
            let closing = crate::disclosure::is_shutting(s, &self.disclosure());
            let row = if closing { row.clip_soft(0.0) } else { row };
            row.fold_glide(crate::disclosure::fold(k)).fold_feather(k.get(&crate::disclosure::FOLD_FEATHER))
        } else if self.key.starts_with("a-") || matches!(self.content, RowContent::CompactionQueued(_)) {
            // Compact single-line subagent events and queued-compaction dividers use a proportional
            // 10 pt bottom feather (on `growth(k)` in smooth mode so arrivals match `TurnTail`
            // without overshoot, or `disclosure::fold(k)` in plain mode).
            let feather = COMPACT_FEATHER.min(k.get(&crate::disclosure::FOLD_FEATHER));
            let spring = if smooth { crate::knobs::growth(k) } else { crate::disclosure::fold(k) };
            row.fold_glide(spring).fold_feather(feather)
        } else if matches!(self.content, RowContent::TurnDivider(_)) {
            let feather = DIVIDER_FEATHER.min(k.get(&crate::disclosure::FOLD_FEATHER));
            let spring = if smooth { crate::knobs::growth(k) } else { crate::disclosure::fold(k) };
            row.fold_glide(spring).fold_feather(feather)
        } else {
            // Finished content opens in one quick glide, which a pinned timeline follows.
            row.arrives_whole()
        }
    }
}
