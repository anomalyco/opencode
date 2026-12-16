//! Sidebar context usage and cost for the session family.

use std::cell::RefCell;

use opencode_api::generated::{ModelInfo, SessionMessageCompaction, SessionMessageInfo};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{self, Changed, Placement, Span};
use opencode_plugin::slot;
use opencode_tui_ui::locale::{cache_hit_percent, format_percent};

use super::{hidden, kept, recent};

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.sidebar.context", setup }
}

const ROOT: &str = "context";

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let last: RefCell<Vec<Last>> = RefCell::default();
    let surface = Surface::new("context", Place::Slot(Placement::append(slot::SIDEBAR_CONTENT)), move |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return hidden(ROOT);
        };
        let changed = &cx.input.changed;
        let mut last = last.borrow_mut();
        let fresh = changed.all || last.first().is_none_or(|last| last.session != session);
        // A fresh read keeps the usage it read at the tail, while the transcript is away from it.
        let last = recent(&mut last, |last| last.session == session, || Last::new(session));
        let model = last.update(cx.read, changed, fresh);
        if !fresh && last.shown == Some(model) {
            return kept(ROOT);
        }
        last.shown = Some(model);
        model.map_or_else(|| hidden(ROOT), |model| view(model).with_id(ROOT))
    });
    setup.surface(surface);
    Ok(())
}

/// The context and spend snapshot shared by the sidebar section and the prompt footer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot {
    pub usage: Option<Usage>,
    pub cost: f64,
    /// Descendant spend for a root session, or `0.0` for a child session.
    pub subagent_cost: f64,
}

pub type Model = Option<Snapshot>;

/// What the section last read for its session. It reads the session again only when its info or status changed,
/// the models when its location changed, and the messages when their list changed or a message changed in place from
/// the one the last usage came from on (or toggled earlier cache-token history). Its family also counts the busy
/// subagents, the scripts, and the shells, which it reads again when a location changed.
#[derive(Default)]
pub struct Last {
    session: String,
    location: Option<abi::LocationRef>,
    boundary: Option<String>,
    child: bool,
    own_cost: f64,
    models: Option<std::sync::Arc<[ModelInfo]>>,
    usage: Option<Usage>,
    from: usize,
    after: Vec<(String, u64)>,
    /// Witness ID of an assistant message before `from` carrying cache read/write tokens, if any.
    cached_history: Option<String>,
    cost: f64,
    /// The IDs of the session's family at the last cost read.
    family: Vec<String>,
    /// Subagents that run or own running background jobs.
    pub running: usize,
    pub shells: usize,
    /// Code Mode scripts the session runs in the background.
    pub scripts: usize,
    pub shown: Option<Model>,
}

