//! How a timeline row wraps what it shows: the spring it glides on, whether it folds open and
//! shut under its header, and the clip it keeps while it folds. A fold is the innermost row
//! containing the body that toggled that moves on the fold's spring. An open tool group softens
//! only its moving bottom inset, leaving the rail and the cards beside a fold clear (#1362).

use rune::{El, col, el};

use crate::TimelineHost;
use crate::detail::{Category, Detail};
use crate::disclosure::{Disclosure, Disclosures};

use super::{RowContent, RowSpec, TurnRowKind, turn_heading_words};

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

#[inline]
fn is_shutting(state: Option<Disclosure>) -> bool { matches!(state, Some(Disclosure::Shutting { .. })) }

#[inline]
fn get_disclosure_parts(expanded: &Disclosures, prefix: &str, rest: &str) -> Option<Disclosure> {
    if prefix.is_empty() { expanded.get(rest) } else { expanded.get_prefixed(prefix, rest) }
}

#[inline]
fn parts_start_with((prefix, rest): (&str, &str), needle: &str) -> bool {
    prefix.starts_with(needle)
        || needle.strip_prefix(prefix).is_some_and(|tail| rest.starts_with(tail))
}

#[inline(never)]
fn assistive_heading_el(
    key: &'static str,
    level: u32,
    focusable: bool,
    label: std::borrow::Cow<'static, str>,
) -> El {
    // Out of layout and drawing nothing: `rune-runtime-a11y` only emits `TextRun` children for
    // inputs or `selectable(true)` text, so keep a single-line selectable transparent child so
    // Windows UIA's `style_id_for_node` reports `StyleId_Heading{level}` instead of
    // `StyleId_Normal` (avoid `opacity(0.0)`, which `in_tree_visible` drops from the tree).
    let node = el()
        .key(key)
        .absolute(0.0, 0.0)
        .w(1.0)
        .h(1.0)
        .clip_soft(0.0)
        .role("heading")
        .level(level);
    let node = match &label {
        std::borrow::Cow::Borrowed(s) => node.label_static(s),
        std::borrow::Cow::Owned(s) => node.label(s.clone()),
    };
    let node = if focusable { node.focusable(true).tab_index(-1).no_focus_ring() } else { node };
    node.child(
        rune::text(label)
            .key("text")
            .font(crate::style::UI)
            .color(rune::Color::TRANSPARENT)
            .nowrap()
            .selectable(true)
            .selection_color(rune::Color::TRANSPARENT),
    )
}

#[inline]
fn turn_heading_el(turn: (usize, usize), more: bool) -> El {
    assistive_heading_el("turn-heading", 2, true, std::borrow::Cow::Owned(turn_heading_words(turn, more)))
}

#[inline]
fn reply_heading_el() -> El {
    assistive_heading_el(
        "reply-heading",
        3,
        false,
        std::borrow::Cow::Borrowed(opencode_i18n::t!("ui.sessionTurn.summary.response")),
    )
}

struct WrapOpts {
    tail_fold: Option<super::tail::TailFold>,
    body_open: Option<bool>,
    max_w: f32,
    pl: f32,
    streaming: bool,
    landing: Option<crate::working::LandingOwner>,
}

impl WrapOpts {
    #[inline]
    fn new(streaming: bool) -> Self {
        Self { tail_fold: None, body_open: None, max_w: crate::style::content_w(), pl: 0.0, streaming, landing: None }
    }
}

#[inline(never)]
fn check_settling_layout(rect: [f32; 4], drawn: &rune::Live<[f32; 4]>, target: &rune::Live<[f32; 4]>, tx: &mut rune::Tx) -> bool {
    target.set(rect);
    let [_, _, dw, dh] = drawn.get();
    if dh > 0.0 && dw > 0.0 && (dh - rect[3]).abs() < 0.001 && (dw - rect[2]).abs() < 0.001 {
        return true;
    }
    tx.live_only();
    if dh <= 0.0 || dw <= 0.0 {
        tx.wake_after(std::time::Duration::ZERO);
    }
    false
}

mod ops {
    use opencode_kit::model::{ToolPayload, ToolStatus};
    use rune::{El, Live, Tx};

