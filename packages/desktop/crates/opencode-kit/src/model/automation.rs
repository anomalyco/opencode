//! Scheduled and event-driven automations (`packages/schema/src/automation.ts`,
//! `GET /api/experimental/automation`).

use serde::de::MapAccess;
use serde_json::{Map, Value};

use crate::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientBool, StrictLenientI64,
    StrictLenientStr, StrictLenientString, StrictLenientU64, strict_map,
};

/// Trigger schedule or event subscription (`Automation.Trigger`).
#[derive(Clone, Debug, PartialEq)]
pub enum AutomationTrigger {
    At { at: String, tz: Option<String> },
    Every { every: String, tz: Option<String> },
    Cron { cron: String, tz: Option<String> },
    Event { server: String, event: String, args: Option<Map<String, Value>> },
}

/// Destination of a prompt automation (`Automation.Target`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationTarget {
    Session(String),
    /// A new child of the creating session with `agent` on every run, on `model` when set.
    Subagent { agent: String, model: Option<String> },
}

/// Action executed when an automation fires (`Automation.Action`).
#[derive(Clone, Debug, PartialEq)]
pub enum AutomationAction {
    Prompt { prompt: String, to: AutomationTarget },
    Code { code: String, args: Option<Value> },
    Shell { command: String },
}

/// Lifecycle state (`Automation.Status`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutomationStatus {
    Active,
    Paused,
    Done,
}

impl AutomationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// Outcome of the last run (`Automation.Outcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutomationOutcome {
    Fired,
    Late,
    Skipped,
    Disabled,
    Failed,
    Expired,
}

impl AutomationOutcome {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "fired" => Some(Self::Fired),
            "late" => Some(Self::Late),
            "skipped" => Some(Self::Skipped),
            "disabled" => Some(Self::Disabled),
            "failed" => Some(Self::Failed),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// Creation and last-update timestamps in Unix milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutomationTime {
    pub created: i64,
    pub updated: i64,
}

/// One automation record (`Automation.Info`).
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationInfo {
    pub id: String,
    pub name: String,
    pub project_id: String,
    pub session_id: Option<String>,
    pub directory: String,
    pub trigger: AutomationTrigger,
    pub tz: String,
    pub action: AutomationAction,
    pub expires: Option<i64>,
    pub status: AutomationStatus,
    pub next_due_at: Option<i64>,
    pub run_count: u64,
    pub last_run_at: Option<i64>,
    pub last_outcome: Option<AutomationOutcome>,
    pub last_output: Option<String>,
    /// True while a shell command or code run is in progress on the server (`opencode#68521`).
    pub running: bool,
    pub time: AutomationTime,
}

/// When an automation stops for good, in `Automation.Update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationExpiry {
    /// Keep running until deleted (`expires: false`).
    Never,
    /// An instant with an offset, a wall-clock time in the automation's zone, or "in 8 hours".
    At(String),
}

/// Changes for `PATCH /api/experimental/automation/:id` (`Automation.Update`); `None` keeps a field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutomationUpdate {
    pub name: Option<String>,
    pub trigger: Option<AutomationTrigger>,
    pub action: Option<AutomationAction>,
    pub expires: Option<AutomationExpiry>,
}

impl AutomationUpdate {
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.trigger.is_none() && self.action.is_none() && self.expires.is_none()
    }

    /// The request body: only the fields that change.
    pub fn to_json(&self) -> Value {
        let mut body = Map::new();
        if let Some(name) = &self.name {
            body.insert("name".into(), Value::String(name.clone()));
        }
        if let Some(trigger) = &self.trigger {
            body.insert("trigger".into(), trigger_json(trigger));
        }
        if let Some(action) = &self.action {
            body.insert("action".into(), action_json(action));
        }
        match &self.expires {
            Some(AutomationExpiry::Never) => {
                body.insert("expires".into(), Value::Bool(false));
            }
            Some(AutomationExpiry::At(at)) => {
                body.insert("expires".into(), Value::String(at.clone()));
            }
            None => {}
        }
        Value::Object(body)
    }
}

fn trigger_json(trigger: &AutomationTrigger) -> Value {
    let mut out = Map::new();
    let (kind, field, value, tz) = match trigger {
        AutomationTrigger::At { at, tz } => ("at", "at", at, tz),
        AutomationTrigger::Every { every, tz } => ("every", "every", every, tz),
        AutomationTrigger::Cron { cron, tz } => ("cron", "cron", cron, tz),
        AutomationTrigger::Event { server, event, args } => {
            out.insert("type".into(), Value::String("event".into()));
            out.insert("server".into(), Value::String(server.clone()));
            out.insert("event".into(), Value::String(event.clone()));
            if let Some(args) = args {
                out.insert("args".into(), Value::Object(args.clone()));
            }
            return Value::Object(out);
        }
    };
    out.insert("type".into(), Value::String(kind.into()));
    out.insert(field.into(), Value::String(value.clone()));
    if let Some(tz) = tz {
        out.insert("tz".into(), Value::String(tz.clone()));
    }
    Value::Object(out)
}

