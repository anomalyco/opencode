//! A group's label, named by what the agent did (`context-group.tsx`'s `activityLabel` and
//! `workEvents`): its main mode, then what its other calls did. "Edited 2 files · 3 reads,
//! 1 command", "Explored 4 files, 2 searches", "Started 1 shell · finished 1 shell". Subagents
//! never count: each is a row of its own (anomalyco/opencode#64017). Every count comes from the
//! steps' parts, never from the rows drawn (`timeline/facts.ts`' `summarize`, #65012).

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
    pub fn text(&self) -> String {
        let mut head_parts: Vec<&str> = Vec::new();
        if !self.verb.is_empty() { head_parts.push(&self.verb); }
        for c in &self.chips { head_parts.push(c); }
        if !self.main.is_empty() { head_parts.push(&self.main); }
        let head = head_parts.join(" ");
        let mut tail = self.others.clone();
        if !self.other_chips.is_empty() {
            let joined = self.other_chips.join(" ");
            if let Some(v) = &self.other_chips_verb {
                tail.push(format!("{v} {joined}"));
            } else {
                tail.push(joined);
            }
        }
        if tail.is_empty() { head } else { format!("{head} · {}", tail.join(", ")) }
    }
}

/// The event a step is, where it is one: a subagent or background shell call, or a notice of
/// one reporting back.
pub fn step_event(st: &Step) -> Option<Event> {
    if let Some(t) = st.tool_ref() {
        return (rules::rule(t.name, t.input).layout == Layout::Event)
            .then(|| events::tool_event(t.name, t.title, t.status, t.input, t.metadata))
            .flatten();
    }
    match st {
        Step::Notice(n) => events::notice_event(n),
        _ => None,
    }
}

/// What each background shell in a group did (`workEvents`): one that reports back in the group
/// that started it counts once, as how it ended.
pub fn work_events(steps: &[Step]) -> Vec<Event> {
    let launch = |st: &Step| st.tool_ref().and_then(|_| step_event(st));
    let launched: HashSet<(Kind, String)> = steps.iter().filter_map(launch).filter_map(|e| events::work_key(&e).map(|(k, id)| (k, id.to_owned()))).collect();
    let reports: HashMap<(Kind, String), Event> = steps.iter().filter(|st| matches!(st, Step::Notice(_))).filter_map(step_event)
        .filter_map(|e| events::work_key(&e).map(|(k, id)| ((k, id.to_owned()), e.clone()))).collect();
    steps.iter().filter_map(|st| match st {
        Step::Notice(_) => step_event(st).filter(|e| events::work_key(e).is_none_or(|(k, id)| !launched.contains(&(k, id.to_owned())))),
        _ if st.tool_ref().is_some() => {
            let e = launch(st)?;
            let outcome = events::work_key(&e).and_then(|(k, id)| reports.get(&(k, id.to_owned())));
            Some(match outcome {
                Some(o) if e.verb == Verb::Started => Event { verb: o.verb, failed: o.failed, ..e },
                _ => e,
            })
        }
        _ => None,
    }).collect()
}

/// The most consequential work names a group: changing files over running commands, and both
/// over reading (`modePriority`).
const PRIORITY: [Mode; 4] = [Mode::Edit, Mode::Run, Mode::Tool, Mode::Explore];

/// Single-pass counts gathered across a group's direct calls and (under `full_codemode`) every
/// nested `execute` call, avoiding O(N²) read deduplication and intermediate call vectors.
#[derive(Default)]
struct Counts<'s> {
    has_edit: bool,
    has_run: bool,
    has_tool: bool,
    has_explore: bool,
    files: Vec<&'s str>,
    seen_files: HashSet<&'s str>,
    reads: HashSet<&'s str>,
    searches: usize,
    web_searches: usize,
    pages: usize,
    skills: usize,
    runs: usize,
    model_calls: usize,
    direct_namespaces: Vec<String>,
    seen_namespaces: HashSet<String>,
    used: Vec<&'s str>,
    seen_used: HashSet<&'s str>,
    unknown_tool: bool,
}

impl<'s> Counts<'s> {
    fn add_file(&mut self, p: &'s str) {
        if self.seen_files.insert(p) {
            self.files.push(p);
        }
    }