    use super::{Detail, Disclosures, TimelineHost, check_settling_layout};
    use crate::tools::{Call, Ctx};
    use crate::working::LandingOwner;

    pub(super) trait WrapOps: 'static {
        fn expanded(&self) -> &Disclosures;
        fn knobs(&self) -> &rune_knobs::Knobs;
        fn timeline_detail(&self) -> Detail;
        fn software_decorative_reduced(&self) -> bool;
        fn smooth_timeline(&self) -> bool;
        fn reduced_motion(&self) -> bool;
        fn springing(&self) -> bool;
        fn assistive(&self) -> bool;
        fn settling_owner(&self, owner: &LandingOwner) -> bool;
        fn drawn_and_target(&self, session: &str, row_key: &str) -> Option<[Live<[f32; 4]>; 2]>;
        fn question_open(&self, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool;
        fn shows_body_with(&self, cx: Ctx<'_>, call: &Call<'_>, after_changes: bool) -> bool;
        fn on_layout_settling(&self, row: El, drawn: Live<[f32; 4]>, target: Live<[f32; 4]>, owner: LandingOwner) -> El;
        fn on_growth_settled(&self, row: El, owner: Option<LandingOwner>) -> El;
        fn on_thought_settled(&self, row: El, rkey: String) -> El;
    }

    const _: Option<&dyn WrapOps> = None;

    impl<S: TimelineHost> WrapOps for S {
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn knobs(&self) -> &rune_knobs::Knobs { <S as TimelineHost>::knobs(self) }
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn springing(&self) -> bool { crate::disclosure::springing(self) }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn settling_owner(&self, owner: &LandingOwner) -> bool { <S as TimelineHost>::working_state(self).settling_owner(owner) }
        fn drawn_and_target(&self, session: &str, row_key: &str) -> Option<[Live<[f32; 4]>; 2]> {
            <S as TimelineHost>::ends(self).recall.marks(session).drawn_and_target(row_key)
        }
        fn question_open(&self, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
            crate::question_row::is_open(self, id, status, payload)
        }
        fn shows_body_with(&self, cx: Ctx<'_>, call: &Call<'_>, after_changes: bool) -> bool {
            crate::tools::shows_body_with(self, cx, call, after_changes)
        }
        fn on_layout_settling(&self, row: El, drawn: Live<[f32; 4]>, target: Live<[f32; 4]>, owner: LandingOwner) -> El {
            row.on_layout_tx(move |s: &mut S, rect, tx| {
                if check_settling_layout(rect, &drawn, &target, tx) {
                    crate::working::on_growth_settled_row::<S>(s, tx, owner.clone());
                }
            })
        }
        fn on_growth_settled(&self, row: El, owner: Option<LandingOwner>) -> El {
            row.on_growth_settled_tx(move |s: &mut S, tx: &mut Tx| {
                if let Some(owner) = &owner {
                    crate::working::on_growth_settled_row::<S>(s, tx, owner.clone());
                }
            })
        }
        fn on_thought_settled(&self, row: El, rkey: String) -> El {
            row.on_growth_settled_tx(move |s: &mut S, tx: &mut Tx| crate::disclosure::settle_open::<S>(s, tx, &rkey))
        }
    }
}

struct WrapContext<'a> {
    expanded: &'a Disclosures,
    knobs: &'a rune_knobs::Knobs,
    detail: Detail,
    software_decorative_reduced: bool,
    smooth: bool,
    reduced_motion: bool,
    springing: bool,
    streaming: bool,
    tail_fold: Option<super::tail::TailFold>,
    body_open: Option<bool>,
    max_w: f32,
    pl: f32,
}