impl Last {
    pub fn new(session: &str) -> Self {
        Self { session: session.to_owned(), ..Self::default() }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn update(&mut self, read: &dyn abi::Read, changed: &Changed, fresh: bool) -> Model {
        // Status and usage change the session's info every step; only its location and revert boundary change usage.
        let mut moved = fresh;
        if fresh || changed.session(&self.session) {
            let session = read.session(&self.session).map(|session| session.info);
            self.child = session.as_ref().is_some_and(|info| info.parent_id.is_some());
            self.own_cost = session.as_ref().map_or(0.0, |info| info.cost);
            let location = session
                .as_ref()
                .map(|info| abi::LocationRef { directory: info.location.directory.0.clone(), workspace: None });
            let boundary = session.and_then(|info| info.revert).map(|revert| revert.message_id.0);
            moved |= location != self.location || boundary != self.boundary;
            (self.location, self.boundary) = (location, boundary);
        }
        let family = |id: &String| *id == self.session || self.family.contains(id);
        if fresh
            || !changed.locations.is_empty()
            || changed.sessions.iter().any(|id| {
                family(id)
                    || read
                        .session(id)
                        .and_then(|session| session.info.parent_id)
                        .is_some_and(|parent| family(&parent.0))
            })
        {
            let family = read.family(&self.session);
            // A subagent with background jobs running in its tree still has work running (TS `busyCounts`).
            let running = |member: &&abi::Member| {
                member.id != self.session && (member.status == abi::SessionStatus::Running || member.jobs > 0)
            };
            // The direct children that are active, themselves or below, so a chain counts once.
            let parents: std::collections::HashMap<&str, &str> = family
                .members
                .iter()
                .filter_map(|member| Some((member.id.as_str(), member.parent.as_deref()?)))
                .collect();
            let mut direct: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for member in family.members.iter().filter(running) {
                let mut current = member.id.as_str();
                for _ in 0..64 {
                    match parents.get(current) {
                        Some(parent) if *parent == self.session => {
                            direct.insert(current);
                            break;
                        }
                        Some(parent) => current = parent,
                        None => break,
                    }
                }
            }
            self.running = direct.len();
            self.shells = family.shells;
            self.scripts = family.scripts;
            self.family = family.members.into_iter().map(|member| member.id).collect();
            self.cost = family.cost;
        }
        let mut stale = moved || changed.list(&self.session);
        if moved || self.location.as_ref().is_some_and(|location| changed.location(location)) {
            let models = self.location.as_ref().and_then(|location| read.models(Some(location)));
            stale |= match (&models, &self.models) {
                (Some(models), Some(was)) => !std::sync::Arc::ptr_eq(models, was),
                (models, was) => models.is_some() || was.is_some(),
            };
            self.models = models;
        }
        // Re-read only changed messages that can affect usage or earlier cache-support history;
        // streamed text alone does not invalidate the total.
        for (session, id) in &changed.messages {
            if stale {
                break;
            }
            if *session != self.session {
                continue;
            }
            if let Some((_, was)) = self.after.iter().find(|(after, _)| after == id) {
                read.message(&self.session, id, &mut |message| stale = message.map(mark) != Some(*was));
            } else if self.cached_history.is_none() {
                read.message(&self.session, id, &mut |message| stale = message.is_some_and(has_cache_tokens));
            } else if self.cached_history.as_deref() == Some(id.as_str()) {
                read.message(&self.session, id, &mut |message| stale = !message.is_some_and(has_cache_tokens));
            }
        }
        // Away from the tail, the loaded messages are older history: the usage read at the tail stands.
        if stale && read.at_tail(&self.session) {
            (self.usage, self.from) = match self.location {
                Some(_) => {
                    let mut found = (None, 0);
                    read.messages(&self.session, &mut |messages| {
                        found = usage(messages, self.models.as_deref(), self.boundary.as_deref());
                        let after = messages.get(found.1..).unwrap_or_default();
                        self.after = after.iter().map(|message| (message.id().to_owned(), mark(message))).collect();
                        self.cached_history = messages
                            .get(..found.1)
                            .unwrap_or_default()
                            .iter()
                            .find(|message| has_cache_tokens(message))
                            .map(|message| message.id().to_owned());
                    });
                    found
                }
                None => {
                    self.after.clear();
                    self.cached_history = None;
                    (None, 0)
                }
            };
        }
        let cost = if self.cost.is_finite() { self.cost } else { 0.0 };
        let subagent_cost = if self.location.is_none() || self.child || !self.own_cost.is_finite() {
            0.0
        } else {
            (cost - self.own_cost).max(0.0)
        };
        (self.usage.is_some() || cost > 0.0).then_some(Snapshot { usage: self.usage, cost, subagent_cost })
    }
}

fn view(model: Snapshot) -> Node {
    let muted = |text: String| Node::text([Span::new(text).fg("text.muted")]);
    let mut children = vec![Node::text([Span::new("Context").fg("text.base").bold()])];
    if let Some(usage) = model.usage {
        children.push(muted(format!("{} tokens", grouped(usage.tokens))));
        if let Some(percent) = usage.percent {
            children.push(muted(format!("{percent}% used")));
        }
        if let Some(line) = cache_line(usage) {
            children.push(muted(line));
        }
    }
    if model.cost.is_finite() && model.cost > 0.0 {
        children.push(muted(format!("{} spent", money(model.cost))));
        if model.subagent_cost.is_finite() && model.subagent_cost > 0.0 {
            children.push(muted(format!("{} subagents", money(model.subagent_cost))));
        }
    }
    Node::column(children)
}

/// The sidebar and tooltip cache line for `usage`, when the session or model supports prompt caching.
pub(crate) fn cache_line(usage: Usage) -> Option<String> {
    let hit = usage.cache_hit_percent?;
    Some(if usage.cold_start {
        "cold start · 0% cached".to_owned()
    } else {
        format!("{} cached", format_percent(hit))
    })
}

/// The context use of the last reply with tokens (`contextUsage`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub tokens: f64,
    pub percent: Option<i64>,
    /// The model's context window, when the models are read.
    pub window: Option<i64>,
    /// Prompt cache hit percentage (`SessionTurn.cacheHitPercent`), when caching is supported.
    pub cache_hit_percent: Option<f64>,
    /// True when caching is supported and the step had prompt tokens with no cache read.
    pub cold_start: bool,
}

