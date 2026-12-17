//! Navigation settings and effective contracts shared by Settings and the shell
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use opencode_i18n::t;
use serde_json::{Map, Value, json};

use crate::prefs::named_enum;
use crate::row_layout::RowLayout;

/// Whether this build shows the sidebar's options menu while New navigation is off (local, dev
/// and PR builds). Elsewhere the off sidebar stays its plain list: pinned sessions, then the rest.
pub fn options_available() -> bool {
    let channel = crate::build_channel();
    matches!(channel, "local" | "dev") || channel.starts_with("pr-")
}

/// Explicit opt-in key inside the navigation object; distinct from the legacy `enabled` key.
/// Absent means follow the channel default: on for local/dev, off for PR/stable/other.
pub const EXPERIMENTAL_ENABLED_KEY: &str = "experimentalEnabled";

/// Channel default when `experimentalEnabled` is absent: local/dev only.
fn default_enabled() -> bool {
    matches!(crate::build_channel(), "local" | "dev")
}

named_enum! {
    NavMode {
        Tabs => "tabs", "navigation.setting.mode.tabs",
        Sessions => "sessions", "rune.navigation.mode.sidebar",
    } default Tabs
}

named_enum! {
    TabPosition {
        Top => "top", "navigation.setting.tabPosition.top",
        Side => "side", "navigation.setting.tabPosition.side",
    } default Top
}

named_enum! {
    /// Persisted `groupBy`; legacy `"manual"` maps to `None` (`settings/model.tsx:416`).
    GroupBy {
        None => "none", "navigation.setting.groupBy.none",
        Status => "status", "navigation.setting.groupBy.status",
        Project => "project", "navigation.setting.groupBy.project",
        Server => "server", "navigation.setting.groupBy.server",
        Date => "date", "navigation.setting.groupBy.date",
    } default None
}

impl GroupBy {
    /// Group by choices to offer: Server only once there are two servers (`groupBysFor`, `opencode#69103`).
    pub fn for_servers(servers: usize) -> Vec<Self> {
        if servers > 1 { Self::ALL.to_vec() } else { vec![Self::None, Self::Status, Self::Project, Self::Date] }
    }

    /// Server with one server reads as None, while the saved choice returns with a second server.
    pub fn effective(self, servers: usize) -> Self {
        if self == Self::Server && servers < 2 { Self::None } else { self }
    }
}

named_enum! {
    RowDetails {
        Compact => "compact", "navigation.setting.rowDetails.compact",
        Detailed => "detailed", "navigation.setting.rowDetails.detailed",
        Custom => "custom", "navigation.setting.rowDetails.custom",
    } default Compact
}

/// The days a Custom window can reach back, and its default (`SHOW_DAYS`, `opencode#69404`).
pub const SHOW_DAYS_MIN: u16 = 1;
pub const SHOW_DAYS_MAX: u16 = 365;
pub const SHOW_DAYS_DEFAULT: u16 = 14;

pub fn clamp_show_days(days: i64) -> u16 {
    days.clamp(i64::from(SHOW_DAYS_MIN), i64::from(SHOW_DAYS_MAX)) as u16
}

fn parse_show_days(v: &Value) -> u16 {
    if let Some(n) = v.as_i64() {
        return clamp_show_days(n);
    }
    if let Some(f) = v.as_f64().filter(|x| x.is_finite()) {
        return clamp_show_days(f.round() as i64);
    }
    SHOW_DAYS_DEFAULT
}

named_enum! {
    /// Persisted `show`; legacy count values (`"5"`, `"10"`, `"30"`) read as `Week`.
    ShowWindow {
        Day => "day", "navigation.setting.show.day",
        Week => "week", "navigation.setting.show.week",
        Month => "month", "navigation.setting.show.month",
        All => "all", "navigation.setting.show.all",
        Custom => "custom", "navigation.setting.show.custom",
    } default Week
}

impl ShowWindow {
    /// Names Custom as `Last N days` in the List options menu.
    pub fn menu_label(self, show_days: u16) -> String {
        if self == Self::Custom {
            t!("navigation.setting.show.days", count = show_days)
        } else {
            self.label().to_owned()
        }
    }

