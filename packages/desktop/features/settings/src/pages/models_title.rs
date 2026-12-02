//! Settings > Models > Title generation model (`packages/app/src/settings/models/title-model.ts`,
//! `models.tsx`, `opencode#67747`): reads and writes global config `agents.title.model` via
//! `GET /api/config` and `PATCH /api/experimental/config`, letting the user choose any connected
//! model (including ones hidden from the primary coding picker) with an optional effort variant,
//! or reset back to Automatic (`null`).

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::model::Model;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Align, Color, El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::pages::models::POPULAR;

const CTRL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

/// Parsed `providerID/modelID[#variant]` reference (`TitleModelRef`, `title-model.ts:16-20`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleModelRef {
    pub provider_id: String,
    pub model_id: String,
    pub variant: Option<String>,
}

/// Parses `provider/model` or `provider/model#variant` (`parseTitleModelRef`, `title-model.ts:38-56`).
pub fn parse_title_model_ref(raw: &str) -> Option<TitleModelRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (provider_id, rest) = trimmed.split_once('/')?;
    if provider_id.is_empty() || rest.is_empty() {
        return None;
    }
    let (model_id, variant) = match rest.split_once('#') {
        Some((m, v)) => (m, (!v.is_empty()).then(|| v.to_owned())),
        None => (rest, None),
    };
    if model_id.is_empty() {
        return None;
    }
    Some(TitleModelRef {
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        variant,
    })
}

/// Formats a config `agents.title.model` value (string or `{ providerID, model, variant? }`)
/// into the canonical string form (`formatConfigModelSelection`, `title-model.ts:22-28`).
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

/// Extracts the latest global-document `agents.title.model` from `GET /api/config` entries
/// (`extractGlobalTitleModel`, `title-model.ts:30-36`).
pub fn extract_global_title_model(entries: &[Value]) -> String {
    let end = entries.iter().position(|e| e["type"] == "directory").unwrap_or(entries.len());
    entries[..end]
        .iter()
        .filter(|e| e["type"] == "document")
        .filter_map(|e| e["info"]["agents"]["title"].get("model"))
        .next_back()
        .map(format_config_value)
        .unwrap_or_default()
}

/// Per-server cached value of `agents.title.model` for Settings > Models.
#[derive(Default)]
pub struct State {
    pub values: HashMap<ServerKey, String>,
}

impl State {
    pub fn current(&self, server: &ServerKey) -> &str {
        self.values.get(server).map_or("", String::as_str)
    }
}

/// Reads `GET /api/config` for the selected server to populate the Title generation model row.
pub fn load(s: &mut dyn SettingsHost) {
    let key = s.settings_pages().server.key.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::LoadTitleModel { key },
    });
}

/// Optimistically sets `agents.title.model` on the selected server and writes `PATCH /api/experimental/config`.
pub fn select(s: &mut dyn SettingsHost, value: String) {
    let key = s.settings_pages().server.key.clone();
    let previous = s
        .settings_pages_mut()
        .title_model
        .values
        .insert(key.clone(), value.clone())
        .unwrap_or_default();
    if previous == value {
        return;
    }
    s.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::SetTitleModel { key, value, previous },
    });
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn build_menu(s: &dyn SettingsHost) -> Menu {
    let server = &s.settings_pages().server.key;
    let current = s.settings_pages().title_model.current(server).to_owned();
    let mut menu = Menu::new(t!("settings.models.titleModel.title"))
        .align(Align::End)
        .gap(4.0)
        .item(Item::new("", t!("settings.models.titleModel.automatic")).checked(current.is_empty()));

    // Allow picking any connected model for title generation, even ones hidden from the primary coding picker.
    let mut models: Vec<&Model> = s.models().iter().filter(|m| m.speed.is_none()).collect();
    let rank = |m: &Model| match POPULAR.iter().position(|p| *p == m.provider) {
        Some(at) => (at, String::new()),
        None => (POPULAR.len(), m.group.to_lowercase()),
    };
    models.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| rune::text::compare_names(&a.name, &b.name)));
    if models.is_empty() {
        return menu;
    }

    let mut groups: Vec<(String, Vec<&Model>)> = Vec::new();
    for m in models {
        match groups.last_mut() {
            Some((p, list)) if *p == m.provider => list.push(m),
            _ => groups.push((m.provider.clone(), vec![m])),
        }
    }

    for (provider, items) in groups {
        let group_label = items.first().map_or_else(|| provider.clone(), |m| m.group.clone());
        let mut sub = Menu::new(group_label.clone());
        for m in items {
            let base = format!("{}/{}", m.provider, m.id);
            if m.variants.is_empty() {
                let checked = current == base;
                sub = sub.item(Item::new(base, m.name.clone()).checked(checked));
            } else {
                let mut vsub = Menu::new(m.name.clone())
                    .item(Item::new(base.clone(), t!("settings.models.titleModel.automatic")).checked(current == base));
                for v in &m.variants {
                    let full = format!("{base}#{v}");
                    let checked = current == full;
                    vsub = vsub.item(Item::new(full, capitalize(v)).checked(checked));
                }
                sub = sub.submenu(format!("title-model-sub-{base}"), m.name.clone(), vsub);
            }
        }
        menu = menu.submenu(format!("title-model-prov-{provider}"), group_label, sub);
    }
    menu
}