fn action_json(action: &AutomationAction) -> Value {
    let mut out = Map::new();
    match action {
        AutomationAction::Prompt { prompt, to } => {
            out.insert("type".into(), Value::String("prompt".into()));
            out.insert("prompt".into(), Value::String(prompt.clone()));
            let mut target = Map::new();
            match to {
                AutomationTarget::Session(id) => {
                    target.insert("session".into(), Value::String(id.clone()));
                }
                AutomationTarget::Subagent { agent, model } => {
                    target.insert("subagent".into(), Value::String(agent.clone()));
                    if let Some(model) = model {
                        target.insert("model".into(), Value::String(model.clone()));
                    }
                }
            }
            out.insert("to".into(), Value::Object(target));
        }
        AutomationAction::Code { code, args } => {
            out.insert("type".into(), Value::String("code".into()));
            out.insert("code".into(), Value::String(code.clone()));
            if let Some(args) = args {
                out.insert("args".into(), args.clone());
            }
        }
        AutomationAction::Shell { command } => {
            out.insert("type".into(), Value::String("shell".into()));
            out.insert("command".into(), Value::String(command.clone()));
        }
    }
    Value::Object(out)
}

/// Parses the JSON array returned by `GET /api/experimental/automation` (`{ data: [...] }` or `[...]`).
pub fn parse_automations(v: &Value) -> Vec<AutomationInfo> {
    let items = v.get("data").and_then(Value::as_array).or_else(|| v.as_array());
    items.map(|arr| arr.iter().filter_map(parse_automation).collect()).unwrap_or_default()
}

/// Parses one `Automation.Info` object (unwrapping `{ data: ... }` when present).
pub fn parse_automation(v: &Value) -> Option<AutomationInfo> {
    let v = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    let id = v.get("id")?.as_str()?.to_owned();
    let name = v.get("name")?.as_str()?.to_owned();
    let project_id = v.get("projectID").and_then(Value::as_str).unwrap_or_default().to_owned();
    let session_id = v.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let directory = v.get("directory").and_then(Value::as_str).unwrap_or_default().to_owned();
    let trigger = parse_trigger(v.get("trigger")?)?;
    let tz = v.get("tz").and_then(Value::as_str).unwrap_or("UTC").to_owned();
    let action = parse_action(v.get("action")?)?;
    let status = v.get("status").and_then(Value::as_str).and_then(AutomationStatus::parse)?;
    let time_obj = v.get("time");
    let time = AutomationTime {
        created: time_obj.and_then(|t| t.get("created")).and_then(Value::as_i64).unwrap_or(0),
        updated: time_obj.and_then(|t| t.get("updated")).and_then(Value::as_i64).unwrap_or(0),
    };
    Some(AutomationInfo {
        id,
        name,
        project_id,
        session_id,
        directory,
        trigger,
        tz,
        action,
        expires: v.get("expires").and_then(Value::as_i64),
        status,
        next_due_at: v.get("nextDueAt").and_then(Value::as_i64),
        run_count: v.get("runCount").and_then(Value::as_u64).unwrap_or(0),
        last_run_at: v.get("lastRunAt").and_then(Value::as_i64),
        last_outcome: v.get("lastOutcome").and_then(Value::as_str).and_then(AutomationOutcome::parse),
        last_output: v.get("lastOutput").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        running: v.get("running").and_then(Value::as_bool).unwrap_or(false),
        time,
    })
}

pub(super) fn parse_trigger(v: &Value) -> Option<AutomationTrigger> {
    let tz = v.get("tz").and_then(Value::as_str).map(str::to_owned);
    match v.get("type")?.as_str()? {
        "at" => Some(AutomationTrigger::At { at: v.get("at")?.as_str()?.to_owned(), tz }),
        "every" => Some(AutomationTrigger::Every { every: v.get("every")?.as_str()?.to_owned(), tz }),
        "cron" => Some(AutomationTrigger::Cron { cron: v.get("cron")?.as_str()?.to_owned(), tz }),
        "event" => Some(AutomationTrigger::Event {
            server: v.get("server")?.as_str()?.to_owned(),
            event: v.get("event")?.as_str()?.to_owned(),
            args: v.get("args").and_then(Value::as_object).filter(|m| !m.is_empty()).cloned(),
        }),
        _ => None,
    }
}

