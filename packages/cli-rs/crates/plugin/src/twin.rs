//! Fixture-backed trace harness: runs a script plugin through scripted host steps against a recording
//! `abi::Read` + `abi::Host` and compares its manifest, returned values, reads, effects and requests against the
//! frozen trace fixture (modulo object key order and an explicit, reasoned allow-list).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use opencode_plugin_abi::{self as abi, interact, v2};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InfoSpec {
    version: String,
    size: (u16, u16),
    location: abi::LocationRef,
    failed_plugins: usize,
    locale: Option<String>,
}

impl From<&InfoSpec> for abi::Info {
    fn from(spec: &InfoSpec) -> Self {
        Self {
            version: spec.version.clone(),
            size: spec.size,
            location: spec.location.clone(),
            failed_plugins: spec.failed_plugins,
            locale: spec.locale.clone(),
        }
    }
}

/// Answers the recording host hands back for each read.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Answers {
    theme_mode: Option<v2::Mode>,
    colors: HashMap<String, abi::Rgba>,
    storage: HashMap<String, Value>,
    sessions: HashMap<String, abi::Session>,
    session_list: Vec<abi::Session>,
    families: HashMap<String, abi::Family>,
    messages: HashMap<String, Vec<abi::types::SessionMessageInfo>>,
    pending: HashMap<String, Vec<abi::types::SessionInboxInfo>>,
    models: Option<Vec<abi::types::ModelInfo>>,
    providers: Option<Vec<abi::types::ProviderInfo>>,
    limits: Option<abi::types::UsageLimitsInfo>,
    model: Option<abi::types::ModelRef>,
    info: InfoSpec,
    route: abi::Route,
    interactive: bool,
    shortcuts: HashMap<String, String>,
    dialogs_open: HashSet<String>,
    keymap_pending: Vec<abi::KeymapPending>,
    tabs_enabled: bool,
    tabs: Vec<abi::Tab>,
    composer: Option<abi::Composer>,
    variants: Vec<String>,
    themes: Vec<String>,
    theme: Option<String>,
    selection: Option<String>,
    mode: Option<String>,
    settings: HashMap<String, Value>,
    utc_offset: i32,
}

struct RecordingHost {
    answers: Answers,
    storage: RefCell<HashMap<String, Value>>,
    log: RefCell<Vec<Value>>,
    next_id: Cell<u64>,
    owner: Cell<u64>,
    forced_owner: Cell<Option<u64>>,
}

impl RecordingHost {
    fn new(mut answers: Answers) -> Self {
        let storage = RefCell::new(std::mem::take(&mut answers.storage));
        Self {
            answers,
            storage,
            log: RefCell::default(),
            next_id: Cell::new(1),
            owner: Cell::new(0),
            forced_owner: Cell::new(None),
        }
    }

    fn record(&self, entry: Value) {
        self.log.borrow_mut().push(entry);
    }

    fn drain(&self) -> Vec<Value> {
        std::mem::take(&mut *self.log.borrow_mut())
    }

    fn next_request(&self) -> abi::RequestId {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        abi::RequestId(id)
    }
}

impl abi::Read for RecordingHost {
    fn theme_mode(&self) -> abi::ThemeMode {
        self.record(json!({ "read": "themeMode" }));
        match self.answers.theme_mode {
            Some(v2::Mode::Light) => abi::ThemeMode::Light,
            _ => abi::ThemeMode::Dark,
        }
    }

    fn color(&self, token: &str) -> Option<abi::Rgba> {
        self.record(json!({ "read": "color", "token": token }));
        self.answers.colors.get(token).copied()
    }

    fn storage_get(&self, key: &str) -> Option<Value> {
        self.record(json!({ "read": "storageGet", "key": key }));
        self.storage.borrow().get(key).cloned()
    }

    fn session(&self, id: &str) -> Option<abi::Session> {
        self.record(json!({ "read": "session", "id": id }));
        self.answers.sessions.get(id).cloned()
    }

    fn sessions(&self) -> Vec<abi::Session> {
        self.record(json!({ "read": "sessions" }));
        self.answers.session_list.clone()
    }

    fn family(&self, id: &str) -> abi::Family {
        self.record(json!({ "read": "family", "id": id }));
        self.answers.families.get(id).cloned().unwrap_or_default()
    }

    fn messages(&self, id: &str, f: &mut dyn FnMut(&[abi::types::SessionMessageInfo])) {
        self.record(json!({ "read": "messages", "id": id }));
        match self.answers.messages.get(id) {
            Some(list) => f(list),
            None => f(&[]),
        }
    }

    fn pending(&self, id: &str) -> Vec<abi::types::SessionInboxInfo> {
        self.record(json!({ "read": "pending", "id": id }));
        self.answers.pending.get(id).cloned().unwrap_or_default()
    }

    fn models(&self, location: Option<&abi::LocationRef>) -> Option<Arc<[abi::types::ModelInfo]>> {
        self.record(json!({ "read": "models", "location": location }));
        self.answers.models.as_deref().map(Arc::from)
    }

