//! A group's label, named by what the agent did (`context-group.tsx`'s `activityLabel` and
//! `workEvents`): its main mode, then what its other calls did. "Edited 2 files · 3 reads,
//! 1 command", "Explored 4 files, 2 searches", "Started 1 shell · finished 1 shell". Subagents
//! never count: each is a row of its own (anomalyco/opencode#64017). Every count comes from the
//! steps' parts, never from the rows drawn (`timeline/facts.ts`' `summarize`, #65012).

use std::collections::HashSet;

use rustc_hash::{FxHashMap, FxHashSet};

use super::events::{self, Event, Kind, Verb};
use super::rules::{self, Layout, Mode};
use crate::turns::Step;

/// The label's words: the verb in muted ink, optional namespace chips, what it touched in base
/// ink, and the rest (plus optional `used <chips>`) after a dot (`activity-label.ts`, `opencode#67341`).
/// One semantically stable clause in an activity label (e.g. `read`, `search`, `command`,
/// `edit`), keeping its node identity across mode promotions (`Explored -> Ran -> Edited`) so
/// surviving clauses glide horizontally instead of tearing down and remounting the whole row.
#[derive(Clone, Debug, PartialEq)]
pub struct Clause {
    pub id: String,
    pub count: Option<usize>,
    pub text: String,
}

/// One self-verbed train car (`Edited a.rs, b.rs`, `Ran 2 commands`, `Read 2 files, 1 search`).
/// Every car keeps its own verb and never renames its clauses when a higher-priority car inserts
/// in front of it, so surviving cars glide smoothly right as 100% rigid blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct Car {
    pub id: String,
    pub verb: String,
    pub chips: Vec<String>,
    pub clauses: Vec<Clause>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub verb: String,
    pub chips: Vec<String>,
    pub main: String,
    pub main_clauses: Vec<Clause>,
    pub others: Vec<String>,
    pub other_clauses: Vec<Clause>,
    pub other_chips: Vec<String>,
    pub other_chips_verb: Option<String>,
    /// Priority-ordered self-verbed train cars (`Edit -> Run -> Tool -> Explore -> Shells`).
    pub cars: Vec<Car>,
}

impl Activity {
    /// The whole label, as its button names it.
    /// Written into one pre-sized `String` (no intermediate head/tail `Vec`s or joins).
    pub fn text(&self) -> String {
        let words = |v: &[String]| v.iter().map(|s| s.len() + 2).sum::<usize>();
        let cap = self.verb.len()
            + self.main.len()
            + words(&self.chips)
            + words(&self.others)
            + words(&self.other_chips)
            + self.other_chips_verb.as_ref().map_or(0, |v| v.len() + 1)
            + 6;
        let mut out = String::with_capacity(cap);
        let verb = (!self.verb.is_empty()).then_some(self.verb.as_str());
        let main = (!self.main.is_empty()).then_some(self.main.as_str());
        let head = verb.into_iter().chain(self.chips.iter().map(String::as_str)).chain(main);
        push_joined(&mut out, head, " ");
        if self.others.is_empty() && self.other_chips.is_empty() {
            return out;
        }
        out.push_str(" · ");
        push_joined(&mut out, self.others.iter().map(String::as_str), ", ");
        if !self.other_chips.is_empty() {
            if !self.others.is_empty() {
                out.push_str(", ");
            }
            if let Some(v) = &self.other_chips_verb {
                out.push_str(v);
                out.push(' ');
            }
            push_joined(&mut out, self.other_chips.iter().map(String::as_str), " ");
        }
        out
    }
}

/// Appends `parts` to `out` separated by `sep` (`join` without the intermediate `Vec`/`String`).
fn push_joined<'a>(out: &mut String, parts: impl Iterator<Item = &'a str>, sep: &str) {
    for (i, part) in parts.enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(part);
    }
}

