//! How a turn's folded activity group draws (`timeline-next/tools/context-group.tsx`):
//! its sticky header, virtualized step rows, disclosure rail, and step edge spacing.
//! Standalone block renderers live in [`super::blocks`].

#[path = "chrome.rs"]
mod chrome;

use std::collections::HashSet;
use std::rc::Rc;

use opencode_ui::virtual_key::{format_u64, with_prefixed_key};
use rune::{El, col};

use super::blocks::{
    GroupKind, StepItemHooks, classify_group, file_run_head_is_card,
    file_step_is_card, full_col, prefixed_file_key, prepare_work_group, step_foot_in,
    step_item_in, with_apps_in,
};
use super::plan::{GroupPlan, Heading};
use super::{Loc, Step, file_like, grouped_read, named_skill, source_call_id};
use crate::TimelineHost;
use crate::activity::{events, label as activity};
use crate::palette::Pal;

/// Between an open group's label and its first step, and between items inside an open group:
/// 16 from text to text (`--tool-content-gap: var(--timeline-gap-s)`,
/// `context-tool-group-list { gap: var(--timeline-gap-s) }`, `timeline-next.css:416,426-427,475-486`,
/// `opencode#67760`).
const GROUP_GAP: f32 = crate::timeline::rhythm::S;
const STEP_INSET: f32 = 14.0;
/// A 28 pt trigger's empty vertical overhang on each side of its 16 pt line
/// (`timeline-next.css:402` uses `padding-block: 6px; margin-block: -6px`; Rune keeps the 28 pt
/// box and subtracts each row's overhang from the gap between rows).
pub(super) use crate::style::TRIGGER_INSET;
/// Solid room below an open group's 28 pt trigger to where its first item's visible content (and
/// any stuck file header) starts: `GROUP_GAP` less the trigger's 6 pt bottom overhang
/// (`timeline-next.css:487-494`, `16 + 6 + 20 = 42` total below `sticky_top`).
const HEADER_PAD: f32 = GROUP_GAP - TRIGGER_INSET;
/// Conservative minimum vertical stride of one planned row inside an open group: a 28 pt trigger
/// plus its 4 pt inter-row gap (`GROUP_GAP - 2 * TRIGGER_INSET`, 16 pt text-to-text). Used both
/// for the pinned-end tall-open tail glide and as the collapse sweep fallback.
pub(super) const ROW_MIN_H: f32 = 28.0 + (GROUP_GAP - 2.0 * TRIGGER_INSET);
/// Above this many planned rows an open group mounts its steps via `virtual_rows_key_with`
/// (matching `tools::diff`'s `VIRTUAL = 64`). Smaller groups render as plain keyed children so
/// they do not register a nested virtual list on the outer timeline scroll viewport and block
/// `PoseOnly` scrolling.
const VIRTUAL_STEPS: usize = 64;