#[inline(never)]
fn wrap_row_shell(spec: &RowSpec, cx: &WrapContext<'_>, heading: Option<El>, el: El) -> El {
    // Inter-turn and pre-divider spacing lives in standalone `RowContent::Gap` rows so
    // collapsible rows clip cleanly at their own bottom edge without overhanging padding.
    let row = col().w_full().max_w(cx.max_w);
    let row = if cx.pl > 0.0 { row.pl(cx.pl) } else { row };
    // Reserve child index 0 on reply-head rows so toggling `assistive` keeps unkeyed row bodies
    // at `#1` instead of re-pathing `#0 <-> #1` and dropping windowed Markdown `vblocks` state.
    let heading = heading.or_else(|| {
        spec.is_reply_head().then(|| rune::el().key("reply-heading").hidden(true).a11y_hidden())
    });
    let row = row.children(heading).child(el);
    if cx.software_decorative_reduced {
        return if cx.streaming {
            row
        } else if matches!(spec.content, RowContent::PendingFooter) {
            row.fold_glide(rune::Spring::NONE)
                .fold_feather(0.0)
                .transition(rune::Transition::none())
        } else if matches!(
            spec.content,
            RowContent::TurnTail { .. }
                | RowContent::User { .. }
                | RowContent::Pending { .. }
                | RowContent::TurnFooter { .. }
                | RowContent::TurnDiff { .. }
                | RowContent::CompactionQueued(_)
                | RowContent::TurnDivider(_)
                | RowContent::ForkOrigin(_)
        ) || spec.folds()
            || spec.key.starts_with("a-")
            || spec.prompt_fold_in(cx.expanded).is_some()
        {
            row.fold_glide(rune::Spring::NONE).fold_feather(0.0)
        } else {
            row
        };
    }
    if matches!(
        spec.content,
        RowContent::User { .. } | RowContent::Pending { .. }
    ) && cx.smooth
    {
        row.joined_row_face("bubble")
    } else {
        row
    }
}