    /// Look-back in days when enabled; `None` for All.
    pub fn days(self, show_days: u16) -> Option<i64> {
        match self {
            Self::Day => Some(1),
            Self::Week => Some(7),
            Self::Month => Some(30),
            Self::Custom => Some(i64::from(clamp_show_days(i64::from(show_days)))),
            Self::All => None,
        }
    }
}

named_enum! {
    RowAction {
        Archive => "archive", "navigation.rowAction.archive",
        Pin => "pin", "navigation.rowAction.pin",
        MarkRead => "markRead", "navigation.rowAction.markRead",
        HideUntilReply => "hideUntilReply", "navigation.rowAction.hideUntilReply",
    } optional
}

impl RowAction {
    /// Enabled canonical order: Mark read, Hide until reply, Pin, Archive.
    pub const CANONICAL: [Self; 4] = [Self::MarkRead, Self::HideUntilReply, Self::Pin, Self::Archive];

    /// Canonical order while enabled; existing production order while off.
    pub fn display_order(enabled: bool) -> &'static [Self] {
        if enabled { &Self::CANONICAL } else { &Self::ALL }
    }
}

/// Normalizes row actions to canonical enabled order, deduplicated (`settings/model.tsx:420`).
pub fn normalize_row_actions(actions: &[RowAction]) -> Vec<RowAction> {
    RowAction::CANONICAL.into_iter().filter(|a| actions.contains(a)).collect()
}

/// Toggles `action` in `list`, preserving the display order for `enabled`
/// (`row-actions.tsx:8-14`). Off keeps the existing production order.
pub fn toggle_row_action_for(list: &[RowAction], action: RowAction, on: bool, enabled: bool) -> Vec<RowAction> {
    if list.contains(&action) == on {
        return list.to_vec();
    }
    let next: Vec<RowAction> = if on {
        list.iter().copied().chain(std::iter::once(action)).collect()
    } else {
        list.iter().copied().filter(|&a| a != action).collect()
    };
    RowAction::display_order(enabled).iter().copied().filter(|a| next.contains(a)).collect()
}

named_enum! {
    AutoArchive {
        Never => "never", "navigation.setting.autoArchive.never",
        Days7 => "7", "navigation.setting.autoArchive.7",
        Days30 => "30", "navigation.setting.autoArchive.30",
    } default Never
}

/// Persisted under `settings.v3` -> `navigation`.
///
/// Active fields always hold the behavior in force. Legacy-object `dormant` preferences stay parked
/// while off or channel-default on; explicit toggling swaps active and dormant choices.
#[derive(Clone, Debug, PartialEq)]
pub struct NavigationSettings {
    /// Effective opt-in: stored `experimentalEnabled` when explicit, else the channel default.
    pub enabled: bool,
    /// Whether `experimentalEnabled` is explicit and must be persisted; implied channel defaults
    /// are omitted from serialization.
    enabled_explicit: bool,
    /// Preserved profile seed marker; an existing saved object without it reads as seeded.
    pub seeded: bool,
    /// Legacy experiment `enabled` value, preserved but never treated as the new opt-in.
    pub legacy_enabled: Option<bool>,
    /// Parked inactive legacy preferences while a legacy-off profile is off, or production choices
    /// while it is on.
    pub dormant: Option<Box<Value>>,
    pub mode: NavMode,
    pub tab_position: TabPosition,
    pub group_by: GroupBy,
    pub row_details: RowDetails,
    pub row_layout: Option<RowLayout>,
    pub show: ShowWindow,
    pub show_days: u16,
    pub show_project: bool,
    pub show_server: bool,
    pub row_actions: Vec<RowAction>,
    pub subagents: bool,
    pub archived: bool,
    pub running_at_bottom: bool,
    pub auto_archive: AutoArchive,
}

