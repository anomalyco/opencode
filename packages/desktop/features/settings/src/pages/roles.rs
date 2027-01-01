//! Settings > Roles (`packages/app/src/settings/roles/agent-models.ts`, `roles.tsx`,
//! `opencode#69420`): reads and writes global config `agents.<id>.model` via `GET /api/config`
//! and `PATCH /api/experimental/config` for subagents (`general`, `explore`, and custom
//! subagents) and background tasks (`title`), plus the fallback Title generation model card on
//! Settings > Models while the Model roles experiment is switched off.

#[cfg(target_arch = "wasm32")] use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(target_arch = "wasm32")] use std::marker::PhantomData;

use opencode_i18n::t;
use opencode_kit::json::__serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientStr, StrictLenientString, lenient_arms,
    strict_drain_map, strict_drain_seq, strict_map,
};
use opencode_kit::model::Model;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
#[cfg(not(target_arch = "wasm32"))] use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
#[cfg(target_arch = "wasm32")] use opencode_ui::popup::{Item, Menu, PopupHost};
use opencode_ui::virtual_key::with_prefixed_key;
#[cfg(not(target_arch = "wasm32"))] use rune::{Align, Color, El, TextStyle, Tx, col, icon, row, text};
#[cfg(target_arch = "wasm32")] use rune::{Align, Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

#[cfg(target_arch = "wasm32")] use super::project::split_bridge;
#[cfg(not(target_arch = "wasm32"))] use super::{header_with, page_with, revealable, section};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
#[cfg(not(target_arch = "wasm32"))] use crate::pages::models::group_models;

#[cfg(not(target_arch = "wasm32"))] fn group_models_op<'a>(m: &'a [Model], q: &str) -> Vec<(String, Vec<&'a Model>)> { group_models(m, q) }
#[cfg(target_arch = "wasm32")] fn group_models_op<'a>(m: &'a [Model], q: &str) -> Vec<(String, Vec<&'a Model>)> { split_bridge::group_models(m, q) }
#[cfg(not(target_arch = "wasm32"))] fn roles_current_op(s: &dyn SettingsHost, id: &str) -> String { let p = s.settings_pages(); p.roles.current(&p.server.key, id).to_owned() }
#[cfg(target_arch = "wasm32")] fn roles_current_op(s: &dyn SettingsHost, id: &str) -> String { split_bridge::roles_current(s, id) }
#[cfg(not(target_arch = "wasm32"))] fn roles_subagents_op(s: &dyn SettingsHost) -> Vec<SubagentEntry> { let p = s.settings_pages(); p.roles.subagents(&p.server.key) }
#[cfg(target_arch = "wasm32")] fn roles_subagents_op(s: &dyn SettingsHost) -> Vec<SubagentEntry> { split_bridge::roles_subagents(s) }
#[cfg(not(target_arch = "wasm32"))] fn select_op(s: &mut dyn SettingsHost, id: String, v: String) { select(s, id, v); }
#[cfg(target_arch = "wasm32")] fn select_op(s: &mut dyn SettingsHost, id: String, v: String) { split_bridge::roles_select(s, id, v); }
#[cfg(not(target_arch = "wasm32"))] fn header_with_op(p: &Pal, t: &str, d: &str, a: Option<El>) -> El { header_with(p, t, d, a) }
#[cfg(target_arch = "wasm32")] fn header_with_op(p: &Pal, t: &str, d: &str, a: Option<El>) -> El { split_bridge::header_with_ops(p, t, d, a) }
#[cfg(not(target_arch = "wasm32"))] fn page_with_op(p: &Pal, k: &str, h: El, b: El, s: bool) -> El { page_with(p, k, h, b, s) }
#[cfg(target_arch = "wasm32")] fn page_with_op(p: &Pal, k: &str, h: El, b: El, s: bool) -> El { split_bridge::page_with_ops(p, k, h, b, s) }
#[cfg(not(target_arch = "wasm32"))] fn section_op(p: &Pal, k: &str, t: Option<&str>, c: El) -> El { section(p, k, t, c) }
#[cfg(target_arch = "wasm32")] fn section_op(p: &Pal, k: &str, t: Option<&str>, c: El) -> El { split_bridge::section_ops(p, k, t, c) }
#[cfg(not(target_arch = "wasm32"))] fn revealable_op(s: &dyn SettingsHost, p: &Pal, t: &str, i: f32, r: El) -> El { revealable(s, p, t, i, r) }
#[cfg(target_arch = "wasm32")] fn revealable_op(s: &dyn SettingsHost, p: &Pal, t: &str, i: f32, r: El) -> El { split_bridge::revealable(s, p, t, i, r) }
#[cfg(not(target_arch = "wasm32"))] fn rows_wrap_op() -> bool { crate::rows_wrap() }
#[cfg(target_arch = "wasm32")] fn rows_wrap_op() -> bool { split_bridge::rows_wrap() }
#[cfg(not(target_arch = "wasm32"))] fn list_op(p: &Pal, k: &str, r: Vec<El>) -> El { crate::list(p, k, r) }
#[cfg(target_arch = "wasm32")] fn list_op(p: &Pal, k: &str, r: Vec<El>) -> El { split_bridge::list(p, k, r) }
#[cfg(not(target_arch = "wasm32"))] fn setting_op(p: &Pal, k: &str, t: &str, d: &str, c: El) -> El { crate::setting(p, k, t, d, c) }
#[cfg(target_arch = "wasm32")] fn setting_op(p: &Pal, k: &str, t: &str, d: &str, c: El) -> El { split_bridge::setting(p, k, t, d, c) }
#[cfg(not(target_arch = "wasm32"))] fn setting_with_op(p: &Pal, k: &str, t: &str, a: El, c: El, m: bool) -> El { crate::setting_with(p, k, t, a, c, m) }
#[cfg(target_arch = "wasm32")] fn setting_with_op(p: &Pal, k: &str, t: &str, a: El, c: El, m: bool) -> El { split_bridge::setting_with(p, k, t, a, c, m) }
#[cfg(not(target_arch = "wasm32"))] fn about_op(p: &Pal, w: &str) -> El { crate::about(p, w) }
#[cfg(target_arch = "wasm32")] fn about_op(p: &Pal, w: &str) -> El { split_bridge::about(p, w) }