fn parse_action(v: &Value) -> Option<AutomationAction> {
    match v.get("type")?.as_str()? {
        "prompt" => {
            let prompt = v.get("prompt")?.as_str()?.to_owned();
            let to_obj = v.get("to")?;
            let to = if let Some(s) = to_obj.get("session").and_then(Value::as_str) {
                AutomationTarget::Session(s.to_owned())
            } else {
                AutomationTarget::Subagent {
                    agent: to_obj.get("subagent").and_then(Value::as_str)?.to_owned(),
                    model: to_obj.get("model").and_then(Value::as_str).map(str::to_owned),
                }
            };
            Some(AutomationAction::Prompt { prompt, to })
        }
        "code" => Some(AutomationAction::Code {
            code: v.get("code")?.as_str()?.to_owned(),
            args: v.get("args").filter(|a| !a.is_null()).cloned(),
        }),
        "shell" => Some(AutomationAction::Shell {
            command: v.get("command")?.as_str()?.to_owned(),
        }),
        _ => None,
    }
}

impl AutomationInfo {
    /// Streams `GET /api/experimental/automation` JSON bytes (`{ data: [...] }` or `[...]`)
    /// directly into [`AutomationInfo`] entries without building a `serde_json::Value` DOM.
    pub fn parse_list_bytes(bytes: &[u8]) -> Result<Vec<Self>, String> {
        crate::json::from_slice::<DataList<WireAutomation>>(bytes)
            .map(|r| r.0)
            .map_err(|e| e.to_string())
    }
}

struct WireOptMap(Option<Map<String, Value>>);

strict_map!('de, WireOptMap, WireOptMap(None), |map| {
    let mut out = Map::new();
    while let Some(k) = map.next_key::<String>()? {
        out.insert(k, map.next_value::<Value>()?);
    }
    Ok(WireOptMap((!out.is_empty()).then_some(out)))
});

struct WireTrigger(Option<AutomationTrigger>);

strict_map!('de, WireTrigger, WireTrigger(None), |map| {
    let (mut ty, mut tz, mut at, mut every, mut cron, mut server, mut event, mut args) =
        (None, None, None, None, None, None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "tz" => tz = map.next_value::<StrictLenientString>()?.0,
            "at" => at = map.next_value::<StrictLenientString>()?.0,
            "every" => every = map.next_value::<StrictLenientString>()?.0,
            "cron" => cron = map.next_value::<StrictLenientString>()?.0,
            "server" => server = map.next_value::<StrictLenientString>()?.0,
            "event" => event = map.next_value::<StrictLenientString>()?.0,
            "args" => args = map.next_value::<WireOptMap>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let trigger = match ty.as_deref() {
        Some("at") => at.map(|at| AutomationTrigger::At { at, tz }),
        Some("every") => every.map(|every| AutomationTrigger::Every { every, tz }),
        Some("cron") => cron.map(|cron| AutomationTrigger::Cron { cron, tz }),
        Some("event") => server
            .zip(event)
            .map(|(server, event)| AutomationTrigger::Event { server, event, args }),
        _ => None,
    };
    Ok(WireTrigger(trigger))
});

struct WireTarget(Option<AutomationTarget>);

strict_map!('de, WireTarget, WireTarget(None), |map| {
    let (mut session, mut subagent, mut model) = (None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "session" => session = map.next_value::<StrictLenientString>()?.0,
            "subagent" => subagent = map.next_value::<StrictLenientString>()?.0,
            "model" => model = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireTarget(
        session
            .map(AutomationTarget::Session)
            .or_else(|| subagent.map(|agent| AutomationTarget::Subagent { agent, model })),
    ))
});

struct WireAction(Option<AutomationAction>);

strict_map!('de, WireAction, WireAction(None), |map| {
    let (mut ty, mut prompt, mut to, mut code, mut args, mut command) =
        (None, None, None, None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "prompt" => prompt = map.next_value::<StrictLenientString>()?.0,
            "to" => to = map.next_value::<WireTarget>()?.0,
            "code" => code = map.next_value::<StrictLenientString>()?.0,
            "args" => args = map.next_value::<Option<Value>>()?,
            "command" => command = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let action = match ty.as_deref() {
        Some("prompt") => prompt
            .zip(to)
            .map(|(prompt, to)| AutomationAction::Prompt { prompt, to }),
        Some("code") => code.map(|code| AutomationAction::Code { code, args }),
        Some("shell") => command.map(|command| AutomationAction::Shell { command }),
        _ => None,
    };
    Ok(WireAction(action))
});