    fn providers(&self, location: Option<&abi::LocationRef>) -> Option<Arc<[abi::types::ProviderInfo]>> {
        self.record(json!({ "read": "providers", "location": location }));
        self.answers.providers.as_deref().map(Arc::from)
    }

    fn limits(&self) -> Option<abi::types::UsageLimitsInfo> {
        self.record(json!({ "read": "limits" }));
        self.answers.limits.clone()
    }

    fn model(&self) -> Option<abi::types::ModelRef> {
        self.record(json!({ "read": "model" }));
        self.answers.model.clone()
    }

    fn info(&self) -> abi::Info {
        self.record(json!({ "read": "info" }));
        abi::Info::from(&self.answers.info)
    }

    fn route(&self) -> abi::Route {
        self.record(json!({ "read": "route" }));
        self.answers.route.clone()
    }

    fn interactive(&self) -> bool {
        self.record(json!({ "read": "interactive" }));
        self.answers.interactive
    }

    fn shortcut(&self, name: &str) -> Option<String> {
        self.record(json!({ "read": "shortcut", "name": name }));
        self.answers.shortcuts.get(name).cloned()
    }

    fn dialog_open(&self, key: &str) -> bool {
        self.record(json!({ "read": "dialogOpen", "key": key }));
        self.answers.dialogs_open.contains(key)
    }

    fn keymap_pending(&self) -> Vec<abi::KeymapPending> {
        self.record(json!({ "read": "keymapPending" }));
        self.answers.keymap_pending.clone()
    }

    fn tabs_enabled(&self) -> bool {
        self.record(json!({ "read": "tabsEnabled" }));
        self.answers.tabs_enabled
    }

    fn tabs(&self) -> Vec<abi::Tab> {
        self.record(json!({ "read": "tabs" }));
        self.answers.tabs.clone()
    }

    fn composer(&self) -> Option<abi::Composer> {
        self.record(json!({ "read": "composer" }));
        self.answers.composer.clone()
    }

    fn variants(&self) -> Vec<String> {
        self.record(json!({ "read": "variants" }));
        self.answers.variants.clone()
    }

    fn theme(&self) -> Option<String> {
        self.record(json!({ "read": "theme" }));
        self.answers.theme.clone()
    }

    fn themes(&self) -> Vec<String> {
        self.record(json!({ "read": "themes" }));
        self.answers.themes.clone()
    }

    fn selection(&self) -> Option<String> {
        self.record(json!({ "read": "selection" }));
        self.answers.selection.clone()
    }

    fn mode(&self) -> Option<String> {
        self.record(json!({ "read": "mode" }));
        self.answers.mode.clone()
    }

    fn setting(&self, name: &str) -> Option<Value> {
        self.record(json!({ "read": "setting", "name": name }));
        self.answers.settings.get(name).cloned()
    }

    fn utc_offset(&self, at: i64) -> i32 {
        self.record(json!({ "read": "utcOffset", "at": at }));
        self.answers.utc_offset
    }
}

impl abi::Host for RecordingHost {
    fn storage_set(&self, key: &str, value: Value) {
        self.record(json!({ "effect": "storageSet", "key": key, "value": value }));
        self.storage.borrow_mut().insert(key.to_owned(), value);
    }

