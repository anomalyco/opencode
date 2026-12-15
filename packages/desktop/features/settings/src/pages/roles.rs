//! Settings > Roles (`packages/app/src/settings/roles/agent-models.ts`, `roles.tsx`,
//! `opencode#69420`): reads and writes global config `agents.<id>.model` via `GET /api/config`
//! and `PATCH /api/experimental/config` for subagents (`general`, `explore`, and custom
//! subagents) and background tasks (`title`), plus the fallback Title generation model card on
//! Settings > Models while the Model roles experiment is switched off.

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::json::__serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientStr, StrictLenientString, lenient_arms,
    strict_drain_map, strict_drain_seq, strict_map,
};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Align, Color, El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use super::{header_with, page_with, revealable, section};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::pages::models::group_models;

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

/// Formats a config `agents.<id>.model` value (string or `{ providerID, model, variant? }`)
/// into the canonical string form (`formatConfigModelSelection`, `agent-models.ts`).
fn format_config_value(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.trim().to_owned();
    }
    let Some(obj) = v.as_object() else { return String::new() };
    let (Some(provider), Some(model)) = (obj.get("providerID").and_then(Value::as_str), obj.get("model").and_then(Value::as_str)) else {
        return String::new();
    };
    if provider.is_empty() || model.is_empty() {
        return String::new();
    }
    match obj.get("variant").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(variant) => format!("{provider}/{model}#{variant}"),
        None => format!("{provider}/{model}"),
    }
}

#[derive(Default)]
struct RawAgent {
    model: Option<String>,
    mode: Option<String>,
    description: Option<String>,
    hidden: Option<bool>,
    disabled: bool,
}

/// Extracts global agent model assignments and visible subagents from `GET /api/config` entries,
/// ignoring project-scoped documents (`extractGlobalAgentModels`, `agent-models.ts`).
pub fn extract_global_agent_models(entries: &[Value]) -> Snapshot {
    let end = entries.iter().position(|e| e["type"] == "directory").unwrap_or(entries.len());
    let mut agents: HashMap<String, RawAgent> = HashMap::new();
    for entry in entries[..end].iter().filter(|e| e["type"] == "document") {
        let Some(map) = entry["info"]["agents"].as_object() else { continue };
        for (id, item) in map {
            let cur = agents.entry(id.clone()).or_default();
            if item.get("disabled").and_then(Value::as_bool) == Some(true) {
                cur.disabled = true;
                continue;
            }
            cur.disabled = false;
            let str_of = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
            cur.model = item.get("model").map(format_config_value).or(cur.model.take());
            cur.mode = str_of("mode").or(cur.mode.take());
            cur.description = str_of("description").or(cur.description.take());
            cur.hidden = item.get("hidden").and_then(Value::as_bool).or(cur.hidden);
        }
    }

    build_snapshot(agents)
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
    opencode_kit::json::from_slice::<WireGlobalAgentModels>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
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

fn build_menu(s: &dyn SettingsHost, agent_id: &str, select_label: &str, default_label: &str) -> Menu {
    let server = &s.settings_pages().server.key;
    let current = s.settings_pages().roles.current(server, agent_id).to_owned();
    let mut menu = Menu::new(select_label.to_owned())
        .align(Align::End)
        .gap(4.0)
        .item(Item::new("", default_label.to_owned()).checked(current.is_empty()));

    // Allow picking any connected model for title generation or subagents, even ones hidden from the primary coding picker.
    let groups = group_models(s.models(), "");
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

struct RoleRowSpec {
    agent_id: String,
    target: String,
    title: String,
    description: String,
    clamp_description: bool,
    default_label: String,
    select_label: String,
    reset_label: String,
}

fn role_model_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, spec: RoleRowSpec) -> El {
    let server = &s.settings_pages().server.key;
    let current = s.settings_pages().roles.current(server, &spec.agent_id).to_owned();
    let parsed = parse_agent_model_ref(&current);
    let selected = parsed.as_ref().and_then(|r| {
        s.models()
            .iter()
            .find(|m| m.provider() == r.provider_id && m.id() == r.model_id)
    });
    let label_text = if current.is_empty() {
        spec.default_label.clone()
    } else if let Some(m) = selected {
        m.name.to_string()
    } else {
        current.clone()
    };

    let anchor = spec.target.clone();
    let menu_open = s.popup().open_at(&anchor);
    let mut trigger_label = row().center_y().gap(4.0).shrink().min_w(0.0);
    if let Some(m) = selected {
        trigger_label = trigger_label
            .child(text(m.group.to_string()).font(CTRL).color(p.faint).truncate())
            .child(text("/").font(CTRL).color(p.faint));
    }
    trigger_label = trigger_label.child(text(label_text.clone()).font(CTRL).color(p.text).truncate());
    if let (Some(_), Some(variant)) = (selected, parsed.as_ref().and_then(|r| r.variant.as_deref())) {
        trigger_label = trigger_label.child(text(capitalize(variant)).font(CTRL).color(p.faint).ml(4.0));
    }

    let anchor_open = anchor.clone();
    let agent_id_menu = spec.agent_id.clone();
    let select_label_menu = spec.select_label.clone();
    let default_label_menu = spec.default_label.clone();
    let trigger = row()
        .key(anchor.clone())
        .role("button")
        .label(format!("{}: {label_text}", spec.select_label))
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
        .press(p.pressed)
        .menu_button(anchor, move |s: &mut H, tx: &mut Tx| {
            let menu = build_menu(s, &agent_id_menu, &select_label_menu, &default_label_menu);
            let agent_id = agent_id_menu.clone();
            popup::open(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| {
                if let Some(val) = picked {
                    tx.instant();
                    select(s, agent_id.clone(), val.to_owned());
                }
            });
        })
        .child(trigger_label)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));

    let agent_id_reset = spec.agent_id.clone();
    let reset = (!current.is_empty()).then(|| {
        row()
            .key(format!("{}-reset", spec.target))
            .role("button")
            .label(spec.reset_label)
            .h(28.0)
            .px(8.0)
            .center_y()
            .radius(6.0)
            .focus_default(p)
            .hover(p.layer2)
            .press(p.pressed)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                tx.instant();
                select(s, agent_id_reset.clone(), String::new());
            })
            .child(text(t!("common.reset")).font(CTRL).color(p.muted))
    });

    let mut control = row()
        .key(format!("{}-control", spec.target))
        .min_w(0.0)
        .shrink()
        .center_y()
        .gap(8.0)
        .children(reset)
        .child(trigger);
    if !crate::rows_wrap() {
        control = control.max_w(400.0);
    }

    let row_el = if spec.clamp_description {
        crate::setting_with(
            p,
            &spec.target,
            &spec.title,
            crate::about(p, &spec.description).wrap().max_lines(2),
            control,
            true,
        )
    } else {
        crate::setting(p, &spec.target, &spec.title, &spec.description, control)
    };
    revealable(s, p, &spec.target, 20.0, row_el)
}

