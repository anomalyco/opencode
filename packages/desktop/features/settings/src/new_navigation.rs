//! Navigation settings (Tabs or the Sidebar list)
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use serde_json::{Value, json};

use crate::prefs::named_enum;
use crate::row_layout::RowLayout;

named_enum! {
    NavMode {
        Tabs => "tabs", "navigation.setting.mode.tabs",
        Sessions => "sessions", "rune.navigation.mode.sidebar",
    } default Tabs
}

named_enum! {
    /// How the Sidebar orders its sessions: Recent lists every session, newest first, under the
    /// List options; Manual lists the open tabs in the order a person drags them into.
    SidebarSort {
        Recent => "recent", "rune.navigation.sort.recent",
        Manual => "manual", "rune.navigation.sort.manual",
    } default Recent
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
    /// The Group by choices the sidebar offers: status, project, or no grouping.
    pub fn for_servers(_servers: usize) -> Vec<Self> {
        vec![Self::None, Self::Status, Self::Project]
    }

    /// Grouping the list uses: Status and Project group; any other saved choice reads as None.
    pub fn effective(self, _servers: usize) -> Self {
        match self {
            Self::Status | Self::Project => self,
            Self::None | Self::Server | Self::Date => Self::None,
        }
    }
}

named_enum! {
    /// How the Sidebar sorted by Manual groups the open tabs no section holds.
    ManualGroupBy {
        None => "none", "rune.navigation.manualGroupBy.none",
        Project => "project", "navigation.setting.groupBy.project",
    } default None
}

/// How many root sessions an expanded project group previews in the Sidebar list. `All`
/// preserves the existing full expansion. Labels reuse the official localized `Sessions to show`
/// labels (`All`, plus the digits), so no new rune-locale strings need translation sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectSessionLimit {
    All,
    Five,
    Ten,
    Fifteen,
}

impl ProjectSessionLimit {
    pub const ALL: [Self; 4] = [Self::All, Self::Five, Self::Ten, Self::Fifteen];

    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Five => "5",
            Self::Ten => "10",
            Self::Fifteen => "15",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => opencode_i18n::t!("navigation.setting.show.all"),
            Self::Five => "5",
            Self::Ten => "10",
            Self::Fifteen => "15",
        }
    }

    pub fn parse(v: Option<&str>) -> Self {
        Self::ALL.into_iter().find(|option| Some(option.name()) == v).unwrap_or_default()
    }

    pub fn rows(self) -> Option<usize> {
        match self {
            Self::All => None,
            Self::Five => Some(5),
            Self::Ten => Some(10),
            Self::Fifteen => Some(15),
        }
    }
}

impl Default for ProjectSessionLimit {
    fn default() -> Self {
        Self::All
    }
}

named_enum! {
    RowDetails {
        Compact => "compact", "navigation.setting.rowDetails.compact",
        Detailed => "detailed", "navigation.setting.rowDetails.detailed",
        Custom => "custom", "navigation.setting.rowDetails.custom",
    } default Compact
}

named_enum! {
    RowAction {
        Pin => "pin", "navigation.rowAction.pin",
        MarkRead => "markRead", "navigation.rowAction.markRead",
        HideUntilReply => "hideUntilReply", "rune.navigation.rowAction.hide",
    } optional
}

named_enum! {
    /// What the Hide quick action does: ask each time, or always the one picked (`hide:<name>`).
    HideAction {
        Ask => "ask", "rune.navigation.hide.ask",
        Hour => "1h", "rune.navigation.hide.1h",
        FourHours => "4h", "rune.navigation.hide.4h",
        Day => "1d", "rune.navigation.hide.1d",
        Week => "1w", "rune.navigation.hide.1w",
        Reply => "reply", "rune.navigation.hide.reply",
        Forever => "forever", "rune.navigation.hide.forever",
    } default Ask
}

/// A saved row action: Archive, since replaced by Hide, becomes Hide.
fn saved_row_action(name: &str) -> Option<RowAction> {
    if name == "archive" { Some(RowAction::HideUntilReply) } else { RowAction::parse(name) }
}