#[inline(never)]
fn wrap_row_settled(spec: &RowSpec, cx: &WrapContext<'_>, row: El) -> El {
    let k = cx.knobs;
    let smooth = cx.smooth;
    if matches!(spec.content, RowContent::TurnTail { .. }) {
        // The running turn's tail glides on `growth(k)` (`0.32 s`) in smooth mode (matching
        // arriving closed/compact rows) or `actions_tail(k)` (`0.34 s`) in plain mode for
        // normal status/footer transitions, on `SLIDE` with zero feather while landing under a
        // newly submitted prompt (matching `Gap` and `User` so `[gap, u-msg, tail]` link into
        // one sequential growth run), and on the disclosure fold spring (matching standalone
        // `th-` thoughts) for as long as its live thinking body is open or shutting.
        match cx.tail_fold.unwrap_or(super::tail::TailFold::Actions) {
            super::tail::TailFold::Landing => {
                row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
            }
            super::tail::TailFold::Actions => {
                let spring = if smooth {
                    crate::knobs::growth(k)
                } else {
                    crate::knobs::actions_tail(k)
                };
                row.fold_glide(spring)
            }
        }
    } else if matches!(
        spec.content,
        RowContent::User { .. } | RowContent::Pending { .. }
    ) && (!smooth || cx.reduced_motion)
    {
        // An instant close forgets the disclosure, so prompt_fold can already be None.
        row.fold_glide(rune::Spring::NONE).fold_feather(0.0)
    } else if let Some(closing) = spec.prompt_fold_in(cx.expanded) {
        // A long prompt or a clamped quote folding glides on the fold's own spring, so it
        // matches the disclosures beside it instead of the stack's slower arrival.
        let row = if closing { row.clip_soft(0.0) } else { row };
        let spring = if cx.springing {
            crate::disclosure::fold(k)
        } else {
            rune::Spring::NONE
        };
        row.fold_glide(spring).fold_feather(0.0)
    } else if matches!(spec.content, RowContent::PendingFooter) {
        // Moves on the exact same SLIDE spring as the steer bubbles above it; soft 12 pt
        // feather ensures delivery unmount never hard-slices the label while collapsing.
        // Enter holds opacity at 0 while `presence < 0.45` so the first rising steer bubble
        // clears the footer band before "Pending" eases in, keeps opacity at 1.0 while mounted
        // across subsequent steers, and fades smoothly out on delivery unmount.
        let row = row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(12.0);
        if smooth && !cx.reduced_motion {
            let mut tr = rune::Transition::opacity().springs(rune::SpringPair::new(
                opencode_ui::roll::SLIDE,
                rune::Spring::new(0.16, 0.0),
            ));
            tr.insertion.opacity_window = (0.45, 1.0);
            row.transition(tr)
        } else {
            row.transition(rune::Transition::none())
        }
    } else if matches!(
        spec.content,
        RowContent::User { .. } | RowContent::Pending { .. }
    ) {
        // A prompt rising in the timeline instead of above it needs a soft
        // reveal at the growth edge. The feather disappears at rest.
        row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(12.0)
    } else if matches!(spec.content, RowContent::TurnFooter { .. }) {
        // Sealed footers grow their bottom room without feathering Copy/meta.
        row.fold_glide(opencode_ui::roll::SLIDE).fold_feather(0.0)
    } else if spec.folds() {
        // Interactive open/close glides on the quick disclosure fold spring (`0.20 s`).
        // Shutting, what it showed hangs below the header until it unmounts, and Rune clips a
        // row only while its height moves: a short group lands first, and its steps flashed
        // over the rows below (t1107). A closed row keeps a 10 pt feather; in smooth
        // mode it glides on `growth(k)` (`0.32 s`, matching `TurnTail`) so newly arriving
        // closed tool rows never outrun a shrinking `TurnTail` or reverse rows downward.
        let disc_state = spec.get_disclosure(cx.expanded);
        let rising_tall =
            matches!(disc_state, Some(Disclosure::OpeningTail { skip, .. }) if skip > 0);
        let shutting_tail =
            matches!(disc_state, Some(Disclosure::Shutting { skip, .. }) if skip > 0);
        let fold_edge = k.get(&crate::disclosure::FOLD_FEATHER);
        let edge = spec.fold_edge_state_in(cx.expanded, cx.detail, cx.body_open);
        let (row, feather) = match edge {
            FoldEdge::Closing => (
                row.clip_soft(0.0),
                if shutting_tail { 0.0 } else { fold_edge },
            ),
            // A virtual step can land before the group finishes growing.
            // Keep the feather inside the bottom inset, clear of the rail.
            FoldEdge::Open if matches!(disc_state, Some(Disclosure::Open))
                && spec.tool_group() && !cx.reduced_motion => (row, crate::style::TRIGGER_INSET.min(fold_edge)),
            FoldEdge::Open => (row, 0.0),
            FoldEdge::Closed => (row, COMPACT_FEATHER.min(fold_edge)),
        };
        // Prepending a measured prefix isn't a second open. Land the outer
        // extent with the inner rows; stick_bottom or the detached keep
        // then consumes exactly this delta without cutting a live sibling.
        let spring = if matches!(disc_state, Some(Disclosure::SettlingTail { .. }))
            || spec.settling_file_diff_in(cx.expanded)
        {
            rune::Spring::NONE
        } else if rising_tall || (smooth && edge == FoldEdge::Closed) {
            crate::knobs::growth(k)
        } else {
            crate::disclosure::fold(k)
        };
        row.fold_glide(spring).fold_feather(feather)
    } else if matches!(spec.content, RowContent::TurnDiff { .. }) {
        // Changed files open and shut their own height (`turn_diff`), so the row is their
        // innermost owner and glides on the fold's spring. Shutting, the files past the
        // first five fold away under its clip while the row springs from N files to five.
        let closing = cx.expanded.has_timed() && is_shutting(spec.get_disclosure(cx.expanded));
        let row = if closing { row.clip_soft(0.0) } else { row };
        let spring = if spec.settling_file_diff_in(cx.expanded) {
            rune::Spring::NONE
        } else {
            crate::disclosure::fold(k)
        };
        row.fold_glide(spring)
            .fold_feather(k.get(&crate::disclosure::FOLD_FEATHER))
    } else if spec.key.starts_with("a-") || matches!(spec.content, RowContent::CompactionQueued(_))
    {
        // Compact single-line subagent events and queued-compaction dividers use a proportional
        // 10 pt bottom feather (on `growth(k)` in smooth mode so arrivals match `TurnTail`
        // without overshoot, or `disclosure::fold(k)` in plain mode).
        let feather = COMPACT_FEATHER.min(k.get(&crate::disclosure::FOLD_FEATHER));
        let spring = if smooth {
            crate::knobs::growth(k)
        } else {
            crate::disclosure::fold(k)
        };
        row.fold_glide(spring).fold_feather(feather)
    } else if matches!(spec.content, RowContent::TurnDivider(_) | RowContent::ForkOrigin(_)) {
        let feather = DIVIDER_FEATHER.min(k.get(&crate::disclosure::FOLD_FEATHER));
        let spring = if smooth {
            crate::knobs::growth(k)
        } else {
            crate::disclosure::fold(k)
        };
        row.fold_glide(spring).fold_feather(feather)
    } else {
        // Finished content opens in one quick glide, which a pinned timeline follows.
        row.arrives_whole()
    }
}