const CTRL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

/// Parsed `providerID/modelID[#variant]` reference (`AgentModelRef`, `agent-models.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentModelRef {
    pub provider_id: String,
    pub model_id: String,
    pub variant: Option<String>,
}

/// Built-in subagent identifiers shown on Settings > Roles (`BuiltinSubagentID`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinSubagent {
    General,
    Explore,
}

impl BuiltinSubagent {
    pub const ALL: [Self; 2] = [Self::General, Self::Explore];

    pub const fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Explore => "explore",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::General => t!("settings.roles.subagent.general.title"),
            Self::Explore => t!("settings.roles.subagent.explore.title"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::General => t!("settings.roles.subagent.general.description"),
            Self::Explore => t!("settings.roles.subagent.explore.description"),
        }
    }
}

/// A visible subagent entry in global config (`SubagentEntry`, `agent-models.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentEntry {
    pub id: String,
    pub builtin: Option<BuiltinSubagent>,
    pub description: Option<String>,
}

/// Global agent models and visible subagents parsed from `GET /api/config` (`GlobalAgentModelsSnapshot`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub models: HashMap<String, String>,
    pub subagents: Vec<SubagentEntry>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self { models: HashMap::new(), subagents: default_subagents() }
    }
}

#[inline]
fn default_subagents() -> Vec<SubagentEntry> {
    BuiltinSubagent::ALL
        .into_iter()
        .map(|b| SubagentEntry { id: b.id().to_owned(), builtin: Some(b), description: None })
        .collect()
}

/// Parses `provider/model` or `provider/model#variant` (`parseAgentModelRef`, `agent-models.ts`).
pub fn parse_agent_model_ref(raw: &str) -> Option<AgentModelRef> {
    let (provider_id, rest) = raw.trim().split_once('/')?;
    let (model_id, variant) = rest.split_once('#').map_or((rest, None), |(m, v)| (m, non_empty(Some(v))));
    if provider_id.is_empty() || model_id.is_empty() {
        return None;
    }
    Some(AgentModelRef { provider_id: provider_id.to_owned(), model_id: model_id.to_owned(), variant })
}

