//! Immutable group metadata. Transcript borrows end at construction. Offsets are into
//! the full plan even when the virtual list is showing just its rising suffix.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::mem::discriminant;
use std::rc::Rc;

use opencode_kit::model::{Finished, Notice, NoticeKind, Outcome, ToolPart};

use super::blocks::{has_open_thought, with_key};
use super::view::{is_work, item_key, plan, step_foot, step_head};
use super::{Label, Step, file_tool, label};
use crate::TimelineHost;
use crate::activity::label as activity;
use crate::activity::notice_glyph::NoticeHeading;
use crate::timeline::GroupLocs;
use crate::timeline::group_hash::plan::Dependencies;
use crate::tools::script::ScriptOutputMeta;

pub(super) enum Heading {
    Activity { activity: activity::Activity, script_failed: bool },
    Notice(NoticeHeading),
    Used(Label),
}

impl Heading {
    pub(super) fn new(steps: &[Step], named: Option<activity::Activity>) -> Self {
        if let Some(activity) = named {
            let script_failed = steps.iter().any(|step| match step {
                Step::Notice(n) => matches!(n.kind, NoticeKind::Job { script: Some(Outcome::Error), .. }),
                _ => super::call(step).is_some_and(|c| c.script_failed()),
            });
            return Self::Activity { activity, script_failed };
        }
        // A live thought leaves the group and rejoins when it settles. Neither thoughts nor
        // commentary change which notice names the group. Calls and file changes do.
        let mut work = steps.iter().filter(|s| !matches!(s, Step::Thought { .. } | Step::Text { .. }));
        if let (Some(Step::Notice(n)), None) = (work.next(), work.next())
            && let Some(heading) = NoticeHeading::new(n)
        {
            return Self::Notice(heading);
        }
        Self::Used(label(steps))
    }

    pub(super) fn text(&self) -> String {
        match self {
            Self::Activity { activity, script_failed: true } => format!("{} · {}", activity.text(), crate::activity::script_notice::outcome_label(Outcome::Error)),
            Self::Activity { activity, .. } => activity.text(),
            Self::Notice(n) => n.text(),
            Self::Used(l) => l.text(),
        }
    }

    fn bytes(&self) -> usize {
        let strings = |v: &Vec<String>| v.capacity() * size_of::<String>() + v.iter().map(String::capacity).sum::<usize>();
        let clauses = |v: &Vec<activity::Clause>| v.capacity() * size_of::<activity::Clause>()
            + v.iter().map(|c| c.id.capacity() + c.text.capacity()).sum::<usize>();
        match self {
            Self::Notice(n) => n.title.len(),
            Self::Used(l) => l.title.len() + l.before.len() + l.between.len() + l.after.len() + l.text.len(),
            Self::Activity { activity: a, .. } => a.verb.capacity() + a.main.capacity() + strings(&a.chips)
                + strings(&a.others) + strings(&a.other_chips) + a.other_chips_verb.as_ref().map_or(0, String::capacity)
                + clauses(&a.main_clauses) + clauses(&a.other_clauses) + a.cars.capacity() * size_of::<activity::Car>()
                + a.cars.iter().map(|c| c.id.capacity() + c.verb.capacity() + strings(&c.chips) + clauses(&c.clauses)).sum::<usize>(),
        }
    }
}

/// Per-run dependency bitmask (`2 B/run`) gating dynamic host stamps in `step_ver`.
pub(super) const RUN_SKIP_MEMO: u16 = 1 << 0;
pub(super) const RUN_THOUGHT: u16 = 1 << 1;
pub(super) const RUN_TEXT: u16 = 1 << 2;
pub(super) const RUN_TOOL: u16 = 1 << 3;
pub(super) const RUN_FILE_DIFF: u16 = 1 << 4;
pub(super) const RUN_SCRIPT_FB: u16 = 1 << 5;
pub(super) const RUN_SHELL: u16 = 1 << 6;
pub(super) const RUN_MCP_WIDTH: u16 = 1 << 7;
pub(super) const RUN_MATH: u16 = 1 << 8;
pub(super) const RUN_DIAGRAM: u16 = 1 << 9;
pub(super) const RUN_MEDIA: u16 = 1 << 10;
pub(super) const RUN_TEXT_AUX: u16 = 1 << 11;
pub(super) const RUN_OUTPUT_AFTER: u16 = 1 << 12;
pub(super) const RUN_CODE_WRAP: u16 = 1 << 13;

pub(crate) struct GroupPlan {
    pub(super) heading: Heading,
    pub(crate) at: Rc<GroupLocs>,
    pub(crate) runs: Box<[(usize, usize)]>,
    pub(super) run_flags: Box<[u16]>,
    pub(super) keys: Box<[String]>,
    pub(super) edges: Box<[(f32, f32)]>,
    pub(super) after: HashSet<String>,
    pub(super) output: HashMap<String, ScriptOutputMeta>,
    pub(super) files: bool,
    pub(super) open_thought: bool,
    pub(crate) deps: Rc<Dependencies>,
}

