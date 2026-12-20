//! Immutable group metadata. Transcript borrows end at construction. Offsets are into
//! the full plan even when the virtual list is showing just its rising suffix.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::model::{NoticeKind, Outcome};

use super::blocks::has_open_thought;
use super::view::{item_key, plan, step_foot, step_head};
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

pub(crate) struct GroupPlan {
    pub(super) heading: Heading,
    pub(crate) at: Rc<GroupLocs>,
    pub(crate) runs: Box<[(usize, usize)]>,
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
        Self {
            heading, at, runs, keys, edges, files, open_thought: s.has_open_thought(steps),
            after: placement.after_changes.into_iter().map(str::to_owned).collect(),
            output: placement.output_after.into_iter().map(|(k, m)| (k, m.into_owned())).collect(),
            deps: Rc::new(s.dependencies(session, steps)),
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
            + size_of_val(&*self.runs) + size_of_val(&*self.edges) + size_of_val(&*self.keys)
            + self.keys.iter().map(String::capacity).sum::<usize>()
            + self.after.capacity() * (size_of::<String>() + 1) + self.after.iter().map(String::capacity).sum::<usize>()
            + self.output.capacity() * (size_of::<(String, ScriptOutputMeta)>() + 1)
            + self.output.iter().map(|(k, m)| k.capacity() + m.script_id.capacity()).sum::<usize>()
    }
}