struct GroupCall<'a, 'b> {
    session: &'a str, key: &'a str, steps: &'a [Step<'b>], at: &'a [Loc],
    turn: std::ops::Range<usize>, live: bool, fade: f32, extra_after: &'a HashSet<&'a str>,
}
struct PlannedGroupCall<'a> {
    session: &'a str, key: &'a str, plan: &'a Rc<GroupPlan>,
    messages: &'a [opencode_kit::model::Message], turn: std::ops::Range<usize>, live: bool, fade: f32,
}
struct DrawGroupCall<'a> {
    session: &'a str, key: &'a str, heading: &'a Heading, plan: Option<&'a Rc<GroupPlan>>,
    turn: std::ops::Range<usize>, start_id: Option<&'a str>, live: bool, fade: f32,
}
struct StepItemCall<'a, 'b> {
    cx: crate::tools::Ctx<'a>, group: &'a str, row_key: &'a str, steps: &'a [Step<'b>],
    live: bool, fade: f32, after_ids: &'a HashSet<String>,
    output_after: &'a std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta>,
}
struct WordsCall<'a> { session: &'a str, key: &'a str, heading: &'a Heading, live: bool }
struct ThoughtsCall<'a, 'b> { steps: &'a [Step<'b>], live: bool, fade: f32, sticky: f32, row_key: Option<&'a str> }
struct NewPlanCall<'a, 'b> { session: &'a str, steps: &'a [Step<'b>], at: &'a [Loc], live: bool, extra_after: &'a HashSet<&'a str> }
struct VirtualRowSpec {
    session: Rc<str>, group_key: Rc<str>, group_marks: Rc<crate::recall::Marks>,
    start_id: Option<String>, items: Rc<GroupPlan>, span: std::ops::Range<usize>,
    skip: usize, count: usize, top: f32, live: bool, fade: f32, script_diffs: bool,
}
struct StepHostSnap<'a> {
    expanded: &'a crate::disclosure::Disclosures, knobs: &'a rune_knobs::Knobs,
    detail: crate::detail::Detail, session_dir: Option<&'a str>, source_id: u64, flags: [bool; 10],
}
trait StepMemoHost: 'static {
    fn step_snap(&self, session: &str) -> StepHostSnap<'_>;
    fn copied_stamp(&self) -> u64;
    fn copied_session_stamp(&self, session: &str) -> u64;
    fn copied_stamp_containing(&self, needle: &str) -> u64;
    fn wrap_and_blocks(&self, key: &str) -> (bool, u64, u64);
    fn link_stamps(&self, session: &str) -> (u64, Option<u64>);
    fn find_row_version(&self, key: &str) -> u64;
    fn action_version(&self, id: &str) -> u64;
    fn shown_calls(&self, id: &str) -> (usize, usize);
    fn can_view_code(&self, session: &str, id: &str) -> bool;
    fn shell_version(&self) -> u64;
    fn shell_output_len(&self, id: &str) -> Option<usize>;
    fn finished_shell(&self, session: &str, id: &str) -> Option<crate::tools::FinishedShellStamp>;
    fn diagram_info(&self, session: &str) -> (Option<u64>, u32);
    fn media_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64>;
    fn script_file_version(&self, session: &str) -> u64;
    fn text_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64>;
    fn column_min_bits(&self, session: &str, cap: f32) -> u32;
}
const _: Option<&dyn StepMemoHost> = None;
type DiagramStamp = (Option<u64>, Option<u64>, u32);
struct StepMemoCtx<'a> {
    host: &'a dyn StepMemoHost, expanded: &'a crate::disclosure::Disclosures, knobs: &'a rune_knobs::Knobs,
    session: &'a str, group_key: &'a str, env_hash: u64,
    geom: (f32, bool, f32, bool), reduced_motion: bool, detail_thinking: bool, flatten: bool, full_codemode: bool,
    diff_gaps: std::cell::Cell<Option<bool>>, media: std::cell::Cell<Option<Option<u64>>>,
    text: std::cell::Cell<Option<Option<u64>>>, diagram: std::cell::Cell<Option<DiagramStamp>>,
    col_min: std::cell::Cell<Option<u32>>,
}
fn lazy_cell<T: Copy>(cell: &std::cell::Cell<Option<T>>, f: impl FnOnce() -> T) -> T {
    if let Some(v) = cell.get() { return v; }
    let v = f();
    cell.set(Some(v));
    v
}

mod ops {
    use std::collections::HashMap;
    use std::rc::Rc;

    use opencode_kit::model::{Notice, Transcript};
    use rune::El;
    use rune_knobs::Knobs;

    use super::super::Step;
    use super::super::blocks::{WorkGroupPrep, file_runs_owned, thoughts_in_row};
    use super::super::labels::{activity_words, used_words};
    use super::super::plan::{GroupPlan, Heading};
    use super::{
        NewPlanCall, STEP_INSET, StepHostSnap, StepMemoHost, ThoughtsCall, VirtualRowSpec,
        WordsCall, build_virtual_row_ops, chrome, finish_group_list,
    };
    use crate::TimelineHost;
    use crate::activity::{event_row, events};
    use crate::disclosure::Disclosures;
    use crate::jump::Ends;
    use crate::palette::Pal;
    use crate::tools::script::ScriptOutputMeta;
    use crate::tools::{Call, Ctx};