struct WireAutomationTime(AutomationTime);

strict_map!('de, WireAutomationTime, WireAutomationTime(AutomationTime::default()), |map| {
    let mut time = AutomationTime::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "created" => time.created = map.next_value::<StrictLenientI64>()?.0.unwrap_or(0),
            "updated" => time.updated = map.next_value::<StrictLenientI64>()?.0.unwrap_or(0),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireAutomationTime(time))
});

#[derive(Default)]
struct WireAutomationFields {
    id: Option<String>,
    name: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    directory: Option<String>,
    trigger: Option<AutomationTrigger>,
    tz: Option<String>,
    action: Option<AutomationAction>,
    expires: Option<i64>,
    status: Option<AutomationStatus>,
    next_due_at: Option<i64>,
    run_count: Option<u64>,
    last_run_at: Option<i64>,
    last_outcome: Option<AutomationOutcome>,
    last_output: Option<String>,
    running: bool,
    time: AutomationTime,
}

impl WireAutomationFields {
    fn into_info(self) -> Option<AutomationInfo> {
        Some(AutomationInfo {
            id: self.id?,
            name: self.name?,
            project_id: self.project_id.unwrap_or_default(),
            session_id: self.session_id.filter(|s| !s.is_empty()),
            directory: self.directory.unwrap_or_default(),
            trigger: self.trigger?,
            tz: self.tz.unwrap_or_else(|| "UTC".to_owned()),
            action: self.action?,
            expires: self.expires,
            status: self.status?,
            next_due_at: self.next_due_at,
            run_count: self.run_count.unwrap_or(0),
            last_run_at: self.last_run_at,
            last_outcome: self.last_outcome,
            last_output: self.last_output.filter(|s| !s.is_empty()),
            running: self.running,
            time: self.time,
        })
    }
}

fn fill_automation_field<'de, A: MapAccess<'de>>(
    key: &str,
    map: &mut A,
    out: &mut WireAutomationFields,
) -> Result<(), A::Error> {
    match key {
        "id" => out.id = map.next_value::<StrictLenientString>()?.0,
        "name" => out.name = map.next_value::<StrictLenientString>()?.0,
        "projectID" => out.project_id = map.next_value::<StrictLenientString>()?.0,
        "sessionID" => out.session_id = map.next_value::<StrictLenientString>()?.0,
        "directory" => out.directory = map.next_value::<StrictLenientString>()?.0,
        "trigger" => out.trigger = map.next_value::<WireTrigger>()?.0,
        "tz" => out.tz = map.next_value::<StrictLenientString>()?.0,
        "action" => out.action = map.next_value::<WireAction>()?.0,
        "expires" => out.expires = map.next_value::<StrictLenientI64>()?.0,
        "status" => {
            out.status = map
                .next_value::<StrictLenientStr<'de>>()?
                .0
                .as_deref()
                .and_then(AutomationStatus::parse);
        }
        "nextDueAt" => out.next_due_at = map.next_value::<StrictLenientI64>()?.0,
        "runCount" => out.run_count = map.next_value::<StrictLenientU64>()?.0,
        "lastRunAt" => out.last_run_at = map.next_value::<StrictLenientI64>()?.0,
        "lastOutcome" => {
            out.last_outcome = map
                .next_value::<StrictLenientStr<'de>>()?
                .0
                .as_deref()
                .and_then(AutomationOutcome::parse);
        }
        "lastOutput" => out.last_output = map.next_value::<StrictLenientString>()?.0,
        "running" => out.running = map.next_value::<StrictLenientBool>()?.0 == Some(true),
        "time" => out.time = map.next_value::<WireAutomationTime>()?.0,
        _ => {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(())
}

struct WireAutomationObj(Option<WireAutomationFields>);

strict_map!('de, WireAutomationObj, WireAutomationObj(None), |map| {
    let mut out = WireAutomationFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        fill_automation_field(&k, &mut map, &mut out)?;
    }
    Ok(WireAutomationObj(Some(out)))
});

struct WireAutomation(Option<AutomationInfo>);

impl SeqItem for WireAutomation {
    type Out = AutomationInfo;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireAutomation, WireAutomation(None), |map| {
    let mut data: Option<WireAutomationFields> = None;
    let mut flat = WireAutomationFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "data" {
            data = map.next_value::<WireAutomationObj>()?.0;
        } else {
            fill_automation_field(&k, &mut map, &mut flat)?;
        }
    }
    Ok(WireAutomation(data.unwrap_or(flat).into_info()))
});