/// Normalizes row actions to canonical `ROW_ACTIONS` order, deduplicated (`settings/model.tsx:420`).
pub fn normalize_row_actions(actions: &[RowAction]) -> Vec<RowAction> {
    RowAction::ALL.into_iter().filter(|a| actions.contains(a)).collect()
}

/// Toggles `action` in `list`, preserving canonical `ROW_ACTIONS` order (`row-actions.tsx:8-14`).
pub fn toggle_row_action(list: &[RowAction], action: RowAction, on: bool) -> Vec<RowAction> {
    if list.contains(&action) == on {
        return list.to_vec();
    }
    if !on {
        return list.iter().copied().filter(|&a| a != action).collect();
    }
    RowAction::ALL.into_iter().filter(|&a| a == action || list.contains(&a)).collect()
}

/// Persisted under `settings.v3` -> `navigation` (`NavigationSettings`, `model.ts:81-109`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationSettings {
    pub mode: NavMode,
    /// Only read in Sidebar mode; Tabs are always at the top.
    pub sidebar_sort: SidebarSort,
    pub group_by: GroupBy,
    pub manual_group_by: ManualGroupBy,
    /// Experimental › Sidebar needs attention only: under `GroupBy::Status`, group only
    /// questions and approvals in the top section (`Needs attention`) and keep unread/failed
    /// sessions in `Recent` in recency order.
    pub needs_attention_only: bool,
    pub row_details: RowDetails,
    pub row_layout: Option<RowLayout>,
    /// Each row's second line names its project.
    pub show_project: bool,
    /// Each row's second line names its server, once more than one is connected.
    pub show_server: bool,
    /// Each row's first line shows how long ago the session last changed.
    pub show_time: bool,
    /// A folded section's or group's header counts the sessions in it.
    pub show_count: bool,
    /// Root sessions an expanded Group by Project group previews before Show more.
    pub project_session_limit: ProjectSessionLimit,
    pub row_actions: Vec<RowAction>,
    pub hide_action: HideAction,
    /// Always off: the menu doesn't offer subagents, so a saved value is ignored.
    pub subagents: bool,
    /// Archived sessions and the running shelf are always off: the menu doesn't offer them.
    pub archived: bool,
    pub running_at_bottom: bool,
}

/// Desktop defaults to Tabs, matching `TabLayout::Horizontal`; the Sidebar defaults to Recent.
impl Default for NavigationSettings {
    fn default() -> Self {
        Self {
            mode: NavMode::Tabs,
            sidebar_sort: SidebarSort::Recent,
            group_by: GroupBy::None,
            manual_group_by: ManualGroupBy::None,
            needs_attention_only: false,
            row_details: RowDetails::Compact,
            row_layout: None,
            show_project: false,
            show_server: false,
            show_time: false,
            show_count: true,
            project_session_limit: ProjectSessionLimit::All,
            row_actions: Vec::new(),
            hide_action: HideAction::Ask,
            subagents: false,
            archived: false,
            running_at_bottom: false,
        }
    }
}

impl NavigationSettings {
    /// The Sidebar sorted by Recent: every session, with the List options.
    pub fn recent_list(&self) -> bool {
        self.mode == NavMode::Sessions && self.sidebar_sort == SidebarSort::Recent
    }

    /// The Sidebar sorted by Manual: the open tabs down the side, in their sections.
    pub fn manual_list(&self) -> bool {
        self.mode == NavMode::Sessions && self.sidebar_sort == SidebarSort::Manual
    }

    /// Running sessions move to the tray pinned to the bottom of the sidebar. Off: under Group by
    /// Status, Running is an ordinary section between Unread and Recent.
    pub fn running_tray(&self) -> bool {
        self.running_at_bottom
    }