/// The event a step is, where it is one: a subagent or background shell call, or a notice of
/// one reporting back.
pub fn step_event(st: &Step) -> Option<Event> {
    if let Some(t) = st.tool_ref() {
        let sum = t.summary();
        return (rules::rule_summary(t.name, sum).layout == Layout::Event)
            .then(|| events::tool_event_summary(t.name, t.status, sum))
            .flatten();
    }
    match st {
        Step::Notice(n) => events::notice_event(n),
        _ => None,
    }
}

/// What each background shell in a group did (`workEvents`): one that reports back in the group
/// that started it counts once, as how it ended.
///
/// Each step's event is built once, and the launch and report indexes borrow their ids from
/// those events, so no lookup allocates a key. Shell and session ids come from the app's own
/// server, so `FxHash` is safe here.
pub fn work_events(steps: &[Step]) -> Vec<Event> {
    /// What becomes of a step's event once launches and reports are matched.
    enum Fate {
        Drop,
        Keep,
        Ended { verb: Verb, failed: bool },
    }
    let evs: Vec<Option<Event>> = steps.iter().map(step_event).collect();
    let fates: Vec<Fate> = {
        let launched: FxHashSet<(Kind, &str)> = steps
            .iter()
            .zip(&evs)
            .filter(|(st, _)| st.tool_ref().is_some())
            .filter_map(|(_, e)| events::work_key(e.as_ref()?))
            .collect();
        // Like the `collect` into a map it replaces: a later report of the same work wins.
        let reports: FxHashMap<(Kind, &str), &Event> = steps
            .iter()
            .zip(&evs)
            .filter(|(st, _)| matches!(st, Step::Notice(_)))
            .filter_map(|(_, e)| e.as_ref())
            .filter_map(|e| events::work_key(e).map(|key| (key, e)))
            .collect();
        steps
            .iter()
            .zip(&evs)
            .map(|(st, e)| match (st, e) {
                (_, None) => Fate::Drop,
                (Step::Notice(_), Some(e)) => {
                    if events::work_key(e).is_none_or(|key| !launched.contains(&key)) { Fate::Keep } else { Fate::Drop }
                }
                (st, Some(e)) if st.tool_ref().is_some() => match events::work_key(e).and_then(|key| reports.get(&key)) {
                    Some(o) if e.verb == Verb::Started => Fate::Ended { verb: o.verb, failed: o.failed },
                    _ => Fate::Keep,
                },
                _ => Fate::Drop,
            })
            .collect()
    };
    evs.into_iter()
        .zip(fates)
        .filter_map(|(e, fate)| match fate {
            Fate::Drop => None,
            Fate::Keep => e,
            Fate::Ended { verb, failed } => e.map(|e| Event { verb, failed, running: false, ..e }),
        })
        .collect()
}

/// The most consequential work names a group: changing files over running commands, and both
/// over reading (`modePriority`).
const PRIORITY: [Mode; 4] = [Mode::Edit, Mode::Run, Mode::Tool, Mode::Explore];

/// Single-pass counts gathered across a group's direct calls and (under `full_codemode`) every
/// nested `execute` call, avoiding O(N²) read deduplication and intermediate call vectors.
#[derive(Default)]
struct Counts<'s> {
    files: Vec<&'s str>,
    seen_files: HashSet<&'s str>,
    reads: HashSet<&'s str>,
    direct_namespaces: Vec<String>,
    seen_namespaces: HashSet<String>,
    used: Vec<&'s str>,
    seen_used: HashSet<&'s str>,
    searches: u32,
    web_searches: u32,
    pages: u32,
    skills: u32,
    runs: u32,
    model_calls: u32,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Counts<'_>>() <= 296);

impl<'s> Counts<'s> {
    const FLAG_EDIT: u8 = 1 << 0;
    const FLAG_RUN: u8 = 1 << 1;
    const FLAG_TOOL: u8 = 1 << 2;
    const FLAG_EXPLORE: u8 = 1 << 3;
    const FLAG_UNKNOWN_TOOL: u8 = 1 << 4;