/// `s` as an owned string, unless it is missing or empty.
fn non_empty(s: Option<&str>) -> Option<String> {
    s.filter(|s| !s.is_empty()).map(str::to_owned)
}

#[derive(Default)]
struct RawAgent {
    model: Option<String>,
    mode: Option<String>,
    description: Option<String>,
    hidden: Option<bool>,
    disabled: bool,
}

fn build_snapshot(agents: HashMap<String, RawAgent>) -> Snapshot {
    let models: HashMap<String, String> = agents.iter().filter_map(|(id, a)| Some((id.clone(), non_empty(a.model.as_deref())?))).collect();
    let mut subagents: Vec<SubagentEntry> = BuiltinSubagent::ALL
        .into_iter()
        .filter_map(|b| {
            let cfg = agents.get(b.id());
            (!cfg.is_some_and(|a| a.disabled)).then(|| SubagentEntry { id: b.id().to_owned(), builtin: Some(b), description: non_empty(cfg.and_then(|a| a.description.as_deref())) })
        })
        .collect();
    let mut custom: Vec<SubagentEntry> = agents
        .iter()
        .filter(|(id, a)| {
            !BuiltinSubagent::ALL.iter().any(|b| b.id() == id.as_str())
                && !a.disabled
                && a.hidden != Some(true)
                && matches!(a.mode.as_deref(), Some("subagent" | "all"))
        })
        .map(|(id, a)| SubagentEntry { id: id.clone(), builtin: None, description: non_empty(a.description.as_deref()) })
        .collect();
    custom.sort_by(|a, b| rune::text::compare_names(&a.id, &b.id));
    subagents.extend(custom);

    Snapshot { models, subagents }
}

struct WireModelValue(String);

impl<'de> Deserialize<'de> for WireModelValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireModelValue;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireModelValue(String::new())) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(WireModelValue(v.trim().to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireModelValue(String::new()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let (mut provider, mut model, mut variant) = (None, None, None);
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "providerID" => provider = map.next_value::<StrictLenientString>()?.0,
                        "model" => model = map.next_value::<StrictLenientString>()?.0,
                        "variant" => variant = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let formatted = match (provider, model) {
                    (Some(p), Some(m)) if !p.is_empty() && !m.is_empty() => match variant.filter(|s| !s.is_empty()) {
                        Some(v) => format!("{p}/{m}#{v}"),
                        None => format!("{p}/{m}"),
                    },
                    _ => String::new(),
                };
                Ok(WireModelValue(formatted))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireAgentPatch {
    disabled: bool,
    model: Option<String>,
    mode: Option<String>,
    description: Option<String>,
    hidden: Option<bool>,
}

strict_map!('de, WireAgentPatch, WireAgentPatch::default(), |map| {
    let mut out = WireAgentPatch::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "disabled" => out.disabled = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "model" => out.model = Some(map.next_value::<WireModelValue>()?.0),
            "mode" => out.mode = map.next_value::<StrictLenientString>()?.0,
            "description" => out.description = map.next_value::<StrictLenientString>()?.0,
            "hidden" => out.hidden = map.next_value::<StrictLenientBool>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

struct WireAgentsMap(HashMap<String, WireAgentPatch>);

strict_map!('de, WireAgentsMap, WireAgentsMap(HashMap::new()), |map| {
    let mut out = HashMap::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        out.insert(k.0.into_owned(), map.next_value::<WireAgentPatch>()?);
    }
    Ok(WireAgentsMap(out))
});

struct WireRolesInfo(HashMap<String, WireAgentPatch>);

strict_map!('de, WireRolesInfo, WireRolesInfo(HashMap::new()), |map| {
    let mut agents = HashMap::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "agents" {
            agents = map.next_value::<WireAgentsMap>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireRolesInfo(agents))
});

enum WireRolesConfigEntry {
    Directory,
    Document(HashMap<String, WireAgentPatch>),
    Other,
}

strict_map!('de, WireRolesConfigEntry, WireRolesConfigEntry::Other, |map| {
    let mut ty = None;
    let mut agents = HashMap::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "info" => agents = map.next_value::<WireRolesInfo>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(match ty.as_deref() {
        Some("directory") => WireRolesConfigEntry::Directory,
        Some("document") => WireRolesConfigEntry::Document(agents),
        _ => WireRolesConfigEntry::Other,
    })
});