/// Existing production layout defaults: Top tabs, compact rows, no grouping, All sessions, Pin on
/// hover. The experiment opt-in follows the channel default.
impl Default for NavigationSettings {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            enabled_explicit: false,
            seeded: false,
            legacy_enabled: None,
            dormant: None,
            mode: NavMode::Tabs,
            tab_position: TabPosition::Top,
            group_by: GroupBy::None,
            row_details: RowDetails::Compact,
            row_layout: None,
            show: ShowWindow::All,
            show_days: SHOW_DAYS_DEFAULT,
            show_project: false,
            show_server: false,
            row_actions: vec![RowAction::Pin],
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::Never,
        }
    }
}

fn put(obj: &mut Map<String, Value>, key: &'static str, value: Option<Value>) {
    if let Some(value) = value {
        obj.insert(key.to_owned(), value);
    } else {
        obj.remove(key);
    }
}

impl NavigationSettings {
    fn write_preferences(&self, obj: &mut Map<String, Value>) {
        let actions: Vec<&str> = self.row_actions.iter().map(|a| a.name()).collect();
        put(obj, "mode", Some(json!(self.mode.name())));
        put(obj, "tabPosition", Some(json!(self.tab_position.name())));
        put(obj, "groupBy", Some(json!(self.group_by.name())));
        put(obj, "rowDetails", Some(json!(self.row_details.name())));
        put(obj, "show", Some(json!(self.show.name())));
        put(obj, "showDays", Some(json!(self.show_days)));
        put(obj, "showProject", Some(json!(self.show_project)));
        put(obj, "showServer", Some(json!(self.show_server)));
        put(obj, "rowActions", Some(json!(actions)));
        put(obj, "subagents", Some(json!(self.subagents)));
        put(obj, "archived", Some(json!(self.archived)));
        put(obj, "runningAtBottom", Some(json!(self.running_at_bottom)));
        put(obj, "autoArchive", Some(json!(self.auto_archive.name())));
        put(obj, "rowLayout", self.row_layout.as_ref().map(RowLayout::to_json));
    }

    fn write_json(&self, obj: &mut Map<String, Value>) {
        self.write_preferences(obj);
        put(obj, EXPERIMENTAL_ENABLED_KEY, self.enabled_explicit.then(|| json!(self.enabled)));
        put(obj, "seeded", Some(json!(self.seeded)));
        put(obj, "enabled", self.legacy_enabled.map(|enabled| json!(enabled)));
        put(obj, "dormant", self.dormant.as_ref().map(|dormant| (**dormant).clone()));
    }

    fn preferences_json(&self) -> Value {
        let mut obj = Map::new();
        self.write_preferences(&mut obj);
        Value::Object(obj)
    }

    /// Applies the typed fields to an existing raw object, preserving unknown keys and explicitly
    /// removing owned optional keys that are absent (cleared `rowLayout`, implied opt-in, etc.).
    pub(crate) fn merge_json(&self, existing: Option<&Map<String, Value>>) -> Value {
        let mut obj = existing.cloned().unwrap_or_default();
        self.write_json(&mut obj);
        Value::Object(obj)
    }

    fn load_preferences(&mut self, v: &Value) {
        let d = Self::default();
        self.mode = NavMode::parse(v["mode"].as_str());
        self.tab_position = TabPosition::parse(v["tabPosition"].as_str());
        self.group_by = GroupBy::parse(v["groupBy"].as_str());
        self.row_details = RowDetails::parse(v["rowDetails"].as_str());
        self.row_layout = RowLayout::from_json(&v["rowLayout"]);
        self.show = match v.get("show").and_then(Value::as_str) {
            Some(name) => ShowWindow::parse(Some(name)),
            None => d.show,
        };
        self.show_days = parse_show_days(&v["showDays"]);
        self.show_project = v["showProject"].as_bool().unwrap_or(d.show_project);
        self.show_server = v["showServer"].as_bool().unwrap_or(d.show_server);
        self.row_actions = match v.get("rowActions").and_then(Value::as_array) {
            Some(arr) => arr.iter().filter_map(|x| RowAction::parse(x.as_str()?)).collect::<Vec<_>>(),
            None => d.row_actions,
        };
        self.subagents = v["subagents"].as_bool().unwrap_or(d.subagents);
        self.archived = v["archived"].as_bool().unwrap_or(d.archived);
        self.running_at_bottom = v["runningAtBottom"].as_bool().unwrap_or(d.running_at_bottom);
        self.auto_archive = AutoArchive::parse(v["autoArchive"].as_str());
    }