mod ops {
    use std::collections::{HashMap, HashSet};

    use opencode_kit::model::ToolFileSummary;

    use super::{Dependencies, ScriptOutputMeta, Step};
    use crate::TimelineHost;

    pub(super) trait PlanOps: 'static {
        fn full_codemode(&self, session: &str) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn step_foot(
            &self,
            session: &str,
            live: bool,
            steps: &[Step<'_>],
            after_ids: &HashSet<&str>,
            output_after: &HashMap<String, ScriptOutputMeta<&str>>,
        ) -> f32;
        fn is_expandable(&self, session: &str, msg: &str, file: &ToolFileSummary) -> bool;
        fn has_open_thought(&self, steps: &[Step<'_>]) -> bool;
        fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool;
        fn dependencies(&self, session: &str, steps: &[Step<'_>]) -> Dependencies;
    }

    const _: Option<&dyn PlanOps> = None;

    impl<S: TimelineHost> PlanOps for S {
        fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
        fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
        fn step_foot(
            &self,
            session: &str,
            live: bool,
            steps: &[Step<'_>],
            after_ids: &HashSet<&str>,
            output_after: &HashMap<String, ScriptOutputMeta<&str>>,
        ) -> f32 {
            super::step_foot(self, session, live, steps, after_ids, output_after)
        }
        fn is_expandable(&self, session: &str, msg: &str, file: &ToolFileSummary) -> bool {
            crate::tools::script::is_expandable(self, session, msg, file)
        }
        fn has_open_thought(&self, steps: &[Step<'_>]) -> bool { super::has_open_thought(self, steps) }
        fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool { crate::tools::script::has_open_fallback(self, session, steps) }
        fn dependencies(&self, session: &str, steps: &[Step<'_>]) -> Dependencies {
            Dependencies::new(self, session, steps)
        }
    }
}

impl GroupPlan {
    #[inline(never)]
    fn new_ops(
        s: &dyn ops::PlanOps, session: &str, steps: &[Step<'_>], at: Rc<GroupLocs>, live: bool,
        extra: &HashSet<&str>, prefix: &[(usize, usize)],
    ) -> Self {
        let scripts = s.full_codemode(session);
        let heading = Heading::new(steps, activity::activity_with(steps, scripts));
        let mut placement = super::script_output_for_steps(steps, scripts && !s.flatten_code_mode());
        placement.after_changes.extend(extra.iter().copied());
        let runs = plan(steps, prefix).into_boxed_slice();
        let keys = runs.iter().map(|&(i, _)| item_key(steps, &at, i)).collect();
        let edges = runs.iter().map(|&(i, n)| {
            let slice = &steps[i..i + n];
            (step_head(slice), s.step_foot(session, live, slice, &placement.after_changes, &placement.output_after))
        }).collect();
        let files = steps.iter().any(|st| file_tool(st) || matches!(st, Step::Change { msg, file, .. }
            if s.is_expandable(session, msg, file)));
        let deps = Rc::new(s.dependencies(session, steps));
        let run_flags = runs.iter().map(|&(i, n)| compute_run_flags(&steps[i..i + n], &placement.after_changes, &placement.output_after, deps.fallback, &|sl| s.has_open_fallback(session, sl))).collect();
        Self {
            heading, at, runs, run_flags, keys, edges, files, open_thought: s.has_open_thought(steps),
            after: placement.after_changes.into_iter().map(str::to_owned).collect(),
            output: placement.output_after.into_iter().map(|(k, m)| (k, m.into_owned())).collect(),
            deps,
        }
    }

    #[inline]
    pub(crate) fn new<S: TimelineHost>(
        s: &S, session: &str, steps: &[Step], at: Rc<GroupLocs>, live: bool, extra: &HashSet<&str>,
        prefix: &[(usize, usize)],
    ) -> Self {
        Self::new_ops(s, session, steps, at, live, extra, prefix)
    }

    pub(crate) fn bytes(&self) -> usize {
        size_of::<Self>() + self.heading.bytes() + self.deps.bytes() + size_of_val(&self.at[..]) + size_of::<GroupLocs>()
            + size_of_val(&*self.runs) + size_of_val(&*self.run_flags) + size_of_val(&*self.edges) + size_of_val(&*self.keys)
            + self.keys.iter().map(String::capacity).sum::<usize>()
            + self.after.capacity() * (size_of::<String>() + 1) + self.after.iter().map(String::capacity).sum::<usize>()
            + self.output.capacity() * (size_of::<(String, ScriptOutputMeta)>() + 1)
            + self.output.iter().map(|(k, m)| k.capacity() + m.script_id.capacity()).sum::<usize>()
    }
}

fn compute_run_flags(slice: &[Step<'_>], after_changes: &HashSet<&str>, output_after: &HashMap<String, ScriptOutputMeta<&str>>, check_fallback: bool, has_fallback: &dyn Fn(&[Step<'_>]) -> bool) -> u16 {
    let (mut flags, mut has_change, has_out) = (0u16, false, !output_after.is_empty());
    for st in slice {
        match st {
            Step::Thought { body, .. } => {
                flags |= RUN_THOUGHT | RUN_CODE_WRAP;
                if body.may_have_math() || body.may_have_fence() { flags |= RUN_MATH; }
                if body.may_have_mermaid() { flags |= RUN_DIAGRAM; }
            }
            // Work event rows track live background-shell state; script-completion notices read
            // `active_session_id` and scan the transcript. Bypass memo on those runs instead.
            st if is_work(st) => return RUN_SKIP_MEMO,
            Step::Notice(n) if matches!(n.kind, NoticeKind::Job { script: Some(_), .. }) => return RUN_SKIP_MEMO,
            Step::Notice(_) => {}
            Step::Text { body } => {
                let (math, fence, url, ses, tick) = (body.may_have_math(), body.may_have_fence(), body.may_have_url(), body.may_have_session_id(), body.may_have_tick());
                flags |= RUN_TEXT;
                if math || fence || ses { flags |= RUN_MATH; }
                if body.may_have_mermaid() { flags |= RUN_DIAGRAM; }
                if fence { flags |= RUN_CODE_WRAP; }
                if math || fence || url || ses || tick || body.may_have_pipe() { flags |= RUN_TEXT_AUX; }
                if body.may_have_image() || url || body.may_have_video_link() || tick || ses { flags |= RUN_MEDIA; }
            }
            Step::Change { msg, script, index, .. } => {
                flags |= RUN_TOOL | RUN_FILE_DIFF;
                has_change = true;
                if has_out && with_key(format_args!("{msg}-{script}-file-{index}"), |k| output_after.contains_key(k)) { flags |= RUN_OUTPUT_AFTER; }
            }
            _ => {
                let Some(t) = st.tool_ref() else { continue };
                if crate::tools::media::media_tool(t.name).is_some() { return RUN_SKIP_MEMO; }
                flags |= RUN_TOOL;
                if file_tool(st) || matches!(t.name, "edit" | "multiedit" | "write" | "patch" | "apply_patch" | "execute") { flags |= RUN_FILE_DIFF; }
                if !t.files.is_empty() { flags |= RUN_MEDIA; }
                if after_changes.contains(t.id) || (has_out && output_after.contains_key(t.id)) { flags |= RUN_OUTPUT_AFTER; }
                if super::codemode::split_tool_namespace(t.name).is_some()
                    && crate::tools::codemode::mcp_min_width(t.summary(), t.name, t.summary().repeat_count()).is_some_and(|w| w.is_finite() && w > 0.0)
                { flags |= RUN_MCP_WIDTH; }
                if matches!(t.name, "shell" | "bash")
                    && crate::tools::shell_follow(&crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload), |_| false).is_some()
                { flags |= RUN_SHELL; }
            }
        }
    }
    if check_fallback && has_change && has_fallback(slice) { flags |= RUN_SCRIPT_FB; }
    flags
}

/// Hashes `n`'s content matching `timeline::group_hash::hash_notice_kind`.
pub(super) fn hash_notice_content(n: &Notice, h: &mut impl Hasher) {
    (&n.id, discriminant(&n.kind)).hash(h);
    match &n.kind {
        NoticeKind::Agent { agent, previous } => (agent, previous).hash(h),
        NoticeKind::Model { model, previous } => (model, previous).hash(h),
        NoticeKind::Moved { directory, previous } => (directory, previous).hash(h),
        NoticeKind::Instructions { sources } => sources.hash(h),
        NoticeKind::Restart | NoticeKind::Idle(_) => {}
        NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child, shell_result }) => (agent, subagent, discriminant(outcome), data, required, shell, child, shell_result).hash(h),
        NoticeKind::Job { id, description, script, required, body } => (id, description, script.as_ref().map(discriminant), required, body).hash(h),
        NoticeKind::Text(text) => text.hash(h),
    }
}

/// Hashes `t`'s identity, summary hashes, and attachments matching `group_hash::detail_part_hash`.
pub(super) fn hash_tool_part(t: &ToolPart, h: &mut impl Hasher) {
    let files = t.files();
    (0u8, &*t.id, &t.name, discriminant(&t.status), files.len(),
        t.payload.summary().input.input_hash, t.payload.summary().metadata_hash).hash(h);
    for f in files {
        (&f.mime, &f.name, &f.media, f.bytes.len(), f.media.is_none().then(|| f.bytes.as_ptr() as usize)).hash(h);
    }
}