fn title_model_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    role_model_row(
        s,
        p,
        RoleRowSpec {
            agent_id: "title".to_owned(),
            target: "settings-title-model".to_owned(),
            title: t!("settings.models.titleModel.title").to_owned(),
            description: t!("settings.models.titleModel.description").to_owned(),
            clamp_description: false,
            default_label: t!("settings.models.titleModel.automatic").to_owned(),
            select_label: t!("settings.models.titleModel.title").to_owned(),
            reset_label: t!("settings.models.titleModel.resetLabel").to_owned(),
        },
    )
}

/// Fallback title generation card on Settings > Models while the Model roles experiment is off
/// (`TitleModelPreference`, `roles.tsx`).
pub fn title_model_section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    col()
        .key("settings-models-preferences")
        .w_full()
        .mb(12.0)
        .child(crate::list(p, "settings-models-title-model-list", vec![title_model_row(s, p)]))
}

fn subagent_title(entry: &SubagentEntry) -> String {
    match entry.builtin {
        Some(b) => b.title().to_owned(),
        None => entry.id.clone(),
    }
}

fn subagent_description(entry: &SubagentEntry) -> String {
    if let Some(desc) = entry.description.as_deref().filter(|d| !d.is_empty()) {
        return desc.to_owned();
    }
    match entry.builtin {
        Some(b) => b.description().to_owned(),
        None => t!("settings.roles.subagent.custom.description").to_owned(),
    }
}

/// Settings > Roles (`SettingsRoles`, `roles.tsx`): subagents section + background tasks section.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let server = &s.settings_pages().server.key;
    let subagents = s.settings_pages().roles.subagents(server);
    let mut body = col().key("settings-roles").w_full().gap(32.0);
    if !subagents.is_empty() {
        let rows: Vec<El> = subagents
            .iter()
            .map(|entry| {
                let name = subagent_title(entry);
                let description = subagent_description(entry);
                let select_label = t!("settings.roles.subagent.selectLabel", agent = name);
                let reset_label = t!("settings.roles.subagent.resetLabel", agent = name);
                role_model_row(
                    s,
                    p,
                    RoleRowSpec {
                        agent_id: entry.id.clone(),
                        target: format!("settings-subagent-model-{}", entry.id),
                        title: name,
                        description,
                        clamp_description: entry.builtin.is_none(),
                        default_label: t!("settings.roles.sameAsSession").to_owned(),
                        select_label,
                        reset_label,
                    },
                )
            })
            .collect();
        body = body.child(section(
            p,
            "settings-roles-subagents",
            Some(t!("settings.roles.section.subagents")),
            crate::list(p, "settings-roles-subagents-list", rows),
        ));
    }
    body = body.child(section(
        p,
        "settings-roles-background",
        Some(t!("settings.roles.section.background")),
        crate::list(p, "settings-roles-background-list", vec![title_model_row(s, p)]),
    ));
    let header = header_with(
        p,
        t!("settings.roles.title"),
        t!("settings.roles.description"),
        super::servers::switcher(s, p),
    );
    page_with(p, "settings-roles-page", header, body, true)
}
