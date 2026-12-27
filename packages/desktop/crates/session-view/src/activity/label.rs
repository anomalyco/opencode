//! A group's label, named by what the agent did (`context-group.tsx`'s `activityLabel` and
//! `workEvents`): its main mode, then what its other calls did. "Edited 2 files · 3 reads,
//! 1 command", "Explored 4 files, 2 searches", "Started 1 shell · finished 1 shell". Subagents
//! never count: each is a row of its own (anomalyco/opencode#64017). Every count comes from the
//! steps' parts, never from the rows drawn (`timeline/facts.ts`' `summarize`, #65012).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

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
    pub id: Cow<'static, str>,
    pub count: Option<usize>,
    pub text: String,
}

/// One self-verbed train car (`Edited a.rs, b.rs`, `Ran 2 commands`, `Read 2 files, 1 search`).
/// Every car keeps its own verb and never renames its clauses when a higher-priority car inserts
/// in front of it, so surviving cars glide smoothly right as 100% rigid blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct Car {
    pub id: &'static str,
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
        let chips = words(&self.chips) + words(&self.others) + words(&self.other_chips);
        let cap = self.verb.len() + self.main.len() + chips + self.other_chips_verb.as_ref().map_or(0, |v| v.len() + 1) + 6;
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
            .then(|| events::tool_event_summary(t.id, t.name, t.status, sum))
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
/// those events, so no lookup allocates a key. Groups with no events return `Vec::new()` with zero
/// heap allocations, and single-source groups (only tool events or only notices) return directly
/// without allocating match indexes.
pub fn work_events(steps: &[Step]) -> Vec<Event> {
    /// What becomes of a step's event once launches and reports are matched.
    enum Fate { Drop, Keep, Ended { verb: Verb, failed: bool, shell_result: Option<std::sync::Arc<opencode_kit::model::ShellFinished>> } }
    /// Which event sources have been pushed into `out`; tracks per-item origin only once both appear.
    enum Seen { None, Tools, Notices, Mixed(Vec<bool>) }
    let mut out = Vec::new();
    let mut seen = Seen::None;
    for st in steps {
        let Some(ev) = step_event(st) else { continue };
        let notice = matches!(st, Step::Notice(_));
        if !notice && st.tool_ref().is_none() {
            continue;
        }
        seen = match (seen, notice) {
            (Seen::None | Seen::Tools, false) => Seen::Tools,
            (Seen::None | Seen::Notices, true) => Seen::Notices,
            (Seen::Tools, true) | (Seen::Notices, false) => {
                let mut flags = Vec::with_capacity(out.len() + 1);
                flags.resize(out.len(), !notice);
                flags.push(notice);
                Seen::Mixed(flags)
            }
            (Seen::Mixed(mut flags), n) => {
                flags.push(n);
                Seen::Mixed(flags)
            }
        };
        out.push(ev);
    }
    let Seen::Mixed(is_notice) = seen else { return out };
    let fates: Option<Vec<Fate>> = 'match_events: {
        let launched: HashSet<(Kind, &str)> = out
            .iter()
            .zip(&is_notice)
            .filter(|&(_, &notice)| !notice)
            .filter_map(|(e, _)| events::work_key(e))
            .collect();
        if launched.is_empty() {
            break 'match_events None;
        }
        // Like the `collect` into a map it replaces: a later report of the same work wins.
        let reports: HashMap<(Kind, &str), &Event> = out
            .iter()
            .zip(&is_notice)
            .filter(|&(_, &notice)| notice)
            .filter_map(|(e, _)| events::work_key(e).map(|key| (key, e)))
            .collect();
        if reports.is_empty() {
            break 'match_events None;
        }
        Some(
            out.iter()
                .zip(&is_notice)
                .map(|(e, &notice)| {
                    if notice {
                        if events::work_key(e).is_none_or(|key| !launched.contains(&key)) { Fate::Keep } else { Fate::Drop }
                    } else {
                        match events::work_key(e).and_then(|key| reports.get(&key)) {
                            Some(o) if e.verb == Verb::Started => Fate::Ended { verb: o.verb, failed: o.failed, shell_result: o.shell_result.clone() },
                            _ => Fate::Keep,
                        }
                    }
                })
                .collect(),
        )
    };
    let Some(fates) = fates else { return out };
    let mut fates = fates.into_iter();
    out.retain_mut(|e| match fates.next() {
        Some(Fate::Keep) => true,
        Some(Fate::Ended { verb, failed, shell_result }) => {
            e.verb = verb;
            e.failed = failed;
            e.running = false;
            if let Some(sr) = shell_result {
                e.shell_result = Some(sr);
            }
            true
        }
        Some(Fate::Drop) | None => false,
    });
    out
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
    direct_namespaces: Vec<&'s str>,
    seen_namespaces: HashSet<&'s str>,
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

    fn add_file(&mut self, p: &'s str) {
        if self.seen_files.insert(p) {
            self.files.push(p);
        }
    }

    /// Counts tool `title` as used, or as some other tool when it has no title of its own.
    fn use_tool(&mut self, title: &'s str, unknown: bool) {
        if unknown {
            self.set_flag(Self::FLAG_UNKNOWN_TOOL);
        } else if self.seen_used.insert(title) {
            self.used.push(title);
        }
    }

    fn record_summary(
        &mut self,
        raw_name: &'s str,
        summary: &'s opencode_kit::model::ToolSummary,
        rule: rules::Rule,
        script_steps: bool,
        skip_automation: bool,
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
                bump(&mut self.runs, 1);
            }
            Mode::Tool => {
                let name = rules::current_name(raw_name);
                if name == crate::turns::codemode::CODEMODE_LLM_TOOL {
                    self.set_flag(Self::FLAG_TOOL);
                    bump(&mut self.model_calls, 1);
                } else if let Some((ns, _)) = crate::turns::codemode::split_tool_namespace(name) {
                    if !(skip_automation && ns == "automation") {
                        self.set_flag(Self::FLAG_TOOL);
                        if self.seen_namespaces.insert(ns) {
                            self.direct_namespaces.push(ns);
                        }
                    }
                } else {
                    self.set_flag(Self::FLAG_TOOL);
                    let title = crate::turns::tool_title(name);
                    self.use_tool(title, script_steps && title == name);
                }
            }
            Mode::Explore => self.set_flag(Self::FLAG_EXPLORE),
        }
        match rule.name {
            "read" => {
                if let Some(p) = summary.input.path() {
                    self.reads.insert(p);
                }
            }
            "glob" | "grep" | "list" | "codemode_search" => bump(&mut self.searches, 1),
            "websearch" => bump(&mut self.web_searches, 1),
            "webfetch" => bump(&mut self.pages, 1),
            "skill" => bump(&mut self.skills, 1),
            _ => {}
        }
    }

    /// Expands an `execute` script's pre-extracted `metadata.toolCalls` facts directly into `self`
    /// (`stepFacts`, `packages/session-ui/src/timeline/facts.ts:307-350`, `opencode#66650`).
    fn record_script_summary(&mut self, summary: &'s opencode_kit::model::ToolSummary, skip_automation: bool) -> bool {
        let Some(exec) = summary.execute() else { return false };
        let g = &exec.group;
        if !g.any {
            return false;
        }
        let modes = [(g.has_edit, Self::FLAG_EDIT), (g.has_explore, Self::FLAG_EXPLORE), (g.runs > 0, Self::FLAG_RUN), (g.model_calls > 0, Self::FLAG_TOOL)];
        for (_, bit) in modes.into_iter().filter(|&(on, _)| on) {
            self.set_flag(bit);
        }
        for r in &g.reads {
            self.reads.insert(r.as_ref());
        }
        for (n, by) in [(&mut self.runs, g.runs), (&mut self.model_calls, g.model_calls), (&mut self.searches, g.searches)] {
            bump(n, by);
        }
        for (n, by) in [(&mut self.web_searches, g.web_searches), (&mut self.pages, g.pages), (&mut self.skills, g.skills)] {
            bump(n, by);
        }
        for tool in &g.tools {
            if skip_automation && crate::turns::codemode::split_tool_namespace(tool).is_some_and(|(ns, _)| ns == "automation") {
                continue;
            }
            self.set_flag(Self::FLAG_TOOL);
            let title = crate::turns::tool_title(tool);
            self.use_tool(title, title == tool.as_ref());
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

/// Adds `by` to count `n`, saturating at `u32::MAX`.
fn bump(n: &mut u32, by: usize) {
    *n = n.saturating_add(u32::try_from(by).unwrap_or(u32::MAX));
}

#[inline]
fn clause(id: impl Into<Cow<'static, str>>, count: Option<usize>, text: String) -> Clause {
    Clause { id: id.into(), count, text }
}

fn car(id: &'static str, verb: &str, chips: Vec<String>, clauses: Vec<Clause>) -> Car {
    Car { id, verb: verb.to_owned(), chips, clauses }
}

const fn shell_verb_id(verb: Verb) -> &'static str {
    match verb {
        Verb::Started => "shell-Started",
        Verb::Ran => "shell-Ran",
        Verb::Finished => "shell-Finished",
        Verb::Stopped => "shell-Stopped",
        Verb::Updated => "shell-Updated",
    }
}

/// A shell bucket's clause, reading `text`.
fn shell_clause(b: &events::Bucket, text: String) -> Clause {
    clause(shell_verb_id(b.verb), Some(b.count), text)
}

/// A shell bucket's own self-verbed car (`Started 1 shell`).
fn shell_car(b: &events::Bucket) -> Car {
    let text = opencode_i18n::plural!("ui.timeline.event.shells", b.count);
    car(shell_verb_id(b.verb), events::verb_word(b.verb), Vec::new(), vec![shell_clause(b, text)])
}

/// The verb a mode names a group with.
fn mode_verb(mode: Mode) -> &'static str {
    match mode {
        Mode::Explore => opencode_i18n::t!("ui.timeline.activity.explored"),
        Mode::Edit => opencode_i18n::t!("ui.timeline.activity.edited"),
        Mode::Run => opencode_i18n::t!("ui.timeline.activity.ran"),
        Mode::Tool => opencode_i18n::t!("ui.timeline.activity.used"),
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
    let event_notices = steps
        .iter()
        .filter(|st| matches!(st, Step::Notice(n) if matches!(n.kind, opencode_kit::model::NoticeKind::Event(_))))
        .count();
    let skip_automation = event_notices > 0;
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
        if rule.name == "shell" && !sum.from_execute() && !rules::shell_started(t.status, sum) {
            continue;
        }
        // A flattened error describes the calls alongside it, not an extra command.
        if (script_steps || sum.script_error()) && rule.name == "execute" {
            if counts.record_script_summary(sum, skip_automation) {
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
        counts.record_summary(t.name, sum, rule, script_steps, skip_automation);
    }
    let (buckets, _) = events::summarize_shells(work);
    let launched: Vec<String> = buckets.iter().map(|b| events::launch_count(b.verb, b.count)).collect();
    let event_clause = (event_notices > 0).then(|| {
        clause("event", Some(event_notices), plural!("rune.activity.event", event_notices))
    });
    let event_car = event_clause
        .as_ref()
        .map(|c| car("event", t!("rune.activity.received"), Vec::new(), vec![c.clone()]));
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
        bump(&mut counts.runs, fallback_scripts.len());
    }
    // Counting a script's steps, an edit step leads only once its files have landed
    // (`packages/session-ui/src/timeline-next/tools/activity-label.ts:53-59`).
    let edits = |m: Mode| m == Mode::Edit && !counts.files.is_empty();
    let Some(mode) = PRIORITY.into_iter().find(|&m| edits(m) || (!(m == Mode::Edit && script_steps) && counts.has_mode(m))) else {
        if let Some(ev) = event_car {
            let main_clause = ev.clauses[0].clone();
            let main = main_clause.text.clone();
            let mut cars = vec![ev];
            cars.extend(buckets.iter().map(shell_car));
            return Some(Activity {
                verb: t!("rune.activity.received").to_owned(),
                chips: Vec::new(),
                main_clauses: vec![main_clause],
                main,
                others: launched.clone(),
                other_clauses: buckets.iter().zip(&launched).map(|(b, text)| shell_clause(b, text.clone())).collect(),
                other_chips: Vec::new(),
                other_chips_verb: None,
                cars,
            });
        }
        let first = buckets.first()?;
        let main = plural!("ui.timeline.event.shells", first.count);
        return Some(Activity {
            verb: events::verb_word(first.verb).to_owned(),
            chips: Vec::new(),
            main_clauses: vec![shell_clause(first, main.clone())],
            main,
            others: launched[1..].to_vec(),
            other_clauses: buckets[1..].iter().zip(&launched[1..]).map(|(b, text)| shell_clause(b, text.clone())).collect(),
            other_chips: Vec::new(),
            other_chips_verb: None,
            cars: buckets.iter().map(shell_car).collect(),
        });
    };
    let files = &counts.files;
    // Reads count as files where exploring names the group, and as reads beside other work.
    let explore = |main: bool| -> Vec<Clause> {
        let n = counts.reads.len();
        let [searches, web_searches, pages, skills] = [counts.searches, counts.web_searches, counts.pages, counts.skills].map(|n| n as usize);
        [
            ("read", n, if main { plural!("ui.timeline.activity.files", n) } else { plural!("ui.timeline.activity.reads", n) }),
            ("search", searches, plural!("ui.timeline.activity.searches", searches)),
            ("web-search", web_searches, plural!("ui.timeline.activity.webSearches", web_searches)),
            ("page", pages, plural!("ui.timeline.activity.pages", pages)),
            ("skill", skills, plural!("ui.timeline.activity.skills", skills)),
        ]
        .into_iter()
        .filter(|&(_, n, _)| n > 0)
        .map(|(id, n, text)| clause(id, Some(n), text))
        .collect()
    };
    // Commands are counted, never quoted: a command can be any length.
    let runs = counts.runs as usize;
    let commands: Vec<Clause> = (runs > 0).then(|| clause("command", Some(runs), plural!("ui.timeline.activity.commands", runs))).into_iter().collect();
    let calls = counts.model_calls as usize;
    let mut used: Vec<Clause> = (calls > 0).then(|| clause("model-call", Some(calls), plural!("ui.timeline.activity.modelCalls", calls))).into_iter().collect();
    let unknown_tool = counts.has_flag(Counts::FLAG_UNKNOWN_TOOL);
    used.extend(counts.used.into_iter().map(|u| clause(["tool-", u].concat(), None, u.to_owned())));
    if unknown_tool {
        let other = t!("ui.timeline.activity.otherTool");
        if counts.seen_used.insert(other) {
            used.push(clause("tool-other", None, other.to_owned()));
        }
    }
    let others_of = |m: Mode| -> Vec<Clause> {
        match m {
            Mode::Explore => explore(false),
            Mode::Edit if !files.is_empty() => vec![clause("edit", Some(files.len()), plural!("ui.timeline.activity.editedFiles", files.len()))],
            Mode::Edit => Vec::new(),
            Mode::Run => commands.clone(),
            Mode::Tool => used.clone(),
        }
    };
    // Up to two edited files are named, more are counted.
    let edit_clauses = || -> Vec<Clause> {
        if files.len() > 2 {
            return vec![clause("edit", Some(files.len()), plural!("ui.timeline.activity.files", files.len()))];
        }
        files
            .iter()
            .map(|p| {
                let name = crate::tools::file_name(p);
                clause(["edit-file-", name].concat(), None, name.to_owned())
            })
            .collect()
    };
    let edit = (!files.is_empty()).then(edit_clauses);
    let explore_main = explore(true);
    let main_clauses: Vec<Clause> = match mode {
        Mode::Edit => edit.clone().unwrap_or_default(),
        Mode::Run => commands.clone(),
        Mode::Tool => used.clone(),
        Mode::Explore => explore_main.clone(),
    };
    let mut main = String::with_capacity(main_clauses.iter().map(|c| c.text.len() + 2).sum());
    push_joined(&mut main, main_clauses.iter().map(|c| c.text.as_str()), ", ");
    let launched_clauses = buckets.iter().zip(&launched).map(|(b, text)| shell_clause(b, text.clone()));
    let event_other = event_clause.map(|c| {
        clause("event", c.count, format!("{} {}", t!("rune.activity.received"), c.text))
    });
    let other_clauses: Vec<Clause> = PRIORITY
        .into_iter()
        .filter(|m| *m != mode)
        .flat_map(others_of)
        .chain(launched_clauses)
        .chain(event_other)
        .collect();
    let others = other_clauses.iter().map(|c| c.text.clone()).collect();
    let direct_namespaces: Vec<String> = counts.direct_namespaces.into_iter().map(str::to_owned).collect();
    let (chips, other_chips) = if mode == Mode::Tool {
        (direct_namespaces, Vec::new())
    } else {
        (Vec::new(), direct_namespaces)
    };
    let other_chips_verb = (!other_chips.is_empty()).then(|| t!("ui.timeline.activity.usedOther").to_owned());
    // Build self-verbed priority-ordered train cars: Edit -> Run -> Tool -> Explore -> Shells -> Event.
    // Crucially, Explore keeps "Read 2 files, 1 search" (or "Explored 1 search" when 0 reads)
    // untouched when Ran or Edited promotes in front — zero renames, zero verb swaps!
    let mut cars: Vec<Car> = Vec::new();
    if let Some(clauses) = edit {
        cars.push(car("edit", mode_verb(Mode::Edit), Vec::new(), clauses));
    }
    if !commands.is_empty() {
        cars.push(car("run", mode_verb(Mode::Run), Vec::new(), commands));
    }
    let ns_chips = if mode == Mode::Tool { chips.clone() } else { other_chips.clone() };
    if !used.is_empty() || !ns_chips.is_empty() {
        cars.push(car("tool", mode_verb(Mode::Tool), ns_chips, used));
    }
    if !explore_main.is_empty() {
        let verb = if counts.reads.is_empty() { mode_verb(Mode::Explore) } else { t!("rune.activity.read") };
        cars.push(car("explore", verb, Vec::new(), explore_main));
    }
    cars.extend(buckets.iter().map(shell_car));
    if let Some(ev) = event_car {
        cars.push(ev);
    }
    Some(Activity { verb: mode_verb(mode).to_owned(), chips, main, main_clauses, others, other_clauses, other_chips, other_chips_verb, cars })
}