    pub(super) trait GroupOps: 'static {
        fn step_memo(&self) -> &dyn StepMemoHost;
        fn expanded(&self) -> &Disclosures;
        fn knobs(&self) -> &Knobs;
        fn ends(&self) -> &Ends;
        fn is_settling(&self, key: &str) -> bool;
        fn smooth_timeline(&self) -> bool;
        fn reduced_motion(&self) -> bool;
        fn springing(&self) -> bool;
        fn full_codemode(&self, session: &str) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn diagram_open_id(&self) -> Option<u64>;
        fn diagram_width(&self, session: &str) -> f32;
        fn media_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64>;
        fn script_file_version(&self, session: &str) -> u64;
        fn text_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool;
        fn mcp_apps_enabled(&self, session: &str) -> bool;
        fn render_mcp_apps_group(&self, p: &Pal, session: &str, calls: &[Call<'_>]) -> Option<El>;
        fn attach_trigger_press(&self, trigger: El, session: String, key: String) -> El;
        fn build_words(&self, p: &Pal, a: WordsCall<'_>) -> El;
        fn build_virtual_list(&self, p: &Pal, v: chrome::VirtualListArgs<'_>, live: bool, fade: f32) -> El;
        fn build_rail(&self, p: &Pal, key: String, growing: bool, top: f32, bottom: f32) -> El;
        fn thoughts_in_row(&self, p: &Pal, a: ThoughtsCall<'_, '_>) -> El;
        fn work_event_row(&self, p: &Pal, session: &str, prep: &WorkGroupPrep, open: bool) -> El;
        fn new_plan(&self, a: NewPlanCall<'_, '_>) -> GroupPlan;
        fn grouped_work(&self, p: &Pal, session: &str, evs: &[events::Event], key: String, hold: String) -> El;
        fn grouped_notice(&self, p: &Pal, n: &Notice) -> El;
        fn markdown(&self, p: &Pal, session: &str, key: &str, body: &str, fade: f32) -> El;
        fn cached_reads(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El;
        fn file_runs(&self, p: &Pal, cx: Ctx<'_>, steps: &[Step<'_>], output_after: &HashMap<String, ScriptOutputMeta>) -> El;
        fn cached_skills(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El;
        fn tool_view(&self, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> El;
    }

    const _: Option<&dyn GroupOps> = None;

    impl<S: TimelineHost> StepMemoHost for S {
        fn step_snap(&self, session: &str) -> StepHostSnap<'_> {
            StepHostSnap {
                expanded: <S as TimelineHost>::expanded(self), knobs: <S as TimelineHost>::knobs(self),
                detail: <S as TimelineHost>::timeline_detail(self), session_dir: <S as TimelineHost>::session_directory(self, session),
                source_id: <S as TimelineHost>::transcript_source_id(self),
                flags: [
                    <S as TimelineHost>::is_settled_software(self), <S as TimelineHost>::software_decorative_reduced(self),
                    <S as TimelineHost>::smooth_timeline(self), <S as TimelineHost>::reduced_motion(self),
                    crate::disclosure::springing(self), <S as TimelineHost>::assistive(self),
                    <S as TimelineHost>::timeline_tiles(self), <S as TimelineHost>::flatten_code_mode(self),
                    <S as TimelineHost>::full_codemode(self, session), <S as TimelineHost>::screen_reader(self),
                ],
            }
        }
        fn copied_stamp(&self) -> u64 { crate::copied::stamp(self) }
        fn copied_session_stamp(&self, session: &str) -> u64 { <S as TimelineHost>::copied_state(self).session_stamp(session) }
        fn copied_stamp_containing(&self, needle: &str) -> u64 { crate::copied::stamp_containing(self, needle) }
        fn wrap_and_blocks(&self, key: &str) -> (bool, u64, u64) { (<S as TimelineHost>::wrap_code_blocks(self), <S as TimelineHost>::code_blocks_version(self), <S as TimelineHost>::code_wrap_row_info(self, key).0) }
        fn link_stamps(&self, session: &str) -> (u64, Option<u64>) { (<S as TimelineHost>::code_links_version(self, session), <S as TimelineHost>::reply_link_help_version()) }
        fn find_row_version(&self, key: &str) -> u64 { <S as TimelineHost>::find_row_version(self, key) }
        fn action_version(&self, id: &str) -> u64 { <S as TimelineHost>::tool_row_action_version(self, id) }
        fn shown_calls(&self, id: &str) -> (usize, usize) { crate::tools::shown_calls(self, id) }
        fn can_view_code(&self, session: &str, id: &str) -> bool { crate::tools::can_view_code(self, session, id) }
        fn shell_version(&self) -> u64 { <S as TimelineHost>::shell_output_version(self) }
        fn shell_output_len(&self, id: &str) -> Option<usize> { <S as TimelineHost>::shell_output(self, id).map(str::len) }
        fn finished_shell(&self, session: &str, id: &str) -> Option<crate::tools::FinishedShellStamp> { crate::tools::finished_shell_stamp(self, session, id) }
        fn diagram_info(&self, session: &str) -> (Option<u64>, u32) { (<S as TimelineHost>::diagrams(self).open_id(), crate::genui::diagram_width_for(self, Some(session)).to_bits()) }
        fn media_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64> { plan.deps.media_stamp(self, session) }
        fn script_file_version(&self, session: &str) -> u64 { <S as TimelineHost>::script_file_version(self, session) }
        fn text_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64> { plan.deps.text_stamp(self, session) }
        fn column_min_bits(&self, session: &str, cap: f32) -> u32 { crate::tools::column_min(self, session, cap).to_bits() }
    }

    impl<S: TimelineHost> GroupOps for S {
        fn step_memo(&self) -> &dyn StepMemoHost { self }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn ends(&self) -> &Ends { <S as TimelineHost>::ends(self) }
        fn is_settling(&self, key: &str) -> bool { super::super::label_settle::is_settling(self, key) }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn springing(&self) -> bool { crate::disclosure::springing(self) }
        fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
        fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
        fn diagram_open_id(&self) -> Option<u64> { <S as TimelineHost>::diagrams(self).open_id() }
        fn diagram_width(&self, session: &str) -> f32 { crate::genui::diagram_width_for(self, Some(session)) }
        fn media_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64> { plan.deps.media_stamp(self, session) }
        fn script_file_version(&self, session: &str) -> u64 { <S as TimelineHost>::script_file_version(self, session) }
        fn text_stamp(&self, plan: &GroupPlan, session: &str) -> Option<u64> { plan.deps.text_stamp(self, session) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool {
            <S as TimelineHost>::with_transcript(self, session, f).is_some()
        }
        fn mcp_apps_enabled(&self, session: &str) -> bool { <S as TimelineHost>::mcp_apps_enabled(self, session) }
        fn render_mcp_apps_group(&self, p: &Pal, session: &str, calls: &[Call<'_>]) -> Option<El> {
            <S as TimelineHost>::render_mcp_apps_group(self, p, session, calls)
        }
        fn attach_trigger_press(&self, trigger: El, session: String, key: String) -> El {
            trigger.on_press(move |s: &mut S, tx: &mut rune::Tx| super::super::heights::press_group(s, tx, &session, &key))
        }
        fn build_words(&self, p: &Pal, a: WordsCall<'_>) -> El {
            match a.heading {
                Heading::Activity { activity, script_failed } => activity_words(self, p, a.session, a.key, activity, a.live, *script_failed),
                Heading::Notice(n) => n.words(self, p),
                Heading::Used(l) => used_words(self, p, a.key, l, a.live),
            }
        }
        fn build_virtual_list(&self, p: &Pal, v: chrome::VirtualListArgs<'_>, live: bool, fade: f32) -> El {
            let (pal, row_keys, skip, end) = (*p, Rc::clone(v.plan), v.skip, v.end);
            let spec = VirtualRowSpec {
                session: v.prep.session, group_key: v.prep.group_key, group_marks: v.prep.group_marks,
                start_id: v.start_id.map(str::to_owned), items: Rc::clone(v.plan), span: v.turn,
                skip, count: v.count, top: v.top, live, fade, script_diffs: v.script_diffs,
            };
            let list = finish_group_list(
                v.prep.list_base.virtual_rows_key_with(
                    v.count,
                    36.0,
                    move |_: &S, j, emit| emit(row_keys.keys[skip + j].as_str()),
                    move |s: &S, j| build_virtual_row_ops(s, &pal, &spec, j),
                ),
                v.prep.version,
            );
            match v.prep.sight {
                Some((sight_session, sight_group, sight_keys)) => list.on_visible_rows_detail(move |s: &mut S, visible: rune::VisibleRows| {
                    <S as TimelineHost>::ends(s).recall.marks(&sight_session).set_tail_visible(&sight_session, &sight_group, &sight_keys.keys[skip..end], &visible);
                    false
                }),
                None => list,
            }
        }
        fn build_rail(&self, p: &Pal, key: String, growing: bool, top: f32, bottom: f32) -> El {
            let collapse = crate::disclosure::collapse_group::<S>(key);
            if growing { crate::style::growing_rail(p, top, bottom, collapse) } else { crate::style::nested_rail(p, top, bottom, collapse) }
        }
        fn thoughts_in_row(&self, p: &Pal, a: ThoughtsCall<'_, '_>) -> El {
            thoughts_in_row(self, p, a.steps, &[], a.live, false, a.fade, a.sticky, a.row_key)
        }
        fn work_event_row(&self, p: &Pal, session: &str, prep: &WorkGroupPrep, open: bool) -> El {
            let (rk, hk, dk, hint) = (Rc::clone(&prep.rk), Rc::clone(&prep.hk), Rc::clone(&prep.dk), prep.hint);
            let (rk2, hk2, dk2) = (Rc::clone(&rk), Rc::clone(&hk), Rc::clone(&dk));
            event_row::view_in_row(
                self, p, session, &prep.dk, &prep.rk, &prep.work, open,
                move |s: &mut S, tx: &mut rune::Tx| { crate::disclosure::press_fold(s, tx, &dk, &rk, &hk, hint); },
                move |s: &mut S, tx: &mut rune::Tx| {
                    if <S as TimelineHost>::expanded(s).contains(&dk2) && !crate::disclosure::is_shutting(s, &dk2) {
                        crate::disclosure::press_fold(s, tx, &dk2, &rk2, &hk2, 0.0);
                    }
                },
            )
        }
        fn new_plan(&self, a: NewPlanCall<'_, '_>) -> GroupPlan {
            GroupPlan::new(self, a.session, a.steps, Rc::new(crate::timeline::GroupLocs::new(a.at.to_vec())), a.live, a.extra_after, &[])
        }
        fn grouped_work(&self, p: &Pal, session: &str, evs: &[events::Event], key: String, hold: String) -> El {
            let open = <S as TimelineHost>::expanded(self).contains(&key);
            event_row::grouped_view(
                self, p, session, &key, evs, open,
                crate::disclosure::set::<S>(key.clone(), false, hold.clone()),
                crate::disclosure::collapse::<S>(key.clone(), false, hold),
            )
        }
        fn grouped_notice(&self, p: &Pal, n: &Notice) -> El { crate::turn_errors::grouped_notice(self, p, n) }
        fn markdown(&self, p: &Pal, session: &str, key: &str, body: &str, fade: f32) -> El {
            crate::timeline::parts::markdown_view_find_in(self, p, session, key, body, fade, false, None, None)
        }
        fn cached_reads(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El { crate::tools::cached_reads(self, p, cx, calls, STEP_INSET) }
        fn file_runs(&self, p: &Pal, cx: Ctx<'_>, steps: &[Step<'_>], output_after: &HashMap<String, ScriptOutputMeta>) -> El {
            file_runs_owned(self, p, cx, steps, output_after)
        }
        fn cached_skills(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El {
            crate::tools::cached(self, p, cx, calls, || crate::tools::skill_group(self, p, cx, calls))
        }
        fn tool_view(&self, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> El {
            crate::tools::view_in(self, p, cx, c, after_changes, STEP_INSET)
        }
    }
}

#[inline(never)]
fn group_inner(s: &dyn ops::GroupOps, p: &Pal, a: GroupCall<'_, '_>) -> El {
    let GroupCall { session, key, steps, at, turn, live, fade, extra_after } = a;
    match classify_group(steps) {
        GroupKind::Thoughts => {
            // Match the live thought row's outer padding slot, keeping the keyed header in place.
            let inner = s.thoughts_in_row(p, ThoughtsCall { steps, live, fade, sticky: crate::style::sticky_top(), row_key: Some(key) });
            return full_col(inner);
        }
        GroupKind::Work => {
            let prep = prepare_work_group(key, steps);
            let open = s.expanded().contains(&prep.dk);
            return s.work_event_row(p, session, &prep, open);
        }
        GroupKind::Normal => {}
    }
    if s.expanded().contains(key) || chrome::is_shutting_in(s.expanded(), key) {
        let plan = Rc::new(s.new_plan(NewPlanCall { session, steps, at, live, extra_after }));
        let mut start_id = None;
        s.visit_transcript(session, &mut |t| {
            start_id = t.messages.get(turn.start).map(|m| m.id().to_owned());
        });
        let row = draw_group(s, p, DrawGroupCall { session, key, heading: &plan.heading, plan: Some(&plan), turn, start_id: start_id.as_deref(), live, fade });
        return with_apps(s, p, session, row, steps);
    }
    let heading = Heading::new(steps, activity::activity_with(steps, s.full_codemode(session)));
    let row = draw_group(s, p, DrawGroupCall { session, key, heading: &heading, plan: None, turn, start_id: None, live, fade });
    with_apps(s, p, session, row, steps)
}

/// The folded row (`ContextGroup`): its label, and when open, every step in order, 14 in from a
/// line 2 in from its edge (`timeline-next.css`, nested content). Plain reads in a row share a
/// line, edits, writes and patches in a row share one card of files, named skills in a row share
/// one "Loaded" line, and shells reporting back in a row share one nested events row.
/// The label only records what happened: what is live is the status line's (`StatusLane`), so
/// it never shimmers. A group of thoughts alone is one thought row, without a group around it
/// (`context-group.tsx:166-176`), and thoughts one after another in an opened group are one too
/// (`ThoughtRun`); one of shell reports alone is the events row it is. The row folds open and
/// shut on the fold's spring (`disclosure::toggle_group`), the timeline holding as Desktop's
/// does, and while open the header sticks to the timeline's top until the group scrolls past.
/// `live`: the turn is still running, so a step still under way shimmers.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn group<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, steps: &[Step], at: &[Loc],
    turn: std::ops::Range<usize>, live: bool, fade: f32, extra_after: &HashSet<&str>,
) -> El {
    group_inner(s, p, GroupCall { session, key, steps, at, turn, live, fade, extra_after })
}

// Keep the frames beside the disclosure so folding the steps never unmounts a live app.
fn with_apps(s: &dyn ops::GroupOps, p: &Pal, session: &str, row: El, steps: &[Step]) -> El {
    if !s.mcp_apps_enabled(session) {
        return row;
    }
    with_apps_in(row, steps, &|calls| s.render_mcp_apps_group(p, session, calls))
}

#[inline(never)]
fn planned_group_inner(s: &dyn ops::GroupOps, p: &Pal, a: PlannedGroupCall<'_>) -> El {
    let PlannedGroupCall { session, key, plan, messages, turn, live, fade } = a;
    let apps = plan.deps.mcp_apps.then(|| {
        crate::timeline::group_hash::steps_from_locs(&plan.at, &messages[turn.clone()], s.full_codemode(session))
    }).flatten();
    let start_id = messages.get(turn.start).map(opencode_kit::model::Message::id);
    let row = draw_group(s, p, DrawGroupCall { session, key, heading: &plan.heading, plan: Some(plan), turn, start_id, live, fade });
    match apps {
        Some(steps) => with_apps(s, p, session, row, &steps),
        None => row,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn planned_group<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, plan: &Rc<GroupPlan>,
    messages: &[opencode_kit::model::Message], turn: std::ops::Range<usize>, live: bool, fade: f32,
) -> El {
    planned_group_inner(s, p, PlannedGroupCall { session, key, plan, messages, turn, live, fade })
}

#[inline(never)]
fn build_group_header(
    p: &Pal,
    key: &str,
    trigger: El,
    open: bool,
    shutting: bool,
    plan: Option<&Rc<GroupPlan>>,
    track_header: &dyn Fn(&str, f32, El) -> (El, El),
) -> (Option<El>, El) {
    if open || shutting {
        let files = plan.is_some_and(|p| p.files);
        let open_thought = plan.is_some_and(|p| p.open_thought);
        let sticky = crate::style::sticky_top();
        let trigger = chrome::apply_open_trigger_chrome(p, trigger, sticky, files, open_thought);
        let (anc, tracked) = with_prefixed_key(key, "/trigger", |hk| {
            track_header(hk, sticky, trigger)
        });
        (Some(anc), tracked)
    } else {
        // Match the open header's backing before the first rows slide under it.
        // Starting transparent lets them show through the heading mid-fold.
        (None, trigger.fill(p.bg_base))
    }
}

#[inline(never)]
fn wrap_group_root(trigger_anchor: Option<El>, trigger: El) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .children(trigger_anchor)
        .child(trigger)
}

#[inline(never)]
fn finish_group_list(list: El, version: u64) -> El {
    list.virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
}

struct OpenGroupStamps {
    media: Option<u64>,
    diagram: Option<(Option<u64>, Option<u64>, u64, u32)>,
    script_file: Option<u64>,
    text: Option<u64>,
}

struct OpenGroupPrep {
    sight: Option<(Rc<str>, Rc<str>, Rc<GroupPlan>)>,
    version: u64,
    session: Rc<str>,
    group_key: Rc<str>,
    group_marks: Rc<crate::recall::Marks>,
    list_base: El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn prepare_open_group(
    expanded: &crate::disclosure::Disclosures,
    knobs: &rune_knobs::Knobs,
    ends: &crate::jump::Ends,
    session: &str,
    key: &str,
    plan: &Rc<GroupPlan>,
    win: &chrome::GroupTailWindow,
    open: bool,
    script_diffs: bool,
    flatten: bool,
    stamps: OpenGroupStamps,
) -> OpenGroupPrep {
    let keys = &plan.keys[win.skip..win.end];
    let group_marks = ends.recall.marks(session);
    if open && win.rising_tail {
        // Save the rise's first planned key until `on_visible_rows_detail` replaces it with
        // the step actually visible below the sticky header.
        let rise = expanded.opening_tail_until(key).map_or(0, f64::to_bits);
        group_marks.set_tail_group(session, key, win.skip, rise, keys);
    }
    let session_owned: Rc<str> = Rc::from(session);
    let group_key: Rc<str> = Rc::from(key);
    let sight = (win.rising_tail && open)
        .then(|| (Rc::clone(&session_owned), Rc::clone(&group_key), Rc::clone(plan)));
    let flat = script_diffs && !flatten;
    let version = chrome::hash_group_rows_version(
        key,
        keys,
        flat,
        flatten,
        stamps.media,
        stamps.diagram,
        stamps.script_file,
        stamps.text,
    );
    let list_base = chrome::group_rows_list_base(knobs, win.settling_tail);
    OpenGroupPrep {
        sight,
        version,
        session: session_owned,
        group_key,
        group_marks,
        list_base,
    }
}

impl<'a> StepMemoCtx<'a> {
    #[inline(never)]
    fn new(host: &'a dyn StepMemoHost, p: &Pal, scope: (&'a str, &'a str, usize), geom: (f32, bool, f32, bool)) -> Self {
        use std::cell::Cell;
        use std::hash::{DefaultHasher, Hash, Hasher};
        let snap = host.step_snap(scope.0);
        let (top, live, fade, script_diffs) = geom;
        let fold = crate::disclosure::fold(snap.knobs);
        let tile_knobs = if snap.flags[6] { crate::activity::tiles::knobs_stamp(snap.knobs) } else { 0u16 };
        let mut h = DefaultHasher::new();
        (
            scope, (p.theme, p.generation, p.dark, p.forced, p.readable, rune::theme::blends_srgb()),
            (opencode_ui::readability::stamp(), rune::text::font_epoch(), opencode_i18n::locale().id(), opencode_i18n::direction() as u8),
            (crate::scroller::device_scale().to_bits(), crate::style::hover_none(), crate::style::content_w().to_bits(), crate::style::narrow()),
            (snap.flags, snap.detail, snap.source_id, snap.session_dir),
            (top.to_bits(), live, fade.to_bits(), script_diffs),
            [fold.duration.to_bits(), fold.bounce.to_bits(), snap.knobs.get(&crate::disclosure::FOLD_FEATHER).to_bits(), snap.knobs.get(&crate::knobs::ROW_GROWTH).to_bits()],
            (live.then(|| crate::knobs::working_shimmer_knobs(snap.knobs)), tile_knobs),
            [rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()],
        ).hash(&mut h);
        Self {
            host, expanded: snap.expanded, knobs: snap.knobs, session: scope.0, group_key: scope.1,
            env_hash: h.finish(), geom, reduced_motion: snap.flags[3],
            detail_thinking: snap.detail.expanded(crate::detail::Category::Thinking),
            flatten: snap.flags[7], full_codemode: snap.flags[8],
            diff_gaps: Cell::new(None), media: Cell::new(None), text: Cell::new(None), diagram: Cell::new(None), col_min: Cell::new(None),
        }
    }
}

#[inline(never)]
fn build_virtual_row_ops(s: &dyn ops::GroupOps, pal: &Pal, r: &VirtualRowSpec, j: usize) -> El {
    chrome::build_virtual_group_row(
        chrome::VirtualGroupRowArgs {
            pal, step_memo: s.step_memo(),
            group_marks: &r.group_marks, items: &r.items, span: &r.span,
            start_id: r.start_id.as_deref(), session: &r.session, group_key: &r.group_key,
            skip: r.skip, count: r.count, j, top: r.top, live: r.live, fade: r.fade, script_diffs: r.script_diffs,
        },
        &|f| s.visit_transcript(&r.session, f),
        &|cx, steps, step_fade| step_item(s, pal, StepItemCall {
            cx, group: &r.group_key, row_key: &r.items.keys[r.skip + j], steps, live: r.live,
            fade: step_fade, after_ids: &r.items.after, output_after: &r.items.output,
        }),
    )
}

#[inline(never)]
fn draw_group(s: &dyn ops::GroupOps, p: &Pal, a: DrawGroupCall<'_>) -> El {
    let DrawGroupCall { session, key, heading, plan, turn, start_id, live, fade } = a;
    chrome::draw_group_inner(
        p,
        chrome::DrawGroupArgs { session, key, heading, plan, turn, start_id, live, fade },
        &chrome::DrawGroupHooks {
            step_memo: s.step_memo(),
            expanded: &|| s.expanded(),
            knobs: &|| s.knobs(),
            ends: &|| s.ends(),
            is_settling: &|| s.is_settling(key),
            smooth_timeline: &|| s.smooth_timeline(),
            reduced_motion: &|| s.reduced_motion(),
            springing: &|| s.springing(),
            full_codemode: &|| s.full_codemode(session),
            flatten_code_mode: &|| s.flatten_code_mode(),
            diagram_open_id: &|| s.diagram_open_id(),
            diagram_width: &|| s.diagram_width(session),
            media_stamp: &|pl| s.media_stamp(pl, session),
            script_file_version: &|| s.script_file_version(session),
            text_stamp: &|pl| s.text_stamp(pl, session),
            attach_trigger_press: &|trigger| s.attach_trigger_press(trigger, session.to_owned(), key.to_owned()),
            build_words: &|| s.build_words(p, WordsCall { session, key, heading, live }),
            build_virtual_list: &|v| s.build_virtual_list(p, v, live, fade),
            visit_transcript: &|f| s.visit_transcript(session, f),
            build_step: &|cx, row_key, steps, step_fade, pl| step_item(s, p, StepItemCall {
                cx, group: key, row_key, steps, live, fade: step_fade, after_ids: &pl.after, output_after: &pl.output,
            }),
            build_rail: &|growing, top, bottom| s.build_rail(p, key.to_owned(), growing, top, bottom),
        },
    )
}

/// Keyed selector path to step `step` inside tool group `group` (`steps-box -> tail-clip -> steps -> rows`).
pub fn group_step_path(group: &str, step: &str) -> String {
    [group, "/steps-box/tail-clip/steps/rows/", step].concat()
}

/// A step that is work running on, in an opened group: a background shell reporting back
/// (`ContextGroup`'s `WorkRun`). Subagents never join a group.
pub(super) fn is_work(st: &Step) -> bool {
    matches!(st, Step::Notice(n) if events::notice_event(n).is_some())
}

/// Borrowed notice id for a work step (empty when `st` is not `Step::Notice`).
#[inline]
pub(super) fn work_notice_id<'a>(st: &'a Step<'_>) -> &'a str {
    match st {
        Step::Notice(n) => n.id.as_str(),
        _ => "",
    }
}

/// The disclosure a group folds by, which its row's clip watches (`timeline::wrap`): a group of
/// thoughts alone opens by its first thought's row (`r-{msg}-{index}`), work alone by the events
/// row it is (`{key}:events:{work}`), and anything else by the group's own key (`c-`).
pub fn group_disclosure_key(key: &str, steps: &[Step]) -> String {
    if let Some(Step::Thought { msg, index, .. }) = steps.first()
        && steps.iter().all(|st| matches!(st, Step::Thought { .. }))
    {
        let mut buf = [0u8; 20];
        return ["r-", *msg, "-", format_u64(*index as u64, &mut buf)].concat();
    }
    if let Some(first) = steps.first().filter(|st| is_work(st))
        && steps.iter().all(is_work)
    {
        return [key, ":events:work-", work_notice_id(first)].concat();
    }
    key.to_owned()
}

/// Length of the planned row run starting at `steps[i]`: consecutive work reports, thoughts,
/// plain reads (from the same source call), file edits, or named skills (from the same source
/// call) share one row.
fn next_run(steps: &[Step], i: usize) -> usize {
    let run = |f: fn(&Step) -> bool| steps[i..].iter().take_while(|st| f(st)).count();
    let src = source_call_id(&steps[i]);
    let same_src_run = |f: fn(&Step) -> bool| {
        steps[i..]
            .iter()
            .take_while(|st| f(st) && source_call_id(st) == src)
            .count()
    };
    match &steps[i] {
        st if is_work(st) => run(is_work),
        Step::Thought { .. } => run(|st| matches!(st, Step::Thought { .. })),
        st if grouped_read(st) => same_src_run(grouped_read),
        st if file_like(st) => run(file_like),
        st if named_skill(st) => same_src_run(named_skill),
        _ => 1,
    }
}

/// An open group's rows: each the step at its first index and how many steps it draws (plain
/// reads, file edits, named skills and work running on in a row share one).
pub(super) fn plan(steps: &[Step], prefix: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = prefix.to_vec();
    let mut i = prefix.last().map_or(0, |&(start, n)| start + n);
    while i < steps.len() {
        let n = next_run(steps, i);
        out.push((i, n));
        i += n;
    }
    out
}

/// The key of the group row whose first step is `steps[i]`, as [`step_item`] keys it: from
/// what the step is (an id, or its place in the transcript, `at`), never its place among the
/// group's steps, so a step joining the group above an open row never remounts the rows under it.
pub(super) fn item_key(steps: &[Step], at: &[Loc], i: usize) -> String {
    let mut b = [0u8; 20];
    match &steps[i] {
        st if is_work(st) => ["work-", work_notice_id(st)].concat(),
        Step::Thought { msg, index, .. } => ["r-", *msg, "-", format_u64(*index as u64, &mut b)].concat(),
        Step::Notice(n) => ["notice-", n.id.as_str()].concat(),
        Step::Text { .. } => match at.get(i) {
            Some(l) => {
                let mut a = [0u8; 20];
                ["text-", format_u64(u64::from(l.entry), &mut a), "-", format_u64(u64::from(l.part), &mut b)].concat()
            }
            None => ["text-", format_u64(i as u64, &mut b)].concat(),
        },
        st if grouped_read(st) => ["reads-", st.tool_ref().map_or("", |t| t.id)].concat(),
        st if file_like(st) => prefixed_file_key("files-", st),
        st if named_skill(st) => ["skills-", st.tool_ref().map_or("", |t| t.id)].concat(),
        st if st.tool_ref().is_some() => ["step-", st.tool_ref().map_or("", |t| t.id)].concat(),
        Step::Change { .. } => prefixed_file_key("files-", &steps[i]),
        _ => ["step-", format_u64(i as u64, &mut b)].concat(),
    }
}

/// How far inside its box an open group's row visually starts (`TRIGGER_INSET` for a 28 pt
/// trigger, `0.0` for a bordered file card, top half-leading for commentary prose).
pub(super) fn step_head(steps: &[Step]) -> f32 {
    let Some(first) = steps.first() else {
        return TRIGGER_INSET;
    };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => TRIGGER_INSET,
        Step::Notice(_) => 0.0,
        Step::Text { body } => crate::timeline::rhythm::prose_top_inset_prose(body),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => {
            if file_run_head_is_card(steps) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        st if st.tool_ref().is_some() => TRIGGER_INSET,
        Step::Change { .. } => {
            if file_step_is_card(first) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        _ => TRIGGER_INSET,
    }
}

/// How far inside its box an open group's row visually ends (`TRIGGER_INSET` for a 28 pt
/// trigger or thought row whose open prose trim lives inside `body_slot`; `0.0` for a card,
/// flat/open execute, or open tool body; bottom half-leading for commentary prose).
pub(super) fn step_foot<S: TimelineHost>(
    s: &S,
    session: &str,
    live: bool,
    steps: &[Step],
    after_ids: &HashSet<&str>,
    output_after: &std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta<&str>>,
) -> f32 {
    let cx = crate::tools::Ctx {
        session,
        live,
        sticky: 0.0,
    };
    step_foot_in(
        steps,
        !output_after.is_empty(),
        &|k| output_after.contains_key(k),
        &|id, c| crate::tools::shows_body_with(s, cx, c, after_ids.contains(id)),
    )
}

/// One open group's row, `steps` those it draws ([`plan`]).
#[inline(never)]
fn step_item(s: &dyn ops::GroupOps, p: &Pal, a: StepItemCall<'_, '_>) -> El {
    let StepItemCall { cx, group, row_key, steps, live, fade, after_ids, output_after } = a;
    step_item_in(
        group, row_key, steps, cx.sticky, live, fade, after_ids,
        &StepItemHooks {
            work: &|evs, key, hold| s.grouped_work(p, cx.session, evs, key, hold),
            thought: &|rkey, sticky| s.thoughts_in_row(p, ThoughtsCall { steps, live, fade, sticky, row_key: Some(rkey) }),
            notice: &|n| s.grouped_notice(p, n),
            text: &|k, b, step_fade| s.markdown(p, cx.session, k, b, step_fade),
            reads: &|calls| s.cached_reads(p, cx, calls),
            files: &|| s.file_runs(p, cx, steps, output_after),
            skills: &|calls| s.cached_skills(p, cx, calls),
            tool: &|c, after_changes| s.tool_view(p, cx, c, after_changes),
        },
    )
}