/// `contextUsage`: the last assistant message with tokens after the last completed compaction and before
/// `boundary`, and the index of the first message a change in place could change it from.
pub fn usage(
    messages: &[SessionMessageInfo],
    models: Option<&[ModelInfo]>,
    boundary: Option<&str>,
) -> (Option<Usage>, usize) {
    let end = match boundary.filter(|boundary| !boundary.is_empty()) {
        Some(boundary) => match messages.iter().position(|message| message.id() == boundary) {
            Some(end) => end,
            None => return (None, 0),
        },
        None => messages.len(),
    };
    let start = messages[..end]
        .iter()
        .rposition(|message| matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_))))
        .map_or(0, |index| index + 1);
    let found = messages[start..end].iter().enumerate().rev().find_map(|(index, message)| match message {
        SessionMessageInfo::Assistant(message) => Some((start + index, &message.model, message.tokens.as_ref()?)),
        _ => None,
    });
    let Some((index, model, tokens)) = found else { return (None, start) };
    let total = tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write;
    if !total.is_finite() || total <= 0.0 {
        return (None, index);
    }
    let model =
        models.unwrap_or_default().iter().find(|item| item.provider_id == model.provider_id && item.id == model.id);
    let context = model.map(|model| model.limit.context).filter(|context| *context > 0);
    let percent = context.and_then(|context| {
        let ratio = total / context as f64 * 100.0;
        ratio.is_finite().then(|| ratio.round() as i64)
    });
    let has_cache_support = tokens.cache.read > 0.0
        || tokens.cache.write > 0.0
        || messages.iter().any(has_cache_tokens)
        || model.is_some_and(|model| model.cost.iter().any(|tier| tier.cache.read > 0.0 || tier.cache.write > 0.0));
    let cache_hit =
        has_cache_support.then(|| cache_hit_percent(tokens.input, tokens.cache.read, tokens.cache.write)).flatten();
    let cold_start = has_cache_support && cache_hit.is_some() && tokens.cache.read <= 0.0;
    (Some(Usage { tokens: total, percent, window: context, cache_hit_percent: cache_hit, cold_start }), index)
}

fn has_cache_tokens(message: &SessionMessageInfo) -> bool {
    matches!(
        message,
        SessionMessageInfo::Assistant(assistant)
            if assistant.tokens.as_ref().is_some_and(|tokens| tokens.cache.read > 0.0 || tokens.cache.write > 0.0)
    )
}