    fn storage_merge(&self, key: &str, fields: serde_json::Map<String, Value>) {
        self.record(json!({ "effect": "storageMerge", "key": key, "fields": fields }));
        let mut storage = self.storage.borrow_mut();
        let entry = storage.entry(key.to_owned()).or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(serde_json::Map::new());
        }
        if let Some(obj) = entry.as_object_mut() {
            for (k, v) in fields {
                obj.insert(k, v);
            }
        }
    }

    fn dispatch(&self, name: &str, input: Option<&str>) {
        self.record(json!({ "effect": "dispatch", "name": name, "input": input }));
    }

    fn set_enabled(&self, name: &str, enabled: bool) {
        self.record(json!({ "effect": "setEnabled", "name": name, "enabled": enabled }));
    }

    fn toast(&self, toast: abi::Toast) {
        self.record(json!({ "effect": "toast", "toast": toast }));
    }

    fn attention(&self, attention: abi::Attention) {
        self.record(json!({ "effect": "attention", "attention": attention }));
    }

    fn open_route(&self, name: &str) {
        self.record(json!({ "effect": "openRoute", "name": name }));
    }

    fn navigate(&self, route: abi::Route) {
        self.record(json!({ "effect": "navigate", "route": route }));
    }

    fn try_fetch(&self, fetch: abi::Fetch) -> Result<abi::RequestId, String> {
        let id = self.next_request();
        self.record(json!({ "request": "fetch", "id": id.0, "fetch": fetch }));
        Ok(id)
    }

    fn try_foreground(&self, program: abi::Foreground) -> Result<abi::RequestId, String> {
        let id = self.next_request();
        self.record(json!({ "request": "foreground", "id": id.0, "foreground": program }));
        Ok(id)
    }

    fn try_timer(&self, delay: Duration) -> Result<abi::RequestId, String> {
        let id = self.next_request();
        self.record(json!({ "request": "timer", "id": id.0, "ms": delay.as_secs_f64() * 1000.0 }));
        Ok(id)
    }

    fn owner(&self) -> u64 {
        self.forced_owner.get().unwrap_or_else(|| self.owner.get())
    }

    fn set_owner(&self, owner: Option<u64>) {
        self.forced_owner.set(owner);
    }

    fn dialog(&self, dialog: abi::Dialog) {
        self.record(json!({ "effect": "dialog", "dialog": dialog }));
    }

    fn copy(&self, text: &str, then: Option<abi::Action>) {
        self.record(json!({ "effect": "copy", "text": text, "then": then }));
    }

    fn edit_composer(&self, edit: abi::ComposerEdit) {
        self.record(json!({ "effect": "editComposer", "edit": edit }));
    }

    fn set_title(&self, title: &str) {
        self.record(json!({ "effect": "setTitle", "title": title }));
    }

    fn set_variant(&self, variant: Option<&str>) -> bool {
        self.record(json!({ "effect": "setVariant", "variant": variant }));
        true
    }

    fn set_model(&self, provider: &str, model: &str) {
        self.record(json!({ "effect": "setModel", "provider": provider, "model": model }));
    }

    fn edit_tab(&self, edit: abi::TabEdit) -> bool {
        self.record(json!({ "effect": "editTab", "edit": edit }));
        true
    }

    fn clear_selection(&self) {
        self.record(json!({ "effect": "clearSelection" }));
    }

    fn set_theme(&self, name: &str) -> bool {
        self.record(json!({ "effect": "setTheme", "name": name }));
        true
    }

    fn set_setting(&self, name: &str, value: Value) {
        self.record(json!({ "effect": "setSetting", "name": name, "value": value }));
    }

    fn scroll(&self, target: v2::Target, verb: v2::Scroll) {
        self.record(json!({ "effect": "scroll", "target": target, "verb": verb }));
    }

    fn open_panel(&self, open: interact::OpenPanel) {
        self.record(json!({ "effect": "openPanel", "open": open }));
    }

    fn close_panel(&self, surface: &str) {
        self.record(json!({ "effect": "closePanel", "surface": surface }));
    }

    fn overlay(&self, overlay: interact::Overlay) {
        self.record(json!({ "effect": "overlay", "overlay": overlay }));
    }

    fn close_overlay(&self, surface: &str) {
        self.record(json!({ "effect": "closeOverlay", "surface": surface }));
    }

    fn focus(&self, id: &str) {
        self.record(json!({ "effect": "focus", "id": id }));
    }

    fn blur(&self) {
        self.record(json!({ "effect": "blur" }));
    }

    fn set_mode(&self, mode: Option<&str>) {
        self.record(json!({ "effect": "setMode", "mode": mode }));
    }

    fn release_keys(&self) {
        self.record(json!({ "effect": "releaseKeys" }));
    }
}

/// One step in a twin script.
enum Step {
    RenderSlot { path: String, input: abi::SlotInput, changed: abi::Changed },
    RenderRoute { name: String, changed: abi::Changed },
    RenderCodeBlock { language: String, fence: abi::Fence },
    Command { name: String, input: Option<String> },
    Mount { path: String, input: abi::SlotInput, mounted: bool },
    RouteMount { name: String, mounted: bool },
    Event(Box<abi::types::V2Event>),
    Reply { id: u64, result: Result<Value, String> },
    Cancel { id: u64 },
    DialogAnswer { slot: usize, input: Option<String> },
    DialogClose { number: u64 },
    Timer { id: u64 },
    ViewSurface { name: String, input: v2::SurfaceInput },
    Key { surface: Option<String>, event: interact::Event },
}

/// What running a plugin through a script produced: its manifest, setup log, and each step's return + log as JSON.
#[derive(Clone, Debug)]
struct Trace {
    id: String,
    manifest: Value,
    setup: Vec<Value>,
    steps: Vec<Value>,
}

impl Trace {
    fn to_json(&self) -> Value {
        json!({
            "manifest": self.manifest,
            "setup": self.setup,
            "steps": self.steps,
        })
    }

    /// Replaces the plugin's own ID prefix on internal task commands and `manifest.id` when twins carry distinct
    /// example IDs (such as `example.script-hello`).
    fn normalized(&self) -> Value {
        replace_id(self.to_json(), &self.id, "<plugin>")
    }
}

fn replace_id(value: Value, id: &str, with: &str) -> Value {
    match value {
        Value::String(s) => Value::String(s.replace(id, with)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| replace_id(v, id, with)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, replace_id(v, id, with))).collect()),
        other => other,
    }
}