/// Top card on Settings > Models (`.settings-models-preferences`, `models.tsx:268-304`).
pub fn section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let server = &s.settings_pages().server.key;
    let current = s.settings_pages().title_model.current(server).to_owned();
    let parsed = parse_title_model_ref(&current);
    let selected = parsed.as_ref().and_then(|r| {
        s.models()
            .iter()
            .find(|m| m.speed.is_none() && m.provider == r.provider_id && m.id == r.model_id)
    });
    let label_text = if current.is_empty() {
        t!("settings.models.titleModel.automatic").to_owned()
    } else if let Some(m) = selected {
        m.name.clone()
    } else {
        current.clone()
    };

    const ANCHOR: &str = "settings-title-model";
    let menu_open = s.popup().open_at(ANCHOR);
    let mut trigger_label = row().center_y().gap(4.0).shrink().min_w(0.0);
    if let Some(m) = selected {
        trigger_label = trigger_label
            .child(text(m.group.clone()).font(CTRL).color(p.faint).truncate())
            .child(text("/").font(CTRL).color(p.faint));
    }
    trigger_label = trigger_label.child(text(label_text).font(CTRL).color(p.text).truncate());
    if let (Some(_), Some(variant)) = (selected, parsed.as_ref().and_then(|r| r.variant.as_deref())) {
        trigger_label = trigger_label.child(text(capitalize(variant)).font(CTRL).color(p.faint).ml(4.0));
    }

    let trigger = row()
        .key(ANCHOR)
        .role("button")
        .label_static(t!("settings.models.titleModel.title"))
        .expanded(menu_open)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if menu_open { p.pressed } else { Color::TRANSPARENT })
        .hover(if menu_open { p.pressed } else { p.layer2 })
        .press(p.pressed)
        .menu_button(ANCHOR, |s: &mut H, tx: &mut Tx| {
            let menu = build_menu(s);
            popup::open(s, menu, ANCHOR, tx, |s: &mut H, picked, tx| {
                if let Some(val) = picked {
                    tx.instant();
                    select(s, val.to_owned());
                }
            });
        })
        .child(trigger_label)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));

    let reset = (!current.is_empty()).then(|| {
        row()
            .key("settings-title-model-reset")
            .role("button")
            .label_static(t!("common.reset"))
            .h(28.0)
            .px(8.0)
            .center_y()
            .radius(6.0)
            .focus_default(p)
            .hover(p.layer2)
            .press(p.pressed)
            .on_press_tx(|s: &mut H, tx: &mut Tx| {
                tx.instant();
                select(s, String::new());
            })
            .child(text(t!("common.reset")).font(CTRL).color(p.muted))
    });

    let control = row()
        .key("settings-models-title-control")
        .center_y()
        .gap(8.0)
        .children(reset)
        .child(trigger);

    let row_el = crate::setting(
        p,
        "settings-title-model",
        t!("settings.models.titleModel.title"),
        t!("settings.models.titleModel.description"),
        control,
    );
    col()
        .key("settings-models-preferences")
        .w_full()
        .mb(12.0)
        .child(crate::list(p, "settings-models-title-model-list", vec![row_el]))
}