fn mark(message: &SessionMessageInfo) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match message {
        SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_)) => 1.hash(&mut hasher),
        SessionMessageInfo::Assistant(message) => {
            2.hash(&mut hasher);
            (&message.model.provider_id, &message.model.id).hash(&mut hasher);
            if let Some(tokens) = &message.tokens {
                let counts = [tokens.input, tokens.output, tokens.reasoning, tokens.cache.read, tokens.cache.write];
                counts.map(f64::to_bits).hash(&mut hasher);
            }
        }
        _ => 0.hash(&mut hasher),
    }
    hasher.finish()
}

pub fn money(value: f64) -> String {
    let cents = (value.abs() * 100.0).round() as u64;
    let sign = if value < 0.0 { "-" } else { "" };
    format!("{sign}${}.{:02}", grouped((cents / 100) as f64), cents % 100)
}

pub fn grouped(value: f64) -> String {
    let digits = format!("{}", value.round() as i64);
    let (sign, digits) = digits.split_at(usize::from(digits.starts_with('-')));
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    format!("{sign}{out}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn formats_like_intl() {
        assert_eq!(money(0.0), "$0.00");
        assert_eq!(money(1234.567), "$1,234.57");
        assert_eq!(money(0.005), "$0.01");
        assert_eq!(grouped(999.0), "999");
        assert_eq!(grouped(12345.0), "12,345");
        assert_eq!(grouped(1234567.0), "1,234,567");
    }

    struct Store {
        families: Cell<usize>,
    }

    impl abi::Read for Store {
        fn theme_mode(&self) -> abi::ThemeMode {
            abi::ThemeMode::Dark
        }

        fn color(&self, _token: &str) -> Option<abi::Rgba> {
            None
        }

        fn session(&self, id: &str) -> Option<abi::Session> {
            let parent = match id {
                "ses_a" => None,
                "ses_b" => Some("ses_a"),
                "ses_new" => Some("ses_b"),
                _ => None,
            };
            let info = serde_json::from_value(serde_json::json!({
                "id": id, "parentID": parent, "title": id, "projectID": "project", "cost": 0,
                "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "time": { "created": 1, "updated": 1 }, "location": { "directory": "/project" },
            }))
            .unwrap();
            Some(abi::Session { info, status: abi::SessionStatus::Idle })
        }

        fn family(&self, _id: &str) -> abi::Family {
            self.families.set(self.families.get() + 1);
            let member = |id: &str| abi::Member {
                id: id.to_owned(),
                parent: None,
                status: abi::SessionStatus::Idle,
                updated: 1.0,
                jobs: 0,
            };
            abi::Family { members: vec![member("ses_a"), member("ses_b")], cost: 1.0, shells: 0, scripts: 0 }
        }
    }

    #[test]
    fn the_cost_skips_sessions_outside_the_family() {
        let store = Store { families: Cell::new(0) };
        let mut last = Last::new("ses_a");
        last.update(&store, &Changed::everything(), true);
        assert_eq!(store.families.get(), 1);
        let changed = |id: &str| Changed { sessions: vec![id.to_owned()], ..Changed::default() };
        last.update(&store, &changed("ses_other"), false);
        assert_eq!(store.families.get(), 1);
        last.update(&store, &changed("ses_b"), false);
        assert_eq!(store.families.get(), 2);
        last.update(&store, &changed("ses_new"), false);
        assert_eq!(store.families.get(), 3);
    }

    #[test]
    fn context_usage_tracks_cache_support_cold_start_and_subagent_cost() {
        let assistant = |id: &str, input: f64, read: f64, write: f64| -> SessionMessageInfo {
            serde_json::from_value(serde_json::json!({
                "id": id, "type": "assistant", "agent": "build",
                "model": { "providerID": "opencode", "id": "m" },
                "content": [], "time": { "created": 1 },
                "tokens": { "input": input, "output": 50, "reasoning": 0, "cache": { "read": read, "write": write } },
            }))
            .unwrap()
        };
        let model: ModelInfo = serde_json::from_value(serde_json::json!({
            "id": "m", "modelID": "m", "providerID": "opencode", "name": "M",
            "capabilities": { "tools": false, "input": ["text"], "output": ["text"] },
            "variants": [], "time": { "released": 0 }, "status": "active", "enabled": true,
            "cost": [{ "input": 0.12, "output": 0.48, "cache": { "read": 0.0024, "write": 0 } }],
            "limit": { "context": 128_000, "output": 4096 },
        }))
        .unwrap();

        // Non-caching provider: neither cold start nor cached line.
        let no_cache = usage(&[assistant("m1", 5000.0, 0.0, 0.0)], Some(&[]), None).0.unwrap();
        assert_eq!((no_cache.cache_hit_percent, no_cache.cold_start, cache_line(no_cache)), (None, false, None));

        // Caching model on cold start (and cache.write > 0 without cache pricing).
        let cold = usage(&[assistant("m1", 5000.0, 0.0, 0.0)], Some(&[model]), None).0.unwrap();
        assert_eq!(cache_line(cold).as_deref(), Some("cold start · 0% cached"));
        assert!(cold.cold_start);
        let write_only = usage(&[assistant("m1", 0.0, 0.0, 5000.0)], Some(&[]), None).0.unwrap();
        assert_eq!(cache_line(write_only).as_deref(), Some("cold start · 0% cached"));

        // Warm hit at 99.9%, and tiny positive read rounding to 0% is not a cold start.
        let warm = usage(&[assistant("m1", 100.0, 99_900.0, 0.0)], Some(&[]), None).0.unwrap();
        assert_eq!((warm.cache_hit_percent, warm.cold_start), (Some(99.9), false));
        assert_eq!(cache_line(warm).as_deref(), Some("99.9% cached"));
        let tiny = usage(&[assistant("m1", 1000.0, 1.0, 0.0)], Some(&[]), None).0.unwrap();
        assert_eq!((tiny.cache_hit_percent, tiny.cold_start), (Some(0.0), false));
        assert_eq!(cache_line(tiny).as_deref(), Some("0% cached"));

        // Earlier message in the session enables cache support even after a completed compaction.
        let compaction: SessionMessageInfo = serde_json::from_value(serde_json::json!({
            "id": "m_cmp", "type": "compaction", "status": "completed", "reason": "manual", "summary": "s", "time": { "created": 2 },
        }))
        .unwrap();
        let after =
            usage(&[assistant("m1", 100.0, 900.0, 0.0), compaction, assistant("m2", 500.0, 0.0, 0.0)], None, None)
                .0
                .unwrap();
        assert_eq!(cache_line(after).as_deref(), Some("cold start · 0% cached"));

        // Root vs child subagent cost in Last::update, plus witness invalidation before `from`.
        struct Mutable {
            parent: Option<&'static str>,
            own_cost: f64,
            family_cost: f64,
            messages: Vec<SessionMessageInfo>,
        }
        impl abi::Read for Mutable {
            fn theme_mode(&self) -> abi::ThemeMode {
                abi::ThemeMode::Dark
            }
            fn color(&self, _: &str) -> Option<abi::Rgba> {
                None
            }
            fn session(&self, id: &str) -> Option<abi::Session> {
                let info = serde_json::from_value(serde_json::json!({
                    "id": id, "parentID": self.parent, "title": id, "projectID": "project", "cost": self.own_cost,
                    "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                    "time": { "created": 1, "updated": 1 }, "location": { "directory": "/project" },
                }))
                .unwrap();
                Some(abi::Session { info, status: abi::SessionStatus::Idle })
            }
            fn family(&self, id: &str) -> abi::Family {
                abi::Family {
                    members: vec![abi::Member {
                        id: id.to_owned(),
                        parent: self.parent.map(str::to_owned),
                        status: abi::SessionStatus::Idle,
                        updated: 1.0,
                        jobs: 0,
                    }],
                    cost: self.family_cost,
                    shells: 0,
                    scripts: 0,
                }
            }
            fn messages(&self, _: &str, visit: &mut dyn FnMut(&[SessionMessageInfo])) {
                visit(&self.messages);
            }
            fn message(&self, _: &str, id: &str, visit: &mut dyn FnMut(Option<&SessionMessageInfo>)) {
                visit(self.messages.iter().find(|message| message.id() == id));
            }
            fn at_tail(&self, _: &str) -> bool {
                true
            }
        }
        let mut store = Mutable {
            parent: None,
            own_cost: 0.12,
            family_cost: 0.57,
            messages: vec![assistant("m1", 500.0, 0.0, 0.0), assistant("m2", 500.0, 0.0, 0.0)],
        };
        let mut last = Last::new("ses_a");
        let snap = last.update(&store, &Changed::everything(), true).unwrap();
        assert!((snap.cost - 0.57).abs() < 1e-12 && (snap.subagent_cost - 0.45).abs() < 1e-12);
        assert_eq!(snap.usage.unwrap().cache_hit_percent, None);

        // Mutating m1 (before `from`) to add cache tokens invalidates cached_history.
        store.messages[0] = assistant("m1", 100.0, 400.0, 0.0);
        let msg_changed = Changed { messages: vec![("ses_a".into(), "m1".into())], ..Changed::default() };
        let snap = last.update(&store, &msg_changed, false).unwrap();
        assert_eq!(snap.usage.and_then(cache_line).as_deref(), Some("cold start · 0% cached"));

        // Removing cache tokens from the witness m1 drops cache support again.
        store.messages[0] = assistant("m1", 500.0, 0.0, 0.0);
        let snap = last.update(&store, &msg_changed, false).unwrap();
        assert_eq!(snap.usage.unwrap().cache_hit_percent, None);

        // Empty revert boundary is treated as absent, matching TS truthiness.
        assert!(usage(&store.messages, None, Some("")).0.is_some());

        // Multiple pre-`from` cache witnesses: removing cache tokens from the first hands off to the second.
        store.messages = vec![
            assistant("m0", 100.0, 400.0, 0.0),
            assistant("m1", 100.0, 400.0, 0.0),
            assistant("m2", 500.0, 0.0, 0.0),
        ];
        let snap = last.update(&store, &Changed::everything(), true).unwrap();
        assert_eq!(snap.usage.and_then(cache_line).as_deref(), Some("cold start · 0% cached"));
        store.messages[0] = assistant("m0", 500.0, 0.0, 0.0);
        let m0_changed = Changed { messages: vec![("ses_a".into(), "m0".into())], ..Changed::default() };
        let snap = last.update(&store, &m0_changed, false).unwrap();
        assert_eq!(snap.usage.and_then(cache_line).as_deref(), Some("cold start · 0% cached"));
        store.messages[1] = assistant("m1", 500.0, 0.0, 0.0);
        let snap = last.update(&store, &msg_changed, false).unwrap();
        assert_eq!(snap.usage.unwrap().cache_hit_percent, None);

        // Cost updates after the initial read recompute subagent_cost and clamp negative differences to 0.
        store.own_cost = 0.50;
        store.family_cost = 1.25;
        let ses_changed = Changed { sessions: vec!["ses_a".into()], ..Changed::default() };
        let snap = last.update(&store, &ses_changed, false).unwrap();
        assert!((snap.cost - 1.25).abs() < 1e-12 && (snap.subagent_cost - 0.75).abs() < 1e-12);
        store.own_cost = 2.00;
        let snap = last.update(&store, &ses_changed, false).unwrap();
        assert_eq!(snap.subagent_cost, 0.0);

        // Child session never reports subagent_cost.
        store.parent = Some("ses_root");
        store.own_cost = 0.12;
        store.family_cost = 0.57;
        let mut child_last = Last::new("ses_child");
        let child_snap = child_last.update(&store, &Changed::everything(), true).unwrap();
        assert_eq!(child_snap.subagent_cost, 0.0);
    }
}