    /// Time needs the multi-line layout; Project and Server alone fit the compact row's second
    /// line. Title and time read first, then project, then server.
    pub fn shown_layout(&self) -> Option<RowLayout> {
        use crate::row_layout::RowItem;
        if !self.show_time {
            return None;
        }
        let on = |item| match item {
            RowItem::Time => self.show_time,
            RowItem::ProjectName => self.show_project,
            RowItem::Server => self.show_server,
            _ => false,
        };
        let pick = |items: &[RowItem]| items.iter().copied().filter(|&i| on(i)).collect::<Vec<_>>();
        Some(RowLayout {
            line1: std::iter::once(RowItem::Title).chain(pick(&[RowItem::Time])).collect(),
            line2: pick(&[RowItem::ProjectName]),
            line3: pick(&[RowItem::Server]),
            hidden: RowItem::ALL.into_iter().filter(|&i| i != RowItem::Title && !on(i)).collect(),
            ..RowLayout::default_custom()
        })
    }

    #[allow(dead_code)]
    fn legacy_layout(&self) -> Option<RowLayout> {
        match self.row_details {
            RowDetails::Compact => None,
            RowDetails::Detailed => Some(RowLayout::default()),
            RowDetails::Custom => Some(self.row_layout.clone().unwrap_or_else(RowLayout::default_custom)),
        }
    }

    pub fn to_json(&self) -> Value {
        let actions: Vec<&str> = normalize_row_actions(&self.row_actions).into_iter().map(RowAction::name).collect();
        let mut obj = json!({
            "mode": self.mode.name(),
            "sidebarSort": self.sidebar_sort.name(),
            "groupBy": self.group_by.name(),
            "manualGroupBy": self.manual_group_by.name(),
            "needsAttentionOnly": self.needs_attention_only,
            "rowDetails": self.row_details.name(),
            "showProject": self.show_project,
            "showServer": self.show_server,
            "showTime": self.show_time,
            "showCount": self.show_count,
            "projectSessionLimit": self.project_session_limit.name(),
            "rowActions": actions,
            "hideAction": self.hide_action.name(),
            "subagents": self.subagents,
        });
        if let Some(layout) = &self.row_layout {
            obj["rowLayout"] = layout.to_json();
        }
        obj
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        // Pre-#71934 builds persisted `enabled: false` alongside opt-in defaults
        // (`mode: "sessions"`, `tabPosition: "side"`); treat those as unopted-in defaults.
        if !v.is_object() || v["enabled"].as_bool() == Some(false) {
            return d;
        }
        let actions = v["rowActions"]
            .as_array()
            .map(|a| normalize_row_actions(&a.iter().filter_map(|x| saved_row_action(x.as_str()?)).collect::<Vec<_>>()))
            .unwrap_or(d.row_actions);
        // Side tabs were Tabs at the side; they're now the Sidebar sorted by Manual.
        let side_tabs = v["mode"].as_str() == Some("tabs") && v["tabPosition"].as_str() == Some("side");
        Self {
            mode: if side_tabs { NavMode::Sessions } else { NavMode::parse(v["mode"].as_str()) },
            sidebar_sort: if side_tabs { SidebarSort::Manual } else { SidebarSort::parse(v["sidebarSort"].as_str()) },
            group_by: GroupBy::parse(v["groupBy"].as_str()),
            manual_group_by: ManualGroupBy::parse(v["manualGroupBy"].as_str()),
            needs_attention_only: v["needsAttentionOnly"].as_bool().unwrap_or(d.needs_attention_only),
            row_details: RowDetails::parse(v["rowDetails"].as_str()),
            show_project: v["showProject"].as_bool().unwrap_or(d.show_project),
            show_server: v["showServer"].as_bool().unwrap_or(d.show_server),
            show_time: v["showTime"].as_bool().unwrap_or(d.show_time),
            show_count: v["showCount"].as_bool().unwrap_or(d.show_count),
            project_session_limit: ProjectSessionLimit::parse(v["projectSessionLimit"].as_str()),
            row_layout: RowLayout::from_json(&v["rowLayout"]),
            row_actions: actions,
            hide_action: HideAction::parse(v["hideAction"].as_str()),
            subagents: false,
            archived: false,
            running_at_bottom: false,
        }
    }
}