struct WireGlobalAgentModels(Option<Snapshot>);

impl<'de> Deserialize<'de> for WireGlobalAgentModels {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireGlobalAgentModels, WireGlobalAgentModels(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireGlobalAgentModels, A::Error> {
                strict_drain_map(map)?;
                Ok(WireGlobalAgentModels(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireGlobalAgentModels, A::Error> {
                let mut agents: HashMap<String, RawAgent> = HashMap::new();
                while let Some(entry) = seq.next_element::<WireRolesConfigEntry>()? {
                    match entry {
                        WireRolesConfigEntry::Directory => {
                            strict_drain_seq(seq)?;
                            break;
                        }
                        WireRolesConfigEntry::Document(map) => {
                            for (id, patch) in map {
                                let cur = agents.entry(id).or_default();
                                if patch.disabled {
                                    cur.disabled = true;
                                    continue;
                                }
                                cur.disabled = false;
                                cur.model = patch.model.or(cur.model.take());
                                cur.mode = patch.mode.or(cur.mode.take());
                                cur.description = patch.description.or(cur.description.take());
                                cur.hidden = patch.hidden.or(cur.hidden);
                            }
                        }
                        WireRolesConfigEntry::Other => {}
                    }
                }
                Ok(WireGlobalAgentModels(Some(build_snapshot(agents))))
            }
        }
        d.deserialize_any(V)
    }
}

/// Streams `GET /api/config` JSON bytes directly into a global agent models [`Snapshot`] without
/// building a `serde_json::Value` DOM (returning `None` for non-array roots).
pub fn parse_global_agent_models_bytes(bytes: &[u8]) -> Result<Option<Snapshot>, String> {
    #[cfg(target_arch = "wasm32")] { split_bridge::parse_global_agent_models_bytes(bytes) }
    #[cfg(not(target_arch = "wasm32"))] { parse_global_agent_models_bytes_impl(bytes) }
}
pub(super) fn parse_global_agent_models_bytes_impl(bytes: &[u8]) -> Result<Option<Snapshot>, String> {
    opencode_kit::json::from_slice::<WireGlobalAgentModels>(bytes).map(|r| r.0).map_err(|e| e.to_string())
}

/// Per-server cached global agent models and visible subagents for Settings > Roles and Models.
#[derive(Default)]
pub struct State {
    pub by_server: HashMap<ServerKey, Snapshot>,
}

impl State {
    pub fn current(&self, server: &ServerKey, agent_id: &str) -> &str {
        self.by_server.get(server).and_then(|snap| snap.models.get(agent_id)).map_or("", String::as_str)
    }

    pub fn subagents(&self, server: &ServerKey) -> Vec<SubagentEntry> {
        self.by_server.get(server).map_or_else(default_subagents, |snap| snap.subagents.clone())
    }

    pub fn set_model(&mut self, server: ServerKey, agent_id: &str, value: String) -> String {
        let snap = self.by_server.entry(server).or_default();
        if value.is_empty() {
            snap.models.remove(agent_id).unwrap_or_default()
        } else {
            snap.models.insert(agent_id.to_owned(), value).unwrap_or_default()
        }
    }
}

/// Reads `GET /api/config` for the selected server to populate agent role rows.
pub fn load(s: &mut dyn SettingsHost) {
    let key = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::LoadAgentModels { key } });
}

/// Optimistically sets `agents.<agent_id>.model` on the selected server and writes
/// `PATCH /api/experimental/config`.
pub fn select(s: &mut dyn SettingsHost, agent_id: String, value: String) {
    let key = s.settings_pages().server.key.clone();
    let previous = s.settings_pages_mut().roles.set_model(key.clone(), &agent_id, value.clone());
    if previous == value {
        return;
    }
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::SetAgentModel { key, agent_id, value, previous } });
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Non-empty menu item id for clearing a role override; native pop-up menus reject empty ids,
/// and model entries always contain `/`.
const DEFAULT_MODEL_ID: &str = "default";