/// Runs `setup` against a recording host backed by `answers`, then executes each step in `steps` in order.
fn run<K>(
    id: &str,
    answers: Answers,
    setup: impl FnOnce(&mut abi::Setup<'_>) -> Result<K, String>,
    steps: &[Step],
) -> Result<Trace, String> {
    let host = RecordingHost::new(answers);
    let mut registered = abi::Registered::new(id, None);
    let _keep = setup(&mut registered.setup_with(&host))?;
    let setup_log = host.drain();
    let manifest = serde_json::to_value(registered.manifest()).map_err(|e| e.to_string())?;
    let mut memos: HashMap<String, v2::Memo> = HashMap::new();
    let mut step_traces = Vec::with_capacity(steps.len());

    for step in steps {
        let (label, returned) = match step {
            Step::RenderSlot { path, input, changed } => {
                let mut results = Vec::new();
                for (_, claim, render) in registered.renders() {
                    if claim.path == *path {
                        results.push(serde_json::to_value(render(&host, input, changed)).unwrap());
                    }
                }
                (format!("render_slot:{path}"), Value::Array(results))
            }
            Step::RenderRoute { name, changed } => {
                let mut results = Vec::new();
                for (route, render) in registered.routes() {
                    if route == name {
                        results.push(serde_json::to_value(render(&host, changed)).unwrap());
                    }
                }
                (format!("render_route:{name}"), Value::Array(results))
            }
            Step::RenderCodeBlock { language, fence } => {
                let mut results = Vec::new();
                for (lang, render) in registered.fences() {
                    if lang == language {
                        results.push(serde_json::to_value(render(&host, fence)).unwrap());
                    }
                }
                (format!("render_code_block:{language}"), Value::Array(results))
            }
            Step::Command { name, input } => {
                let (_, cmd) = registered
                    .commands()
                    .find(|(spec, _)| spec.name == *name)
                    .ok_or_else(|| format!("{id}: no command {name}"))?;
                let handled = cmd(&host, input.as_deref());
                (format!("command:{name}"), serde_json::to_value(handled).unwrap())
            }
            Step::Mount { path, input, mounted } => {
                for (index, run) in registered.mounts() {
                    if registered.manifest().slots.get(*index).is_some_and(|c| c.path == *path) {
                        run(&host, input, *mounted);
                    }
                }
                (format!("mount:{path}:{mounted}"), Value::Null)
            }
            Step::RouteMount { name, mounted } => {
                for (route, run) in registered.route_mounts() {
                    if route == name {
                        run(&host, *mounted);
                    }
                }
                (format!("route_mount:{name}:{mounted}"), Value::Null)
            }
            Step::Event(event) => {
                for (_, run) in registered.events() {
                    run(&host, event);
                }
                ("event".to_owned(), Value::Null)
            }
            Step::Reply { id: req, result } => {
                for run in registered.replies() {
                    run(&host, abi::RequestId(*req), result.clone());
                }
                (format!("reply:{req}"), Value::Null)
            }
            Step::Cancel { id: req } => {
                for run in registered.cancelled() {
                    run(&host, abi::RequestId(*req));
                }
                (format!("cancel:{req}"), Value::Null)
            }
            Step::DialogAnswer { slot, input } => {
                let name = format!("{id}.task.answer.{slot}");
                let (_, cmd) = registered
                    .commands()
                    .find(|(spec, _)| spec.name == name)
                    .ok_or_else(|| format!("{id}: no command {name}"))?;
                let handled = cmd(&host, input.as_deref());
                (format!("dialog_answer:{slot}"), serde_json::to_value(handled).unwrap())
            }
            Step::DialogClose { number } => {
                let name = format!("{id}.task.closed");
                let (_, cmd) = registered
                    .commands()
                    .find(|(spec, _)| spec.name == name)
                    .ok_or_else(|| format!("{id}: no command {name}"))?;
                let text = number.to_string();
                let handled = cmd(&host, Some(&text));
                (format!("dialog_close:{number}"), serde_json::to_value(handled).unwrap())
            }
            Step::Timer { id: req } => {
                for run in registered.replies() {
                    run(&host, abi::RequestId(*req), Ok(Value::Null));
                }
                (format!("timer:{req}"), Value::Null)
            }
            Step::ViewSurface { name, input } => {
                let surface = registered
                    .surfaces()
                    .iter()
                    .find(|s| s.name == *name)
                    .ok_or_else(|| format!("{id}: no surface {name}"))?;
                let memo = memos.entry(name.clone()).or_default();
                let mount = v2::MountId { surface: name.clone(), key: String::new(), generation: 1 };
                let mut next_content = 1u64;
                let mut make_content = |_bytes: Vec<u8>| {
                    let id = next_content;
                    next_content += 1;
                    v2::ContentRef(id)
                };
                let mut release_content = |_id: v2::ContentRef| {};
                let mut view = v2::View::new(&host, input, &mount, memo, &mut make_content, &mut release_content);
                let node = (surface.view)(&mut view);
                memo.finish(std::slice::from_ref(&node));
                (format!("view_surface:{name}"), serde_json::to_value(node).unwrap())
            }
            Step::Key { surface, event } => {
                let mut handled = interact::Handled::Pass;
                match surface {
                    Some(name) => {
                        if let Some(s) = registered.surfaces().iter().find(|s| s.name == *name)
                            && let Some(on) = &s.handler
                        {
                            handled = on(&host, event);
                        }
                    }
                    None => {
                        for (_, handler) in registered.layers() {
                            handled = handler(&host, event);
                            if handled == interact::Handled::Consume {
                                break;
                            }
                        }
                    }
                }
                ("key".to_owned(), serde_json::to_value(handled).unwrap())
            }
        };
        step_traces.push(json!({
            "step": label,
            "returned": returned,
            "log": host.drain(),
        }));
    }

    Ok(Trace { id: id.to_owned(), manifest, setup: setup_log, steps: step_traces })
}

/// An allowed JSON-pointer difference between two twin traces, with its explicit one-line reason.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Allow {
    path: String,
    reason: String,
}