    /// Stores an explicit opt-in/out. Legacy experiment-off profiles swap active production and
    /// dormant experimental choices only when moving between production and explicit-experimental
    /// state; leaving an implied channel-default on keeps production choices active.
    pub fn set_enabled(&mut self, enabled: bool) {
        let active_is_experimental = self.enabled_explicit && self.enabled;
        if self.legacy_enabled == Some(false)
            && active_is_experimental != enabled
            && let Some(dormant) = self.dormant.take()
        {
            let active = self.preferences_json();
            self.load_preferences(&dormant);
            self.dormant = Some(Box::new(active));
        }
        self.enabled = enabled;
        self.enabled_explicit = true;
        if enabled {
            self.seeded = true;
        }
    }

    /// Full grouping while enabled; while off preserves the existing channel-gated behavior.
    pub fn effective_group_by(&self, servers: usize) -> GroupBy {
        if self.enabled {
            return self.group_by.effective(servers);
        }
        if options_available() && self.group_by == GroupBy::Status { GroupBy::Status } else { GroupBy::None }
    }

    pub fn effective_show(&self) -> ShowWindow {
        if self.enabled { self.show } else { ShowWindow::All }
    }

    pub fn effective_show_days(&self) -> u16 {
        clamp_show_days(i64::from(self.show_days))
    }

    pub fn show_window_days(&self) -> Option<i64> {
        self.effective_show().days(self.effective_show_days())
    }

    pub fn shown_layout(&self) -> Option<RowLayout> {
        if !self.enabled {
            return None;
        }
        match self.row_details {
            RowDetails::Compact => None,
            RowDetails::Detailed => Some(RowLayout::default()),
            RowDetails::Custom => Some(self.row_layout.clone().unwrap_or_else(RowLayout::default_custom)),
        }
    }

    pub fn effective_row_actions(&self) -> Vec<RowAction> {
        if self.enabled { normalize_row_actions(&self.row_actions) } else { self.row_actions.clone() }
    }

    pub fn effective_subagents(&self) -> bool {
        self.enabled && self.subagents
    }

    pub fn effective_archived(&self) -> bool {
        self.enabled && self.archived
    }

    pub fn effective_running_at_bottom(&self) -> bool {
        self.enabled && self.running_at_bottom
    }

    pub fn effective_show_project(&self) -> bool {
        (self.enabled || options_available()) && self.show_project
    }

    pub fn effective_show_server(&self) -> bool {
        (self.enabled || options_available()) && self.show_server
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        self.write_json(&mut obj);
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Self {
        if !v.is_object() {
            return Self::default();
        }
        let explicit = v.get(EXPERIMENTAL_ENABLED_KEY).and_then(Value::as_bool);
        let mut settings = Self {
            enabled: explicit.unwrap_or_else(default_enabled),
            enabled_explicit: explicit.is_some(),
            seeded: v.get("seeded").and_then(Value::as_bool).unwrap_or(true),
            legacy_enabled: v.get("enabled").and_then(Value::as_bool),
            dormant: v.get("dormant").filter(|d| d.is_object()).cloned().map(Box::new),
            ..Self::default()
        };
        settings.load_preferences(v);
        // First upgrade of a legacy experiment-off object: park its stored choices under `dormant`
        // and keep active raw fields at production defaults unless explicitly opted in.
        if settings.legacy_enabled == Some(false) && settings.dormant.is_none() {
            if settings.enabled_explicit && settings.enabled {
                settings.dormant = Some(Box::new(Self::default().preferences_json()));
            } else {
                let dormant = settings.preferences_json();
                settings = Self {
                    enabled: settings.enabled,
                    enabled_explicit: settings.enabled_explicit,
                    seeded: settings.seeded,
                    legacy_enabled: settings.legacy_enabled,
                    dormant: Some(Box::new(dormant)),
                    ..Self::default()
                };
            }
        }
        settings
    }
}