fn build_menu(s: &dyn SettingsHost, agent_id: &str, select_label: &str, default_label: &str) -> Menu {
    let current = roles_current_op(s, agent_id);
    let mut menu = Menu::new(select_label.to_owned())
        .align(Align::End)
        .gap(4.0)
        .item(Item::new(DEFAULT_MODEL_ID, default_label.to_owned()).checked(current.is_empty()));

    // Allow picking any connected model for title generation or subagents, even ones hidden from the primary coding picker.
    let groups = group_models_op(s.models(), "");
    if groups.is_empty() {
        return menu;
    }

    for (provider, items) in groups {
        let group_label = items.first().map_or_else(|| provider.clone(), |m| m.group.to_string());
        let mut sub = Menu::new(group_label.clone());
        for m in items {
            let base = [m.provider(), "/", m.id()].concat();
            if m.variants.is_empty() {
                let checked = current == base;
                sub = sub.item(Item::new(base, m.name.to_string()).checked(checked));
            } else {
                let mut vsub = Menu::new(m.name.to_string())
                    .item(Item::new(base.clone(), t!("settings.models.titleModel.automatic")).checked(current == base));
                for v in &m.variants {
                    let full = format!("{base}#{v}");
                    let checked = current == full;
                    vsub = vsub.item(Item::new(full, capitalize(v)).checked(checked));
                }
                sub = sub.submenu(format!("role-model-sub-{agent_id}-{base}"), m.name.to_string(), vsub);
            }
        }
        menu = menu.submenu(format!("role-model-prov-{agent_id}-{provider}"), group_label, sub);
    }
    menu
}

struct RoleRowSpec<'a> {
    agent_id: &'a str,
    target: &'a str,
    title: &'a str,
    description: &'a str,
    clamp_description: bool,
    default_label: &'a str,
    select_label: Cow<'a, str>,
    reset_label: Cow<'a, str>,
}

struct RoleTriggerArgs {
    anchor: String,
    agent_id: String,
    select_label: String,
    default_label: String,
}

trait RoleRowOps {
    fn menu_open(&self, anchor: &str) -> bool;
    fn switcher(&self, p: &Pal) -> Option<El>;
    fn subtabs(&self, _p: &Pal) -> Option<El> { None }
    fn wire_trigger(&self, trigger: El, args: RoleTriggerArgs) -> El;
    fn wire_reset(&self, reset: El, agent_id: String) -> El;
}

const _: Option<&dyn RoleRowOps> = None;

fn on_role_pick(s: &mut dyn SettingsHost, agent_id: &str, picked: Option<&str>, tx: &mut Tx) {
    if let Some(val) = picked {
        tx.instant();
        let value = if val == DEFAULT_MODEL_ID { String::new() } else { val.to_owned() };
        select_op(s, agent_id.to_owned(), value);
    }
}