impl Allow {
    fn validate(&self) -> Result<(), String> {
        if !self.path.starts_with('/') || self.path.len() < 2 {
            return Err(format!("allow entry path {:?} must be a non-empty JSON pointer starting with '/'", self.path));
        }
        if self.reason.trim().is_empty() || self.reason.contains(['\n', '\r']) {
            return Err(format!("allow entry for {:?} must carry a non-empty one-line reason", self.path));
        }
        Ok(())
    }
}

/// Returns all disallowed JSON differences between `left` and `right` (independent of object key order).
fn diff_traces(left: &Value, right: &Value, allowed: &[Allow]) -> Vec<String> {
    let mut diffs = Vec::new();
    diff("", left, right, allowed, &mut diffs);
    diffs
}

/// Asserts two JSON traces are equal (independent of object key order), except at paths listed in `allowed`.
fn assert_equal(left: &Value, right: &Value, allowed: &[Allow]) {
    let diffs = diff_traces(left, right, allowed);
    assert!(diffs.is_empty(), "twin traces differ:\n{}", diffs.join("\n"));
}

fn is_allowed(path: &str, allowed: &[Allow]) -> bool {
    allowed.iter().any(|rule| {
        !rule.reason.trim().is_empty()
            && !rule.reason.contains(['\n', '\r'])
            && (path == rule.path || path.starts_with(&format!("{}/", rule.path)))
    })
}