impl RowSpec {
    /// Whether this row is still live inside `proj` and must bypass the settled stamp cache.
    #[inline]
    pub(super) fn is_live_turn_row(&self, proj: &super::Projection) -> bool {
        match &self.content {
            RowContent::Turn {
                start, end, detail, ..
            } => {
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
            || matches!(
                self.content,
                RowContent::Compaction {
                    piece: crate::compaction::Piece::Quiet,
                    ..
                }
            )
    }

    /// The disclosure key the fold a row holds open toggles: a thought row's own row (`th-`)
    /// opens `r-{msg}-{index}`, a question row (`q-`) opens `question-{id}`, a call's row
    /// (`p-`) opens its call (`tool:{id}`), a notice's event row (`n-`) opens `ev-{id}`, a
    /// changed-files row (`td-`) opens its `turn-diff:{id}`, and a turn's group keeps what its
    /// block was built with (`TurnRowKind::Group`'s / `TurnRowKind::Fallback`'s `fold`: a group of
    /// thoughts alone opens by its first thought's row, work alone by its events row).
    pub(super) fn disclosure(&self) -> std::borrow::Cow<'_, str> {
        let (prefix, rest) = self.disclosure_parts();
        if prefix.is_empty() { std::borrow::Cow::Borrowed(rest) } else { std::borrow::Cow::Owned(format!("{prefix}{rest}")) }
    }

    #[inline]
    fn disclosure_parts(&self) -> (&str, &str) {
        if let RowContent::Turn { detail, .. } = &self.content
            && let TurnRowKind::Group { fold, .. } | TurnRowKind::Fallback { fold } = &detail.kind
            && let Some(fold) = fold.as_deref()
        {
            return ("", fold);
        }
        if let RowContent::PendingNotice(id, _, _) = &self.content {
            return ("ev-", id.as_ref());
        }
        if let Some(rest) = self.key.strip_prefix("th-") { ("r-", rest) }
        else if let Some(rest) = self.key.strip_prefix("q-") { ("question-", rest) }
        else if let Some(rest) = self.key.strip_prefix("p-") { ("tool:", rest) }
        else if let Some(rest) = self.key.strip_prefix("n-") { ("ev-", rest) }
        else if let Some(rest) = self.key.strip_prefix("td-") { ("turn-diff:", rest) }
        else { ("", self.key.as_str()) }
    }

    #[inline]
    fn get_disclosure(&self, expanded: &Disclosures) -> Option<Disclosure> {
        if expanded.none_touched() { return None; }
        let (prefix, rest) = self.disclosure_parts();
        get_disclosure_parts(expanded, prefix, rest)
    }

    /// Whether the fold this row holds is springing shut, so the row clips what it shows while
    /// its height falls: the disclosure's own state, or a failed question's tool error card,
    /// which folds by the call's key (`tool:{id}`) rather than the question's.
    #[inline]
    fn shutting_in(&self, expanded: &Disclosures) -> bool {
        expanded.has_timed() && self.shutting_in_timed(expanded)
    }

    #[inline(never)]
    fn shutting_in_timed(&self, expanded: &Disclosures) -> bool {
        if is_shutting(self.get_disclosure(expanded)) {
            return true;
        }
        let (prefix, rest) = self.disclosure_parts();
        if expanded.any_shutting_parts(prefix, rest, ":item-")
            || expanded.any_shutting_parts(prefix, rest, ":solo:")
        {
            return true;
        }
        if let Some(id) = self.key.strip_prefix("c-ev-")
            && (is_shutting(expanded.get_prefixed("ev-", id))
                || expanded.any_shutting_parts("ev-", id, ":item-")
                || expanded.any_shutting_parts("ev-", id, ":solo:"))
        {
            return true;
        }
        if let Some(id) = self.key.strip_prefix("p-") {
            return is_shutting(expanded.get_parts("tool:", id, "/output"))
                || is_shutting(expanded.get_parts("tool:", id, "-error"));
        }
        self.key
            .strip_prefix("q-")
            .is_some_and(|id| is_shutting(expanded.get_prefixed("tool:", id)))
    }

    #[inline]
    fn settling_file_diff_in(&self, expanded: &Disclosures) -> bool {
        if !expanded.has_settling_file_diff() {
            return false;
        }
        if let Some(id) = self.key.strip_prefix("td-") {
            return expanded.any_settling_file_diff_parts("tool:turn-diff-", id, "/");
        }
        if matches!(
            &self.content,
            RowContent::Turn { detail, .. }
                if matches!(detail.kind, TurnRowKind::Calls { kind: crate::turns::Calls::Files, .. })
        ) {
            return true;
        }
        if let Some(id) = self.key.strip_prefix("p-") {
            return expanded.any_settling_file_diff_parts("tool:", id, "/");
        }
        self.key.starts_with("c-") && !self.key.starts_with("c-ev-")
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
    #[inline(never)]
    fn fold_edge_state_in(
        &self,
        expanded: &Disclosures,
        detail: Detail,
        body_open: Option<bool>,
    ) -> FoldEdge {
        if self.shutting_in(expanded) {
            return FoldEdge::Closing;
        }
        if let Some(open) = body_open {
            return if open {
                FoldEdge::Open
            } else {
                FoldEdge::Closed
            };
        }
        let is_notice_or_quiet = || {
            self.key.starts_with("n-")
                || matches!(self.content, RowContent::Compaction { piece: crate::compaction::Piece::Quiet, .. })
        };
        let closed = if expanded.none_touched() {
            if self.key.starts_with("th-") {
                !detail.expanded(Category::Thinking)
            } else if self.key.starts_with("c-") {
                !(detail.expanded(Category::Thinking) && parts_start_with(self.disclosure_parts(), "r-"))
            } else {
                is_notice_or_quiet()
            }
        } else if self.key.starts_with("th-") {
            !self.get_disclosure(expanded).map_or(detail.expanded(Category::Thinking), Disclosure::is_open)
        } else if self.key.starts_with("c-") {
            let solo_open = |p: &str, r: &str| expanded.has_open_prefix_parts(p, r, ":solo:");
            let ev_open = self.key.strip_prefix("c-ev-").is_some_and(|id| {
                expanded.get_prefixed("ev-", id).is_some_and(Disclosure::is_open) || solo_open("ev-", id)
            });
            !ev_open && {
                let parts = self.disclosure_parts();
                let default_open = detail.expanded(Category::Thinking) && parts_start_with(parts, "r-");
                !get_disclosure_parts(expanded, parts.0, parts.1).map_or(default_open, Disclosure::is_open)
                    && !solo_open(parts.0, parts.1)
            }
        } else if is_notice_or_quiet() {
            let parts = self.disclosure_parts();
            !self.get_disclosure(expanded).is_some_and(Disclosure::is_open)
                && !expanded.has_open_prefix_parts(parts.0, parts.1, ":solo:")
        } else {
            // `e-` (`RowContent::Error`) and any unmatched disclosure stay at `0.0` feather (#1362).
            false
        };
        if closed {
            FoldEdge::Closed
        } else {
            FoldEdge::Open
        }
    }

    #[inline(never)]
    fn prompt_fold_in(&self, expanded: &Disclosures) -> Option<bool> {
        let id = self.key.strip_prefix("u-")?;
        if !matches!(
            self.content,
            RowContent::User { .. } | RowContent::Pending { .. }
        ) {
            return None;
        }
        if expanded.none_touched() {
            return None;
        }
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        let prompt_present = prompt_state.is_some();
        if is_shutting(prompt_state) || expanded.any_shutting_parts("quote-open:", id, ":") {
            return Some(true);
        }
        (prompt_present || expanded.has_open_prefix_parts("quote-open:", id, ":")).then_some(false)
    }

    #[inline]
    pub(super) fn wrap<S: TimelineHost>(&self, s: &S, el: El) -> El {
        self.wrap_row_ops(s, None, el, WrapOpts::new(self.streaming))
    }

    #[inline]
    pub(super) fn wrap_text<S: TimelineHost>(
        &self, s: &S, max_w: f32, pl: f32, streaming: bool, landing: Option<crate::working::LandingOwner>, el: El,
    ) -> El {
        self.wrap_row_ops(s, None, el, WrapOpts { tail_fold: None, body_open: None, max_w, pl, streaming, landing })
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_thought<S: TimelineHost>(
        &self, s: &S, steps: &[crate::turns::Step<'_>], streaming: bool, adaptive: bool, release_floor: bool, room: f32, el: El,
    ) -> El {
        self.wrap_thought_ops(s, steps, (streaming, adaptive, release_floor), room, el)
    }

    #[inline]
    pub(super) fn wrap_question<S: TimelineHost>(
        &self, s: &S, id: &str, status: &opencode_kit::model::ToolStatus, payload: &opencode_kit::model::ToolPayload, el: El,
    ) -> El {
        self.wrap_question_ops(s, id, status, payload, el)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_calls<S: TimelineHost>(
        &self, s: &S, session: &str, kind: crate::turns::Calls, steps: &[crate::turns::Step<'_>], live: bool, after_changes: bool, el: El,
    ) -> El {
        self.wrap_calls_ops(s, session, kind, steps, (live, after_changes), el)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_block<S: TimelineHost>(
        &self, s: &S, session: &str, blocks: &[crate::turns::Block<'_>], block: usize, live: bool, flat_exec: bool, el: El,
    ) -> El {
        self.wrap_block_ops(s, session, blocks, block, (live, flat_exec), el)
    }

    #[inline]
    pub(super) fn wrap_tail<S: TimelineHost>(&self, s: &S, el: El, fold: super::tail::TailFold) -> El {
        self.wrap_row_ops(s, None, el, WrapOpts { tail_fold: Some(fold), ..WrapOpts::new(self.streaming) })
    }

    /// A prompt's row: [`Self::wrap`] with its turn heading first, so a reader reaches the
    /// heading, then the prompt.
    #[inline]
    pub(super) fn wrap_turn<S: TimelineHost>(
        &self, s: &S, turn: (usize, usize), more: bool, text: &str, bubble: El,
    ) -> El {
        self.wrap_turn_ops(s, turn, more, text, bubble)
    }

    #[inline(never)]
    fn wrap_thought_ops(
        &self, s: &dyn ops::WrapOps, steps: &[crate::turns::Step<'_>], (streaming, adaptive, release_floor): (bool, bool, bool), room: f32, el: El,
    ) -> El {
        let active = streaming && adaptive && !release_floor && !s.reduced_motion() && !s.software_decorative_reduced();
        let row = self.wrap_row_ops(s, None, el, WrapOpts::new(active));
        if active {
            return row.adaptive_stream(room);
        }
        if !s.software_decorative_reduced()
            && s.expanded().has_timed()
            && let Some(crate::turns::Step::Thought { msg, index, .. }) = steps.first()
            && let Some(rkey) = crate::disclosure::with_thought_key(msg, *index, |k| {
                matches!(s.expanded().get(k), Some(Disclosure::Opening { .. })).then(|| k.to_owned())
            })
        {
            return s.on_thought_settled(row, rkey);
        }
        row
    }

    #[inline(never)]
    fn wrap_question_ops(
        &self, s: &dyn ops::WrapOps, id: &str, status: &opencode_kit::model::ToolStatus, payload: &opencode_kit::model::ToolPayload, el: El,
    ) -> El {
        let open = s.question_open(id, status, payload);
        self.wrap_row_ops(s, None, el, WrapOpts { body_open: Some(open), ..WrapOpts::new(self.streaming) })
    }

    #[inline(never)]
    fn wrap_calls_ops(
        &self, s: &dyn ops::WrapOps, session: &str, kind: crate::turns::Calls, steps: &[crate::turns::Step<'_>], (live, after_changes): (bool, bool), el: El,
    ) -> El {
        let open = match kind {
            crate::turns::Calls::Files => true,
            crate::turns::Calls::Reads => self.get_disclosure(s.expanded()).is_some_and(Disclosure::is_open),
            crate::turns::Calls::One => steps.first().and_then(crate::turns::Step::tool_ref).is_some_and(|t| {
                crate::images::shows_tool(t.name, t.payload, t.files) || {
                    let cx = crate::tools::Ctx { session, live, sticky: 0.0 };
                    let call = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
                    s.shows_body_with(cx, &call, after_changes)
                }
            }),
        };
        self.wrap_row_ops(s, None, el, WrapOpts { body_open: Some(open), ..WrapOpts::new(self.streaming) })
    }

    #[inline(never)]
    fn wrap_block_ops(
        &self, s: &dyn ops::WrapOps, session: &str, blocks: &[crate::turns::Block<'_>], block: usize, (live, flat_exec): (bool, bool), el: El,
    ) -> El {
        match blocks.get(block) {
            Some(crate::turns::Block::Question { id, status, payload, .. }) => self.wrap_question_ops(s, id, status, payload, el),
            Some(crate::turns::Block::Calls { kind, steps, .. }) => {
                let after = *kind == crate::turns::Calls::One
                    && flat_exec
                    && steps.first().and_then(crate::turns::Step::tool_ref).is_some_and(|t| {
                        crate::turns::script_output_for_blocks(blocks, true).after_changes.contains(t.id)
                    });
                self.wrap_calls_ops(s, session, *kind, steps, (live, after), el)
            }
            _ => self.wrap_row_ops(s, None, el, WrapOpts::new(self.streaming)),
        }
    }

    #[inline(never)]
    fn wrap_turn_ops(&self, s: &dyn ops::WrapOps, turn: (usize, usize), more: bool, _text: &str, bubble: El) -> El {
        let heading = s.assistive().then(|| turn_heading_el(turn, more));
        self.wrap_row_ops(s, heading, bubble, WrapOpts::new(self.streaming))
    }

    #[inline(never)]
    fn wrap_row_ops(&self, s: &dyn ops::WrapOps, heading: Option<El>, el: El, opts: WrapOpts) -> El {
        let software_decorative_reduced = s.software_decorative_reduced();
        let cx = WrapContext {
            expanded: s.expanded(),
            knobs: s.knobs(),
            detail: s.timeline_detail(),
            software_decorative_reduced,
            smooth: s.smooth_timeline(),
            reduced_motion: s.reduced_motion(),
            springing: s.springing(),
            streaming: opts.streaming,
            tail_fold: opts.tail_fold,
            body_open: opts.body_open,
            max_w: opts.max_w,
            pl: opts.pl,
        };
        let heading = heading.or_else(|| (self.is_reply_head() && s.assistive()).then(reply_heading_el));
        let mut row = wrap_row_shell(self, &cx, heading, el);
        if software_decorative_reduced {
            return row;
        }
        let claiming = opts.landing.as_ref().is_some_and(|owner| s.settling_owner(owner));
        // While settling the row is unshaped: write its laid-out target and release Copy immediately
        // when drawn already rests at target, or wake once on first paint if never drawn yet.
        if claiming
            && let Some(owner) = &opts.landing
            && let Some([drawn, target]) = s.drawn_and_target(&owner.session, &owner.row_key)
        {
            row = s.on_layout_settling(row, drawn, target, owner.clone());
        }
        // Register the owning row's handler while settling, even after it stops streaming: the
        // ordinary text row would otherwise drop the callback before its final growth lands.
        if opts.streaming || claiming {
            let row = if opts.streaming { row.streaming(true) } else { row };
            return s.on_growth_settled(row, opts.landing);
        }
        wrap_row_settled(self, &cx, row)
    }
}