fn on_role_reset(s: &mut dyn SettingsHost, agent_id: &str, tx: &mut Tx) {
    tx.instant();
    select_op(s, agent_id.to_owned(), String::new());
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + PopupHost + 'static> RoleRowOps for H {
    fn menu_open(&self, anchor: &str) -> bool {
        self.popup().open_at(anchor)
    }

    fn switcher(&self, p: &Pal) -> Option<El> { super::servers::switcher(self, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { super::subtabs::models::<H>(self, p, &super::Page::Roles) }

    fn wire_trigger(&self, trigger: El, args: RoleTriggerArgs) -> El {
        let RoleTriggerArgs { anchor, agent_id, select_label, default_label } = args;
        let anchor_open = anchor.clone();
        trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| {
            let menu = build_menu(s, &agent_id, &select_label, &default_label);
            let agent_id = agent_id.clone();
            popup::open(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| {
                on_role_pick(s, &agent_id, picked, tx);
            });
        })
    }

    fn wire_reset(&self, reset: El, agent_id: String) -> El {
        reset.on_press(move |s: &mut H, tx: &mut Tx| on_role_reset(s, &agent_id, tx))
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmRoleRowOps<'a, H> { host: &'a dyn Any, _marker: PhantomData<fn() -> H> }
#[cfg(target_arch = "wasm32")]
impl<H: 'static> RoleRowOps for WasmRoleRowOps<'_, H> {
    fn menu_open(&self, anchor: &str) -> bool { split_bridge::menu_open(self.host, anchor) }
    fn switcher(&self, p: &Pal) -> Option<El> { split_bridge::servers_switcher(self.host, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { split_bridge::roles_subtabs(self.host, p) }
    fn wire_trigger(&self, trigger: El, args: RoleTriggerArgs) -> El {
        let RoleTriggerArgs { anchor, agent_id, select_label, default_label } = args;
        let anchor_open = anchor.clone();
        split_bridge::wire_menu_button(trigger, anchor, Box::new(move |s: &mut dyn Any, tx: &mut Tx| {
            let Some(h) = split_bridge::as_settings_host(s) else { return };
            let menu = build_menu(h, &agent_id, &select_label, &default_label);
            let agent_id = agent_id.clone();
            split_bridge::popup_open(s, menu, anchor_open.clone(), tx, Box::new(move |s: &mut dyn Any, picked: Option<&str>, tx: &mut Tx| {
                split_bridge::with_settings_host_mut(s, |h| on_role_pick(h, &agent_id, picked, tx));
            }));
        }))
    }
    fn wire_reset(&self, reset: El, agent_id: String) -> El {
        reset.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| on_role_reset(h, &agent_id, tx)))
    }
}

#[inline(never)]
fn role_model_row_inner(s: &dyn SettingsHost, ops: &dyn RoleRowOps, p: &Pal, spec: RoleRowSpec<'_>) -> El {
    let current = roles_current_op(s, spec.agent_id);
    let parsed = parse_agent_model_ref(&current);
    let selected = parsed.as_ref().and_then(|r| {
        s.models()
            .iter()
            .find(|m| m.provider() == r.provider_id && m.id() == r.model_id)
    });
    let label_text: &str = if current.is_empty() {
        spec.default_label
    } else if let Some(m) = selected {
        &m.name
    } else {
        &current
    };

    let menu_open = ops.menu_open(spec.target);
    let mut trigger_label = row().center_y().gap(4.0).shrink().min_w(0.0);
    if let Some(m) = selected {
        trigger_label = trigger_label
            .child(text(m.group.as_str()).font(CTRL).color(p.faint).truncate())
            .child(text("/").font(CTRL).color(p.faint));
    }
    trigger_label = trigger_label.child(text(label_text).font(CTRL).color(p.text).truncate());
    if let (Some(_), Some(variant)) = (selected, parsed.as_ref().and_then(|r| r.variant.as_deref())) {
        trigger_label = trigger_label.child(text(capitalize(variant)).font(CTRL).color(p.faint).ml(4.0));
    }

    let trigger_a11y = format!("{}: {label_text}", spec.select_label);
    let trigger_args = RoleTriggerArgs {
        anchor: spec.target.to_owned(),
        agent_id: spec.agent_id.to_owned(),
        select_label: spec.select_label.into_owned(),
        default_label: spec.default_label.to_owned(),
    };
    let trigger = ops
        .wire_trigger(
            row()
                .key(spec.target)
                .role("button")
                .label(trigger_a11y)
                .expanded(menu_open)
                .h(28.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .radius(6.0)
                .focus_default(p)
                .fill(if menu_open { p.pressed } else { Color::TRANSPARENT })
                .hover(if menu_open { p.pressed } else { p.layer2 })
                .press(p.pressed),
            trigger_args,
        )
        .child(trigger_label)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));

    let reset = (!current.is_empty()).then(|| {
        ops.wire_reset(
            with_prefixed_key(spec.target, "-reset", |k| row().key(k))
                .role("button")
                .label(spec.reset_label.into_owned())
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .focus_default(p)
                .hover(p.layer2)
                .press(p.pressed),
            spec.agent_id.to_owned(),
        )
        .child(text(t!("common.reset")).font(CTRL).color(p.muted))
    });

    let mut control = with_prefixed_key(spec.target, "-control", |k| row().key(k))
        .min_w(0.0)
        .shrink()
        .center_y()
        .gap(8.0)
        .children(reset)
        .child(trigger);
    if !rows_wrap_op() {
        control = control.max_w(400.0);
    }

    let row_el = if spec.clamp_description {
        setting_with_op(p, spec.target, spec.title, about_op(p, spec.description).wrap().max_lines(2), control, true)
    } else {
        setting_op(p, spec.target, spec.title, spec.description, control)
    };
    revealable_op(s, p, spec.target, 20.0, row_el)
}

#[inline(never)]
fn title_model_row(s: &dyn SettingsHost, ops: &dyn RoleRowOps, p: &Pal) -> El {
    role_model_row_inner(
        s,
        ops,
        p,
        RoleRowSpec {
            agent_id: "title",
            target: "settings-title-model",
            title: t!("settings.models.titleModel.title"),
            description: t!("settings.models.titleModel.description"),
            clamp_description: false,
            default_label: t!("settings.models.titleModel.automatic"),
            select_label: Cow::Borrowed(t!("settings.models.titleModel.title")),
            reset_label: Cow::Borrowed(t!("settings.models.titleModel.resetLabel")),
        },
    )
}

#[inline(never)]
fn title_model_section_inner(s: &dyn SettingsHost, ops: &dyn RoleRowOps, p: &Pal) -> El {
    col()
        .key("settings-models-preferences")
        .w_full()
        .mb(12.0)
        .child(list_op(p, "settings-models-title-model-list", vec![title_model_row(s, ops, p)]))
}

/// Fallback title generation card on Settings > Models while the Model roles experiment is off
/// (`TitleModelPreference`, `roles.tsx`).
#[inline]
pub fn title_model_section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")] { split_bridge::title_model_section(s, p) }
    #[cfg(not(target_arch = "wasm32"))] { title_model_section_inner(s, s, p) }
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn title_model_section_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return el() };
    title_model_section_inner(s, &WasmRoleRowOps::<H> { host, _marker: PhantomData }, p)
}

