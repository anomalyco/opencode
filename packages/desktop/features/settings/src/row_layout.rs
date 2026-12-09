//! Pure row-layout model and operations for New navigation's Detailed and Custom rows
//! (`packages/app/src/shell/navigation/{model,row-layout}.ts`, `opencode#67795`).

use opencode_i18n::t;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowItem {
    Title,
    Time,
    ProjectName,
    Branch,
    Worktree,
    Server,
    Subagents,
}

impl RowItem {
    pub const ALL: [Self; 7] = [
        Self::Title,
        Self::Time,
        Self::ProjectName,
        Self::Branch,
        Self::Worktree,
        Self::Server,
        Self::Subagents,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Time => "time",
            Self::ProjectName => "projectName",
            Self::Branch => "branch",
            Self::Worktree => "worktree",
            Self::Server => "server",
            Self::Subagents => "subagents",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => t!("navigation.layout.item.title"),
            Self::Time => t!("navigation.layout.item.time"),
            Self::ProjectName => t!("navigation.layout.item.projectName"),
            Self::Branch => t!("navigation.layout.item.branch"),
            Self::Worktree => t!("navigation.layout.item.worktree"),
            Self::Server => t!("navigation.layout.item.server"),
            Self::Subagents => t!("navigation.layout.item.subagents"),
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "title" => Some(Self::Title),
            "time" => Some(Self::Time),
            "projectName" => Some(Self::ProjectName),
            "branch" => Some(Self::Branch),
            "worktree" => Some(Self::Worktree),
            "server" => Some(Self::Server),
            "subagents" => Some(Self::Subagents),
            _ => None,
        }
    }

    pub fn form_item(self) -> Option<FormItem> {
        match self {
            Self::Branch => Some(FormItem::Branch),
            Self::Worktree => Some(FormItem::Worktree),
            Self::Server => Some(FormItem::Server),
            Self::ProjectName => Some(FormItem::ProjectName),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Line1,
    Line2,
    Line3,
    Hidden,
}

impl Lane {
    pub const ALL: [Self; 4] = [Self::Line1, Self::Line2, Self::Line3, Self::Hidden];

    pub fn name(self) -> &'static str {
        match self {
            Self::Line1 => "line1",
            Self::Line2 => "line2",
            Self::Line3 => "line3",
            Self::Hidden => "hidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Line1 => t!("navigation.layout.lane.line1"),
            Self::Line2 => t!("navigation.layout.lane.line2"),
            Self::Line3 => t!("navigation.layout.lane.line3"),
            Self::Hidden => t!("navigation.layout.lane.hidden"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormItem {
    Branch,
    Worktree,
    Server,
    ProjectName,
}

impl FormItem {
    pub fn allowed_forms(self) -> &'static [ItemForm] {
        match self {
            Self::ProjectName => &[ItemForm::Icon, ItemForm::Name, ItemForm::Text],
            Self::Branch | Self::Worktree | Self::Server => &[ItemForm::Icon, ItemForm::Name],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemForm {
    Icon,
    #[default]
    Name,
    Text,
}

impl ItemForm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Icon => "icon",
            Self::Name => "name",
            Self::Text => "text",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Icon => t!("navigation.layout.form.icon"),
            Self::Name => t!("navigation.layout.form.name"),
            Self::Text => t!("navigation.layout.form.text"),
        }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v {
            Some("icon") => Self::Icon,
            Some("text") => Self::Text,
            _ => Self::Name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLayout {
    pub line1: Vec<RowItem>,
    pub line2: Vec<RowItem>,
    /// The server's line by default (`opencode#69404`).
    pub line3: Vec<RowItem>,
    pub hidden: Vec<RowItem>,
    pub branch_form: ItemForm,
    pub worktree_form: ItemForm,
    pub server_form: ItemForm,
    pub project_name_form: ItemForm,
}

impl Default for RowLayout {
    fn default() -> Self {
        Self {
            line1: vec![RowItem::Title, RowItem::Time],
            line2: vec![RowItem::ProjectName, RowItem::Worktree, RowItem::Branch],
            line3: vec![RowItem::Server],
            hidden: vec![RowItem::Subagents],
            branch_form: ItemForm::Name,
            worktree_form: ItemForm::Icon,
            server_form: ItemForm::Name,
            project_name_form: ItemForm::Name,
        }
    }
}

impl RowLayout {
    /// A Custom layout before edits: Detailed's lines, with Branch as an icon whose name is its
    /// tooltip (`DEFAULT_CUSTOM_LAYOUT`, `opencode#68891`).
    pub fn default_custom() -> Self {
        Self { branch_form: ItemForm::Icon, ..Self::default() }
    }

    /// Non-empty lines in order (`layoutLines`, `row-layout.ts`).
    pub fn visible_lines(&self) -> Vec<&[RowItem]> {
        [self.line1.as_slice(), self.line2.as_slice(), self.line3.as_slice()]
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect()
    }

    pub fn lane(&self, lane: Lane) -> &[RowItem] {
        match lane {
            Lane::Line1 => &self.line1,
            Lane::Line2 => &self.line2,
            Lane::Line3 => &self.line3,
            Lane::Hidden => &self.hidden,
        }
    }

    fn lane_mut(&mut self, lane: Lane) -> &mut Vec<RowItem> {
        match lane {
            Lane::Line1 => &mut self.line1,
            Lane::Line2 => &mut self.line2,
            Lane::Line3 => &mut self.line3,
            Lane::Hidden => &mut self.hidden,
        }
    }

    pub fn lane_of(&self, item: RowItem) -> Lane {
        Lane::ALL.into_iter().find(|&l| self.lane(l).contains(&item)).unwrap_or(Lane::Hidden)
    }

    pub fn form(&self, item: FormItem) -> ItemForm {
        match item {
            FormItem::Branch => self.branch_form,
            FormItem::Worktree => self.worktree_form,
            FormItem::Server => self.server_form,
            FormItem::ProjectName => self.project_name_form,
        }
    }

    pub fn set_form(&self, item: FormItem, form: ItemForm) -> Self {
        if !item.allowed_forms().contains(&form) {
            return self.clone();
        }
        let mut next = self.clone();
        match item {
            FormItem::Branch => next.branch_form = form,
            FormItem::Worktree => next.worktree_form = form,
            FormItem::Server => next.server_form = form,
            FormItem::ProjectName => next.project_name_form = form,
        }
        next
    }

    /// Moves `item` into `lane` at `index` (clamped) or at its end. Title never goes to Hidden.
    pub fn move_item(&self, item: RowItem, lane: Lane, index: Option<usize>) -> Self {
        if item == RowItem::Title && lane == Lane::Hidden {
            return self.clone();
        }
        let mut next = self.clone();
        for l in Lane::ALL {
            next.lane_mut(l).retain(|&x| x != item);
        }
        let target = next.lane_mut(lane);
        let at = index.map_or(target.len(), |i| i.min(target.len()));
        target.insert(at, item);
        next
    }

    pub fn nudge_item(&self, item: RowItem, offset: isize) -> Self {
        let lane = self.lane_of(item);
        let Some(pos) = self.lane(lane).iter().position(|&x| x == item) else { return self.clone() };
        let to = pos as isize + offset;
        if to < 0 || to as usize >= self.lane(lane).len() {
            return self.clone();
        }
        self.move_item(item, lane, Some(to as usize))
    }

    /// Drops repeated items (first wins), appends missing items to Hidden, and keeps Title out of Hidden.
    pub fn normalize(self) -> Self {
        let mut seen = Vec::with_capacity(RowItem::ALL.len());
        let mut dedup = |items: Vec<RowItem>| -> Vec<RowItem> {
            let mut out = Vec::new();
            for item in items {
                if !seen.contains(&item) {
                    seen.push(item);
                    out.push(item);
                }
            }
            out
        };
        let mut line1 = dedup(self.line1);
        let line2 = dedup(self.line2);
        let line3 = dedup(self.line3);
        let mut hidden = dedup(self.hidden);
        for item in RowItem::ALL {
            if !seen.contains(&item) {
                hidden.push(item);
            }
        }
        if let Some(pos) = hidden.iter().position(|&x| x == RowItem::Title) {
            hidden.remove(pos);
            line1.push(RowItem::Title);
        }
        Self {
            line1,
            line2,
            line3,
            hidden,
            branch_form: self.branch_form,
            worktree_form: self.worktree_form,
            server_form: self.server_form,
            project_name_form: self.project_name_form,
        }
    }

    pub fn to_json(&self) -> Value {
        let list = |xs: &[RowItem]| xs.iter().map(|i| i.name()).collect::<Vec<_>>();
        json!({
            "line1": list(&self.line1),
            "line2": list(&self.line2),
            "line3": list(&self.line3),
            "hidden": list(&self.hidden),
            "forms": {
                "branch": self.branch_form.name(),
                "worktree": self.worktree_form.name(),
                "server": self.server_form.name(),
                "projectName": self.project_name_form.name(),
            },
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let parse_list = |arr: &Value| -> Vec<RowItem> {
            arr.as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| RowItem::parse(x.as_str()?))
                .collect()
        };
        let icon_or_name = |s: Option<&str>| match s {
            Some("icon") => ItemForm::Icon,
            _ => ItemForm::Name,
        };
        Some(
            Self {
                line1: parse_list(&v["line1"]),
                line2: parse_list(&v["line2"]),
                line3: parse_list(&v["line3"]),
                hidden: parse_list(&v["hidden"]),
                branch_form: icon_or_name(v["forms"]["branch"].as_str()),
                worktree_form: match v["forms"]["worktree"].as_str() {
                    Some("name") => ItemForm::Name,
                    _ => ItemForm::Icon,
                },
                server_form: icon_or_name(v["forms"]["server"].as_str()),
                project_name_form: ItemForm::parse(v["forms"]["projectName"].as_str()),
            }
            .normalize(),
        )
    }
}