    #[inline]
    fn set_flag(&mut self, bit: u8) { self.flags |= bit; }

    #[inline]
    const fn has_flag(&self, bit: u8) -> bool { (self.flags & bit) != 0 }

    #[inline]
    fn sat_u32(n: usize) -> u32 { u32::try_from(n).unwrap_or(u32::MAX) }

    fn add_file(&mut self, p: &'s str) {
        if self.seen_files.insert(p) {
            self.files.push(p);
        }
    }

    fn record_summary(
        &mut self,
        raw_name: &'s str,
        summary: &'s opencode_kit::model::ToolSummary,
        rule: rules::Rule,
        script_steps: bool,
    ) {
        match rule.mode {
            Mode::Edit => {
                self.set_flag(Self::FLAG_EDIT);
                let mut any = false;
                for f in summary.files() {
                    self.add_file(&f.file);
                    any = true;
                }
                if !any && let Some(p) = summary.input.path() {
                    self.add_file(p);
                }
            }
            Mode::Run => {
                self.set_flag(Self::FLAG_RUN);
                self.runs = self.runs.saturating_add(1);
            }
            Mode::Tool => {
                self.set_flag(Self::FLAG_TOOL);
                let name = rules::current_name(raw_name);
                if name == crate::turns::codemode::CODEMODE_LLM_TOOL {
                    self.model_calls = self.model_calls.saturating_add(1);
                } else if let Some((ns, _)) = crate::turns::codemode::split_tool_namespace(name) {
                    if self.seen_namespaces.insert(ns.to_owned()) {
                        self.direct_namespaces.push(ns.to_owned());
                    }
                } else {
                    let title = crate::turns::tool_title(name);
                    if script_steps && title == name {
                        self.set_flag(Self::FLAG_UNKNOWN_TOOL);
                    } else if self.seen_used.insert(title) {
                        self.used.push(title);
                    }
                }
            }
            Mode::Explore => {
                self.set_flag(Self::FLAG_EXPLORE);
            }
        }
        match rule.name {
            "read" => {
                if let Some(p) = summary.input.path() {
                    self.reads.insert(p);
                }
            }
            "glob" | "grep" | "list" | "codemode_search" => self.searches = self.searches.saturating_add(1),
            "websearch" => self.web_searches = self.web_searches.saturating_add(1),
            "webfetch" => self.pages = self.pages.saturating_add(1),
            "skill" => self.skills = self.skills.saturating_add(1),
            _ => {}
        }
    }

    /// Expands an `execute` script's pre-extracted `metadata.toolCalls` facts directly into `self`
    /// (`stepFacts`, `packages/session-ui/src/timeline/facts.ts:307-350`, `opencode#66650`).
    fn record_script_summary(&mut self, summary: &'s opencode_kit::model::ToolSummary) -> bool {
        let Some(exec) = summary.execute() else { return false };
        let g = &exec.group;
        if !g.any {
            return false;
        }
        if g.has_edit {
            self.set_flag(Self::FLAG_EDIT);
        }
        if g.has_explore {
            self.set_flag(Self::FLAG_EXPLORE);
        }
        if g.runs > 0 {
            self.set_flag(Self::FLAG_RUN);
            self.runs = self.runs.saturating_add(Self::sat_u32(g.runs));
        }
        if g.model_calls > 0 {
            self.set_flag(Self::FLAG_TOOL);
            self.model_calls = self.model_calls.saturating_add(Self::sat_u32(g.model_calls));
        }
        for r in &g.reads {
            self.reads.insert(r.as_ref());
        }
        self.searches = self.searches.saturating_add(Self::sat_u32(g.searches));
        self.web_searches = self.web_searches.saturating_add(Self::sat_u32(g.web_searches));
        self.pages = self.pages.saturating_add(Self::sat_u32(g.pages));
        self.skills = self.skills.saturating_add(Self::sat_u32(g.skills));
        for tool in &g.tools {
            self.set_flag(Self::FLAG_TOOL);
            let title = crate::turns::tool_title(tool);
            if title == tool.as_ref() {
                self.set_flag(Self::FLAG_UNKNOWN_TOOL);
            } else if self.seen_used.insert(title) {
                self.used.push(title);
            }
        }
        true
    }