fn subagent_title(entry: &SubagentEntry) -> &str {
    match entry.builtin {
        Some(b) => b.title(),
        None => entry.id.as_str(),
    }
}

fn subagent_description(entry: &SubagentEntry) -> &str {
    if let Some(desc) = entry.description.as_deref().filter(|d| !d.is_empty()) {
        return desc;
    }
    match entry.builtin {
        Some(b) => b.description(),
        None => t!("settings.roles.subagent.custom.description"),
    }
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn RoleRowOps, p: &Pal) -> El {
    let subagents = roles_subagents_op(s);
    let mut body = col().key("settings-roles").w_full().gap(32.0);
    if !subagents.is_empty() {
        let rows: Vec<El> = subagents
            .iter()
            .map(|entry| {
                let name = subagent_title(entry);
                let description = subagent_description(entry);
                let select_label = t!("settings.roles.subagent.selectLabel", agent = name);
                let reset_label = t!("settings.roles.subagent.resetLabel", agent = name);
                with_prefixed_key("settings-subagent-model-", &entry.id, |target| {
                    role_model_row_inner(
                        s,
                        ops,
                        p,
                        RoleRowSpec {
                            agent_id: entry.id.as_str(),
                            target,
                            title: name,
                            description,
                            clamp_description: entry.builtin.is_none(),
                            default_label: t!("settings.roles.sameAsSession"),
                            select_label: Cow::Owned(select_label),
                            reset_label: Cow::Owned(reset_label),
                        },
                    )
                })
            })
            .collect();
        body = body.child(section_op(p, "settings-roles-subagents", Some(t!("settings.roles.section.subagents")), list_op(p, "settings-roles-subagents-list", rows)));
    }
    body = body.child(section_op(p, "settings-roles-background", Some(t!("settings.roles.section.background")), list_op(p, "settings-roles-background-list", vec![title_model_row(s, ops, p)])));
    let header = col().w_full().gap(20.0).child(header_with_op(p, t!("settings.models.title"), t!("settings.roles.description"), ops.switcher(p))).children(ops.subtabs(p));
    page_with_op(p, "settings-roles-page", header, body, true)
}

/// Settings > Roles (`SettingsRoles`, `roles.tsx`): subagents section + background tasks section.
#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")] { split_bridge::roles_view(s, p) }
    #[cfg(not(target_arch = "wasm32"))] { view_inner(s, s, p) }
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return el() };
    view_inner(s, &WasmRoleRowOps::<H> { host, _marker: PhantomData }, p)
}