fn diff(path: &str, left: &Value, right: &Value, allowed: &[Allow], out: &mut Vec<String>) {
    if is_allowed(path, allowed) {
        return;
    }
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<&str> = a.keys().chain(b.keys()).map(String::as_str).collect();
            keys.sort_unstable();
            keys.dedup();
            for key in keys {
                let child = format!("{path}/{key}");
                match (a.get(key), b.get(key)) {
                    (Some(va), Some(vb)) => diff(&child, va, vb, allowed, out),
                    (Some(va), None) => {
                        if !is_allowed(&child, allowed) {
                            out.push(format!("  {child}: left={va}, right=<missing>"));
                        }
                    }
                    (None, Some(vb)) => {
                        if !is_allowed(&child, allowed) {
                            out.push(format!("  {child}: left=<missing>, right={vb}"));
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push(format!("  {path}: array length {} != {}", a.len(), b.len()));
                return;
            }
            for (i, (va, vb)) in a.iter().zip(b.iter()).enumerate() {
                diff(&format!("{path}/{i}"), va, vb, allowed, out);
            }
        }
        _ if left != right => out.push(format!("  {path}: left={left}, right={right}")),
        _ => {}
    }
}

/// One executable twin case parsed from a plugin's `twin.json`.
struct TwinCase {
    name: String,
    options: Option<String>,
    answers: Answers,
    steps: Vec<Step>,
    allow: Vec<Allow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TwinFile {
    #[serde(default)]
    options: Option<Value>,
    #[serde(default)]
    answers: Option<Answers>,
    #[serde(default)]
    steps: Vec<StepSpec>,
    #[serde(default)]
    allow: Vec<Allow>,
    #[serde(default)]
    cases: Vec<CaseSpec>,
    /// Optional TUI-level harness specification, read by `crates/tui/tests/all/plugin_twins.rs`.
    #[serde(default, rename = "tui")]
    _tui: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseSpec {
    name: String,
    #[serde(default)]
    options: Option<Value>,
    #[serde(default)]
    answers: Answers,
    steps: Vec<StepSpec>,
    #[serde(default)]
    allow: Vec<Allow>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SurfaceInputSpec {
    width: u16,
    height: u16,
    palette: v2::Palette,
    full: bool,
    panel: Option<interact::PanelInput>,
    changed: abi::Changed,
    slot: Option<abi::SlotInput>,
}

impl From<SurfaceInputSpec> for v2::SurfaceInput {
    fn from(spec: SurfaceInputSpec) -> Self {
        Self {
            width: spec.width,
            height: spec.height,
            palette: spec.palette,
            full: spec.full,
            panel: spec.panel,
            changed: spec.changed,
            slot: spec.slot,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum StepSpec {
    RenderSlot {
        path: String,
        #[serde(default)]
        input: abi::SlotInput,
        #[serde(default)]
        changed: abi::Changed,
    },
    RenderRoute {
        name: String,
        #[serde(default)]
        changed: abi::Changed,
    },
    RenderCodeBlock {
        language: String,
        fence: abi::Fence,
    },
    Command {
        name: String,
        #[serde(default)]
        input: Option<String>,
    },
    Mount {
        path: String,
        #[serde(default)]
        input: abi::SlotInput,
        mounted: bool,
    },
    RouteMount {
        name: String,
        mounted: bool,
    },
    Event {
        event: Box<abi::types::V2Event>,
    },
    Reply {
        id: u64,
        #[serde(default)]
        ok: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
    Cancel {
        id: u64,
    },
    DialogAnswer {
        slot: usize,
        #[serde(default)]
        input: Option<String>,
    },
    DialogClose {
        number: u64,
    },
    Timer {
        id: u64,
    },
    ViewSurface {
        name: String,
        #[serde(default)]
        input: SurfaceInputSpec,
    },
    Key {
        #[serde(default)]
        surface: Option<String>,
        event: interact::Event,
    },
}

impl TryFrom<StepSpec> for Step {
    type Error = String;

    fn try_from(spec: StepSpec) -> Result<Self, Self::Error> {
        Ok(match spec {
            StepSpec::RenderSlot { path, input, changed } => Self::RenderSlot { path, input, changed },
            StepSpec::RenderRoute { name, changed } => Self::RenderRoute { name, changed },
            StepSpec::RenderCodeBlock { language, fence } => Self::RenderCodeBlock { language, fence },
            StepSpec::Command { name, input } => Self::Command { name, input },
            StepSpec::Mount { path, input, mounted } => Self::Mount { path, input, mounted },
            StepSpec::RouteMount { name, mounted } => Self::RouteMount { name, mounted },
            StepSpec::Event { event } => Self::Event(event),
            StepSpec::Reply { id, ok, error } => {
                let result = match (ok, error) {
                    (Some(_), Some(_)) => {
                        return Err(format!(r#"reply step {id} cannot specify both "ok" and "error""#));
                    }
                    (None, Some(message)) => Err(message),
                    (Some(value), None) => Ok(value),
                    (None, None) => Ok(Value::Null),
                };
                Self::Reply { id, result }
            }
            StepSpec::Cancel { id } => Self::Cancel { id },
            StepSpec::DialogAnswer { slot, input } => Self::DialogAnswer { slot, input },
            StepSpec::DialogClose { number } => Self::DialogClose { number },
            StepSpec::Timer { id } => Self::Timer { id },
            StepSpec::ViewSurface { name, input } => Self::ViewSurface { name, input: input.into() },
            StepSpec::Key { surface, event } => Self::Key { surface, event },
        })
    }
}

impl TwinFile {
    fn parse(text: &str) -> Result<Vec<TwinCase>, String> {
        let file: Self = serde_json::from_str(text).map_err(|err| err.to_string())?;
        for rule in &file.allow {
            rule.validate()?;
        }
        if !file.cases.is_empty() {
            if !file.steps.is_empty() || file.options.is_some() || file.answers.is_some() {
                return Err(r#"twin.json cannot mix "cases" with top-level "steps", "options", or "answers""#.into());
            }
            let mut out = Vec::with_capacity(file.cases.len());
            for case in file.cases {
                for rule in &case.allow {
                    rule.validate()?;
                }
                let mut allow = file.allow.clone();
                allow.extend(case.allow);
                let steps = case.steps.into_iter().map(Step::try_from).collect::<Result<Vec<_>, _>>()?;
                let options = case.options.map(|value| value.to_string());
                out.push(TwinCase { name: case.name, options, answers: case.answers, steps, allow });
            }
            return Ok(out);
        }
        let steps = file.steps.into_iter().map(Step::try_from).collect::<Result<Vec<_>, _>>()?;
        let options = file.options.map(|value| value.to_string());
        Ok(vec![TwinCase {
            name: "default".into(),
            options,
            answers: file.answers.unwrap_or_default(),
            steps,
            allow: file.allow,
        }])
    }
}

mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn try_run_script_dir(
        dir: &Path,
        options: Option<&str>,
        answers: Answers,
        steps: &[Step],
    ) -> Result<Trace, String> {
        let srcs = crate::script::read(dir)?;
        let manifest = crate::script::parse_manifest(&srcs)?;
        let compiled =
            crate::script::vm::Compiled::new(&srcs, &manifest.id, &manifest.entry, crate::script::bind::PRELUDE)?;
        run(
            &manifest.id,
            answers,
            |setup| {
                crate::script::bind::setup(&compiled, setup, Duration::from_millis(100), crate::script::MEMORY, options)
            },
            steps,
        )
    }

    fn run_script_dir(dir: &Path, options: Option<&str>, answers: Answers, steps: &[Step]) -> Trace {
        try_run_script_dir(dir, options, answers, steps).unwrap()
    }

    fn read_fixture(name: &str) -> Value {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../parity/fixtures/script").join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    /// Drops the static hidden `*.task.answer.*` / `*.task.closed` prelude commands from bundled fixture traces so
    /// fixtures stay compact; external port traces (`OPENCODE_PORTS_DIR`) keep the full `Trace::normalized()` output.
    fn without_task_commands(mut value: Value) -> Value {
        if let Some(commands) = value["manifest"]["commands"].as_array_mut() {
            commands.retain(|cmd| {
                !cmd["name"]
                    .as_str()
                    .is_some_and(|name| name.contains(".task.answer.") || name.ends_with(".task.closed"))
            });
        }
        value
    }

    fn counter_steps() -> Vec<Step> {
        let succeeded =
            abi::types::V2Event::SessionExecutionSucceeded(abi::types::SessionExecutionSucceeded::default());
        let fence = abi::Fence {
            language: "shout".into(),
            info: String::new(),
            code: "hello\n\nworld\n".into(),
            streaming: false,
            closed: true,
            key: 1,
            width: 80,
        };
        vec![
            Step::RenderSlot {
                path: "sidebar.content".into(),
                input: abi::SlotInput::default(),
                changed: abi::Changed::everything(),
            },
            Step::RenderSlot {
                path: "sidebar.content".into(),
                input: abi::SlotInput::default(),
                changed: abi::Changed::default(),
            },
            Step::Command { name: "counter.count".into(), input: None },
            Step::Command { name: "counter.count".into(), input: None },
            Step::RenderSlot {
                path: "sidebar.content".into(),
                input: abi::SlotInput::default(),
                changed: abi::Changed { local: true, ..abi::Changed::default() },
            },
            Step::Command { name: "counter.reset".into(), input: None },
            Step::Command { name: "counter.reset.answer".into(), input: Some("false".into()) },
            Step::Command { name: "counter.reset".into(), input: None },
            Step::Command { name: "counter.reset.answer".into(), input: Some("true".into()) },
            Step::RenderSlot {
                path: "sidebar.content".into(),
                input: abi::SlotInput::default(),
                changed: abi::Changed { local: true, ..abi::Changed::default() },
            },
            Step::Event(Box::new(succeeded)),
            Step::RenderCodeBlock { language: "shout".into(), fence },
        ]
    }

    fn title_steps() -> Vec<Step> {
        vec![
            Step::Command { name: "p0b.title".into(), input: None },
            Step::Command { name: "p0b.long".into(), input: None },
            Step::Command { name: "p0b.p0brun".into(), input: Some("echo hi".into()) },
            Step::Reply { id: 1, result: Ok(json!({ "code": 0 })) },
            Step::Command { name: "p0b.p0btwice".into(), input: Some("echo two".into()) },
            Step::Reply { id: 2, result: Ok(json!({ "signal": "SIGTERM" })) },
            Step::Reply { id: 3, result: Err("another program is in the foreground".into()) },
            Step::Command { name: "p0b.p0brun".into(), input: None },
            Step::Cancel { id: 4 },
        ]
    }

    #[test]
    fn counter_twins_produce_equal_traces() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/script/counter");
        let fixture = read_fixture("counter");
        let script = run_script_dir(&dir, None, Answers::default(), &counter_steps());
        assert_equal(&fixture["plugin"]["cases"]["default"], &without_task_commands(script.normalized()), &[]);
    }

    #[test]
    fn title_twins_produce_equal_traces() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../parity/plugins/title");
        let fixture = read_fixture("title");
        let script = run_script_dir(&dir, None, Answers::default(), &title_steps());
        assert_equal(&fixture["plugin"]["cases"]["default"], &without_task_commands(script.to_json()), &[]);
    }

    fn discover_ports(root: &Path, only: Option<&str>) -> Result<Vec<(String, PathBuf)>, String> {
        if !root.is_dir() {
            return Err(format!("OPENCODE_PORTS_DIR {} is not a directory", root.display()));
        }
        let filter: Option<HashSet<&str>> =
            only.map(|list| list.split(',').map(str::trim).filter(|name| !name.is_empty()).collect());
        let mut plugins = Vec::new();
        for entry in std::fs::read_dir(root).map_err(|err| format!("{}: {err}", root.display()))? {
            let entry = entry.map_err(|err| format!("{}: {err}", root.display()))?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            if let Some(allowed) = &filter
                && !allowed.contains(name.as_str())
            {
                continue;
            }
            if path.join("script").is_dir()
                && path.join("twin.json").is_file()
                && path.join("twin.trace.json").is_file()
            {
                plugins.push((name, path));
            }
        }
        plugins.sort_by(|(a, _), (b, _)| a.cmp(b));
        Ok(plugins)
    }

    fn run_ports_dir(root: &Path, only: Option<&str>) -> Result<usize, String> {
        let plugins = discover_ports(root, only)?;
        if plugins.is_empty() {
            return Err(format!(
                "no plugin under {} has script/, twin.json, and twin.trace.json (filter={only:?})",
                root.display()
            ));
        }
        let mut failures = Vec::new();
        for (name, dir) in &plugins {
            let text =
                std::fs::read_to_string(dir.join("twin.json")).map_err(|err| format!("{name}/twin.json: {err}"))?;
            let cases = TwinFile::parse(&text).map_err(|err| format!("{name}/twin.json: {err}"))?;
            let trace_text = std::fs::read_to_string(dir.join("twin.trace.json"))
                .map_err(|err| format!("{name}/twin.trace.json: {err}"))?;
            let recorded: Value =
                serde_json::from_str(&trace_text).map_err(|err| format!("{name}/twin.trace.json: {err}"))?;
            let script_dir = dir.join("script");
            for case in cases {
                let label = format!("{name} ({})", case.name);
                let Some(expected) = recorded.get("cases").and_then(|c| c.get(&case.name)) else {
                    failures.push(format!("{label}: missing recorded case in {name}/twin.trace.json"));
                    continue;
                };
                match try_run_script_dir(&script_dir, case.options.as_deref(), case.answers, &case.steps) {
                    Ok(script) => {
                        let diffs = diff_traces(expected, &script.normalized(), &case.allow);
                        if diffs.is_empty() {
                            eprintln!("ports-twin ok: {label} ({} step(s))", case.steps.len());
                        } else {
                            failures.push(format!("{label} traces differ:\n{}", diffs.join("\n")));
                        }
                    }
                    Err(err) => failures.push(format!("{label}: script failed: {err}")),
                }
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n\n"));
        }
        Ok(plugins.len())
    }

    #[test]
    fn ports_twins_produce_equal_traces() {
        let Some(root) = std::env::var_os("OPENCODE_PORTS_DIR").filter(|value| !value.is_empty()).map(PathBuf::from)
        else {
            eprintln!("skipped: OPENCODE_PORTS_DIR is not set");
            return;
        };
        let only = std::env::var("OPENCODE_PORTS_ONLY").ok().filter(|value| !value.is_empty());
        let checked = run_ports_dir(&root, only.as_deref()).unwrap_or_else(|err| panic!("{err}"));
        eprintln!("ports-twin: {checked} plugin(s) passed");
    }

    #[test]
    fn ports_runner_checks_external_directory_and_allow_list() {
        // Blank reason, multiline reason, invalid pointer, mixed cases/steps, and ok+error reply are rejected.
        assert!(TwinFile::parse(r#"{"steps":[],"allow":[{"path":"/steps/0","reason":"   "}]}"#).is_err());
        assert!(TwinFile::parse("{\"steps\":[],\"allow\":[{\"path\":\"/steps/0\",\"reason\":\"a\nb\"}]}").is_err());
        assert!(TwinFile::parse(r#"{"steps":[],"allow":[{"path":"steps/0","reason":"missing slash"}]}"#).is_err());
        assert!(TwinFile::parse(r#"{"steps":[{"type":"timer","id":1}],"cases":[{"name":"c","steps":[]}]}"#).is_err());
        assert!(TwinFile::parse(r#"{"steps":[{"type":"reply","id":1,"ok":1,"error":"no"}]}"#).is_err());

        let root = opencode_util::temp::tempdir().unwrap();
        let plugin = root.path().join("mini");
        std::fs::create_dir_all(plugin.join("script")).unwrap();
        let toml = "id = \"test.mini\"\nname = \"Mini\"\nversion = \"0.1.0\"\ncontract = \"2.0\"\n";
        std::fs::write(plugin.join("script/plugin.toml"), toml).unwrap();
        std::fs::write(
            plugin.join("script/init.js"),
            r#"import { define } from "opencode:plugin"
export default define((setup) => {
  setup.command({ name: "mini.ping" }, (host) => {
    host.toast({ variant: "info", message: "script" })
  })
})
"#,
        )
        .unwrap();
        std::fs::write(plugin.join("twin.json"), r#"{"steps":[{"type":"command","name":"mini.ping"}]}"#).unwrap();

        let mut baseline = run_script_dir(
            &plugin.join("script"),
            None,
            Answers::default(),
            &[Step::Command { name: "mini.ping".into(), input: None }],
        )
        .normalized();
        baseline["steps"][0]["log"][0]["toast"]["message"] = json!("expected");
        let recorded = json!({ "cases": { "default": baseline } });
        std::fs::write(plugin.join("twin.trace.json"), serde_json::to_string_pretty(&recorded).unwrap()).unwrap();

        // Without allow entry, differing toast message fails.
        let err = run_ports_dir(root.path(), None).unwrap_err();
        assert!(err.contains("/steps/0/log/0/toast/message"), "{err}");

        // With an explicit allow entry for that field and a one-line reason, it passes.
        std::fs::write(
            plugin.join("twin.json"),
            r#"{
                "steps": [{ "type": "command", "name": "mini.ping" }],
                "allow": [{ "path": "/steps/0/log/0/toast/message", "reason": "intentional carrier label difference" }]
            }"#,
        )
        .unwrap();
        assert_eq!(run_ports_dir(root.path(), None).unwrap(), 1);
    }
}