    fn record(
        &mut self,
        raw_name: &'s str,
        input: &'s serde_json::Value,
        metadata: &'s serde_json::Value,
        rule: rules::Rule,
        from_script: bool,
        script_steps: bool,
    ) {
        match rule.mode {
            Mode::Edit => {
                self.has_edit = true;
                if !from_script {
                    let mut any = false;
                    for p in metadata["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str()) {
                        self.add_file(p);
                        any = true;
                    }
                    if !any && let Some(p) = crate::tools::path(input) {
                        self.add_file(p);
                    }
                }
            }
            Mode::Run => {
                self.has_run = true;
                self.runs += 1;
            }
            Mode::Tool => {
                self.has_tool = true;
                let name = rules::current_name(raw_name);
                if name == crate::turns::codemode::CODEMODE_LLM_TOOL {
                    self.model_calls += 1;
                } else if !from_script && let Some((ns, _)) = crate::turns::codemode::split_tool_namespace(name) {
                    if self.seen_namespaces.insert(ns.to_owned()) {
                        self.direct_namespaces.push(ns.to_owned());
                    }
                } else {
                    let title = crate::turns::tool_title(name);
                    if script_steps && title == name {
                        self.unknown_tool = true;
                    } else if self.seen_used.insert(title) {
                        self.used.push(title);
                    }
                }
            }
            Mode::Explore => {
                self.has_explore = true;
            }
        }
        match rule.name {
            "read" => {
                if let Some(p) = crate::tools::path(input) {
                    self.reads.insert(p);
                }
            }
            "glob" | "grep" | "list" | "codemode_search" => self.searches += 1,
            "websearch" => self.web_searches += 1,
            "webfetch" => self.pages += 1,
            "skill" => self.skills += 1,
            _ => {}
        }
    }

    /// Expands an `execute` script's `metadata.toolCalls` directly into `self`
    /// (`stepFacts`, `packages/session-ui/src/timeline/facts.ts:307-350`, `opencode#66650`):
    /// `Bun.write` -> `edit`, `Bun.file` -> `read`, other `Bun` calls count nothing, and
    /// Code Mode's shell has no background. Returns true if at least one nested call was counted.
    fn record_script_calls(&mut self, metadata: &'s serde_json::Value) -> bool {
        static EMPTY: serde_json::Value = serde_json::Value::Null;
        let Some(calls) = metadata["toolCalls"].as_array() else { return false };
        let mut any = false;
        for call in calls {
            let Some(tool) = call["tool"].as_str() else { continue };
            let Some(status) = call["status"].as_str() else { continue };
            if !matches!(status, "running" | "completed" | "error") {
                continue;
            }
            let input = call.get("input").filter(|v| v.is_object()).unwrap_or(&EMPTY);
            let mapped = if tool == "Bun" {
                match input["method"].as_str() {
                    Some("write") => "edit",
                    Some("file") => "read",
                    _ => continue,
                }
            } else {
                tool
            };
            // Code Mode's shell has no background (`facts.ts:343`), so evaluate rules with empty input.
            let rule = rules::rule(mapped, &EMPTY);
            self.record(mapped, input, &EMPTY, rule, true, true);
            any = true;
        }
        any
    }

    fn has_mode(&self, m: Mode) -> bool {
        match m {
            Mode::Edit => self.has_edit,
            Mode::Run => self.has_run,
            Mode::Tool => self.has_tool,
            Mode::Explore => self.has_explore,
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
        let rule = rules::rule(t.name, t.input);
        if rule.layout == Layout::Event {
            continue;
        }
        if script_steps && rule.name == "execute" {
            if counts.record_script_calls(t.metadata) {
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
        counts.record(t.name, t.input, t.metadata, rule, false, script_steps);
    }
    let (buckets, _) = events::summarize_shells(work);
    let launched: Vec<String> = buckets.iter().map(|b| events::launch_count(b.verb, b.count)).collect();
    // The files a script changed count as files where they are placed in the group, after direct
    // edits (`activityFacts`), and name the group as edits do.
    let mut other_script_files = false;
    for st in steps {
        if let &Step::Change { script, file, .. } = st
            && let Some(p) = file["file"].as_str()
        {
            counts.add_file(p);
            if !fallback_scripts.contains(&script) {
                other_script_files = true;
            }
        }
    }
    if !fallback_scripts.is_empty() && !non_fallback_calls && !other_script_files && buckets.is_empty() {
        counts.has_run = true;
        counts.runs += fallback_scripts.len();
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
        add("search", counts.searches, plural!("ui.timeline.activity.searches", counts.searches));
        add("web-search", counts.web_searches, plural!("ui.timeline.activity.webSearches", counts.web_searches));
        add("page", counts.pages, plural!("ui.timeline.activity.pages", counts.pages));
        add("skill", counts.skills, plural!("ui.timeline.activity.skills", counts.skills));
        out
    };
    // Commands are counted, never quoted: a command can be any length.
    let commands: Vec<Clause> = (counts.runs > 0)
        .then(|| Clause { id: "command".to_owned(), count: Some(counts.runs), text: plural!("ui.timeline.activity.commands", counts.runs) })
        .into_iter()
        .collect();
    let mut used: Vec<Clause> = Vec::new();
    if counts.model_calls > 0 {
        used.push(Clause { id: "model-call".to_owned(), count: Some(counts.model_calls), text: plural!("ui.timeline.activity.modelCalls", counts.model_calls) });
    }
    for u in counts.used {
        used.push(Clause { id: format!("tool-{u}"), count: None, text: u.to_owned() });
    }
    if counts.unknown_tool {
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
    let main = main_clauses.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(", ");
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