    fn has_mode(&self, m: Mode) -> bool {
        match m {
            Mode::Edit => self.has_flag(Self::FLAG_EDIT),
            Mode::Run => self.has_flag(Self::FLAG_RUN),
            Mode::Tool => self.has_flag(Self::FLAG_TOOL),
            Mode::Explore => self.has_flag(Self::FLAG_EXPLORE),
        }
    }
}

/// A group's activity label, or `None` for one with neither calls nor work that runs on.
pub fn activity<'s>(steps: &[Step<'s>]) -> Option<Activity> {
    activity_with(steps, false)
}

/// Like [`activity`]; with `script_steps` (`full_codemode`, `opencode#66650`), a script counts
/// as the calls it made rather than as itself, and an edit step leads only once its files have
/// landed (`activity-label.ts:53-59`).
pub fn activity_with<'s>(steps: &[Step<'s>], script_steps: bool) -> Option<Activity> {
    let work = work_events(steps);
    activity_with_work(steps, &work, script_steps)
}

/// Like [`activity_with`], reusing precomputed `work_events(steps)`.
pub fn activity_with_work<'s>(steps: &[Step<'s>], work: &[Event], script_steps: bool) -> Option<Activity> {
    use opencode_i18n::{plural, t};
    let mut counts = Counts::default();
    let mut fallback_scripts: Vec<&str> = Vec::new();
    let mut non_fallback_calls = false;
    for st in steps {
        let Some(t) = st.tool_ref() else { continue };
        let sum = t.summary();
        let rule = rules::rule_summary(t.name, sum);
        if rule.layout == Layout::Event {
            continue;
        }
        if script_steps && rule.name == "execute" {
            if counts.record_script_summary(sum) {
                non_fallback_calls = true;
            } else {
                // A stepless script counts as itself only when nothing else in its group counts,
                // other than its own script file changes (`withoutFallbacks`,
                // `packages/session-ui/src/timeline/facts.ts:313-323`, `opencode#67428`).
                fallback_scripts.push(t.id);
            }
            continue;
        }
        non_fallback_calls = true;
        counts.record_summary(t.name, sum, rule, script_steps);
    }
    let (buckets, _) = events::summarize_shells(work);
    let launched: Vec<String> = buckets.iter().map(|b| events::launch_count(b.verb, b.count)).collect();
    // The files a script changed count as files where they are placed in the group, after direct
    // edits (`activityFacts`), and name the group as edits do.
    let mut other_script_files = false;
    for st in steps {
        if let &Step::Change { script, file, .. } = st
            && !file.file.is_empty()
        {
            counts.add_file(&file.file);
            if !fallback_scripts.contains(&script) {
                other_script_files = true;
            }
        }
    }
    if !fallback_scripts.is_empty() && !non_fallback_calls && !other_script_files && buckets.is_empty() {
        counts.set_flag(Counts::FLAG_RUN);
        counts.runs = counts.runs.saturating_add(Counts::sat_u32(fallback_scripts.len()));
    }
    // Counting a script's steps, an edit step leads only once its files have landed
    // (`packages/session-ui/src/timeline-next/tools/activity-label.ts:53-59`).
    let Some(mode) = PRIORITY.into_iter().find(|&m| {
        if m == Mode::Edit && script_steps {
            !counts.files.is_empty()
        } else {
            counts.has_mode(m) || (m == Mode::Edit && !counts.files.is_empty())
        }
    }) else {
        let first = buckets.first()?;
        let main_text = opencode_i18n::plural!("ui.timeline.event.shells", first.count);
        let main_clauses = vec![Clause { id: format!("shell-{:?}", first.verb), count: Some(first.count), text: main_text.clone() }];
        let other_clauses = buckets[1..]
            .iter()
            .zip(launched[1..].iter())
            .map(|(b, text)| Clause { id: format!("shell-{:?}", b.verb), count: Some(b.count), text: text.clone() })
            .collect();
        let cars: Vec<Car> = buckets
            .iter()
            .map(|b| {
                let text = opencode_i18n::plural!("ui.timeline.event.shells", b.count);
                Car {
                    id: format!("shell-{:?}", b.verb),
                    verb: events::verb_word(b.verb).to_owned(),
                    chips: Vec::new(),
                    clauses: vec![Clause { id: format!("shell-{:?}", b.verb), count: Some(b.count), text }],
                }
            })
            .collect();
        return Some(Activity {
            verb: events::verb_word(first.verb).to_owned(),
            chips: Vec::new(),
            main: main_text,
            main_clauses,
            others: launched[1..].to_vec(),
            other_clauses,
            other_chips: Vec::new(),
            other_chips_verb: None,
            cars,
        });
    };
    let files = &counts.files;
    // Reads count as files where exploring names the group, and as reads beside other work.
    let explore = |main: bool| -> Vec<Clause> {
        let mut out = Vec::new();
        let mut add = |id: &str, n: usize, s: String| {
            if n > 0 {
                out.push(Clause { id: id.to_owned(), count: Some(n), text: s });
            }
        };
        let n = counts.reads.len();
        add("read", n, if main { plural!("ui.timeline.activity.files", n) } else { plural!("ui.timeline.activity.reads", n) });
        add("search", counts.searches as usize, plural!("ui.timeline.activity.searches", counts.searches as usize));
        add("web-search", counts.web_searches as usize, plural!("ui.timeline.activity.webSearches", counts.web_searches as usize));
        add("page", counts.pages as usize, plural!("ui.timeline.activity.pages", counts.pages as usize));
        add("skill", counts.skills as usize, plural!("ui.timeline.activity.skills", counts.skills as usize));
        out
    };
    // Commands are counted, never quoted: a command can be any length.
    let commands: Vec<Clause> = (counts.runs > 0)
        .then(|| Clause { id: "command".to_owned(), count: Some(counts.runs as usize), text: plural!("ui.timeline.activity.commands", counts.runs as usize) })
        .into_iter()
        .collect();
    let mut used: Vec<Clause> = Vec::new();
    if counts.model_calls > 0 {
        used.push(Clause { id: "model-call".to_owned(), count: Some(counts.model_calls as usize), text: plural!("ui.timeline.activity.modelCalls", counts.model_calls as usize) });
    }
    let unknown_tool = counts.has_flag(Counts::FLAG_UNKNOWN_TOOL);
    for u in counts.used {
        used.push(Clause { id: format!("tool-{u}"), count: None, text: u.to_owned() });
    }
    if unknown_tool {
        let other = t!("ui.timeline.activity.otherTool");
        if counts.seen_used.insert(other) {
            used.push(Clause { id: "tool-other".to_owned(), count: None, text: other.to_owned() });
        }
    }
    let launched_clauses: Vec<Clause> = buckets
        .iter()
        .zip(launched.iter())
        .map(|(b, text)| Clause { id: format!("shell-{:?}", b.verb), count: Some(b.count), text: text.clone() })
        .collect();
    let others_of = |m: Mode| -> Vec<Clause> {
        match m {
            Mode::Explore => explore(false),
            Mode::Edit if !files.is_empty() => vec![Clause { id: "edit".to_owned(), count: Some(files.len()), text: plural!("ui.timeline.activity.editedFiles", files.len()) }],
            Mode::Edit => Vec::new(),
            Mode::Run => commands.clone(),
            Mode::Tool => used.clone(),
        }
    };
    let main_clauses: Vec<Clause> = match mode {
        Mode::Edit if files.len() <= 2 => files
            .iter()
            .map(|p| {
                let name = crate::tools::file_name(p).to_owned();
                Clause { id: format!("edit-file-{name}"), count: None, text: name }
            })
            .collect(),
        Mode::Edit => vec![Clause { id: "edit".to_owned(), count: Some(files.len()), text: plural!("ui.timeline.activity.files", files.len()) }],
        Mode::Run => commands.clone(),
        Mode::Tool => used.clone(),
        Mode::Explore => explore(true),
    };
    let mut main = String::with_capacity(main_clauses.iter().map(|c| c.text.len() + 2).sum());
    push_joined(&mut main, main_clauses.iter().map(|c| c.text.as_str()), ", ");
    let verb = match mode {
        Mode::Explore => t!("ui.timeline.activity.explored"),
        Mode::Edit => t!("ui.timeline.activity.edited"),
        Mode::Run => t!("ui.timeline.activity.ran"),
        Mode::Tool => t!("ui.timeline.activity.used"),
    };
    let other_clauses: Vec<Clause> = PRIORITY
        .into_iter()
        .filter(|m| *m != mode)
        .flat_map(others_of)
        .chain(launched_clauses)
        .collect();
    let others = other_clauses.iter().map(|c| c.text.clone()).collect();
    let chips = if mode == Mode::Tool { counts.direct_namespaces.clone() } else { Vec::new() };
    let other_chips = if mode != Mode::Tool { counts.direct_namespaces } else { Vec::new() };
    let other_chips_verb = (!other_chips.is_empty()).then(|| t!("ui.timeline.activity.usedOther").to_owned());
    // Build self-verbed priority-ordered train cars: Edit -> Run -> Tool -> Explore -> Shells.
    // Crucially, Explore keeps "Read 2 files, 1 search" (or "Explored 1 search" when 0 reads)
    // untouched when Ran or Edited promotes in front — zero renames, zero verb swaps!
    let mut cars: Vec<Car> = Vec::new();
    if !files.is_empty() {
        let clauses = if files.len() <= 2 {
            files.iter().map(|p| {
                let name = crate::tools::file_name(p).to_owned();
                Clause { id: format!("edit-file-{name}"), count: None, text: name }
            }).collect()
        } else {
            vec![Clause { id: "edit".to_owned(), count: Some(files.len()), text: plural!("ui.timeline.activity.files", files.len()) }]
        };
        cars.push(Car { id: "edit".to_owned(), verb: t!("ui.timeline.activity.edited").to_owned(), chips: Vec::new(), clauses });
    }
    if !commands.is_empty() {
        cars.push(Car { id: "run".to_owned(), verb: t!("ui.timeline.activity.ran").to_owned(), chips: Vec::new(), clauses: commands.clone() });
    }
    let ns_chips = if mode == Mode::Tool { chips.clone() } else { other_chips.clone() };
    if !used.is_empty() || !ns_chips.is_empty() {
        cars.push(Car { id: "tool".to_owned(), verb: t!("ui.timeline.activity.used").to_owned(), chips: ns_chips, clauses: used.clone() });
    }
    let explore_clauses = explore(true);
    if !explore_clauses.is_empty() {
        let explore_verb = if !counts.reads.is_empty() {
            "Read".to_owned()
        } else {
            t!("ui.timeline.activity.explored").to_owned()
        };
        cars.push(Car { id: "explore".to_owned(), verb: explore_verb, chips: Vec::new(), clauses: explore_clauses });
    }
    for b in &buckets {
        let text = opencode_i18n::plural!("ui.timeline.event.shells", b.count);
        cars.push(Car {
            id: format!("shell-{:?}", b.verb),
            verb: events::verb_word(b.verb).to_owned(),
            chips: Vec::new(),
            clauses: vec![Clause { id: format!("shell-{:?}", b.verb), count: Some(b.count), text }],
        });
    }
    Some(Activity { verb: verb.to_owned(), chips, main, main_clauses, others, other_clauses, other_chips, other_chips_verb, cars })
}
