//! Manual groups shared by New navigation's Tabs mode and Sessions "Group by: Manual" mode
//! (`packages/app/src/shell/navigation/groups.ts`, `opencode#67793`), persisted globally under
//! `opencode.global.dat` key `"navigation.groups"`.

use std::collections::{BTreeSet, HashMap, HashSet};

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{Item, Menu};
use rune::Color;
use serde_json::{Value, json};

use crate::App;
use crate::session_menu::Line;
use crate::tabs::pins::{AUTO_COLORS, PinColor};

const KEY: &str = "navigation.groups";

/// Canonical session key used across New navigation: `"<server>\0<session_id>"`.
pub fn nav_key(server: &ServerKey, session_id: &str) -> String {
    format!("{}\0{session_id}", server.as_str())
}



#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavGroup {
    pub id: String,
    pub name: String,
    pub color: PinColor,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupsDoc {
    pub groups: Vec<NavGroup>,
    pub membership: HashMap<String, String>,
    pub order: Vec<String>,
}

/// Drops groups in `left` that no longer have any members (`withoutEmpty`, `groups.ts:75-81`).
fn without_empty(groups: Vec<NavGroup>, membership: &HashMap<String, String>, left: &[String]) -> Vec<NavGroup> {
    if left.is_empty() {
        return groups;
    }
    let used: HashSet<&str> = membership.values().map(String::as_str).collect();
    let emptied: HashSet<&str> = left.iter().map(String::as_str).filter(|id| !used.contains(*id)).collect();
    if emptied.is_empty() {
        return groups;
    }
    groups.into_iter().filter(|g| !emptied.contains(g.id.as_str())).collect()
}

impl GroupsDoc {
    pub fn to_json(&self) -> Value {
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| json!({ "id": g.id, "name": g.name, "color": g.color.name() }))
            .collect();
        json!({
            "groups": groups,
            "membership": self.membership,
            "order": self.order,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let groups = v["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| {
                let id = g["id"].as_str()?.to_owned();
                let name = g["name"].as_str()?.to_owned();
                let color = PinColor::parse(g["color"].as_str()).unwrap_or(PinColor::Gray);
                Some(NavGroup { id, name, color })
            })
            .collect();
        let membership = v["membership"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, val)| Some((k.clone(), val.as_str()?.to_owned())))
            .collect();
        let order = v["order"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect();
        Self { groups, membership, order }
    }

    pub fn group_of(&self, key: &str) -> Option<&NavGroup> {
        let gid = self.membership.get(key)?;
        self.groups.iter().find(|g| g.id == *gid)
    }

    pub fn next_color(&self) -> PinColor {
        let existing: Vec<PinColor> = self.groups.iter().map(|g| g.color).collect();
        AUTO_COLORS
            .into_iter()
            .find(|c| !existing.contains(c))
            .unwrap_or(AUTO_COLORS[existing.len() % AUTO_COLORS.len()])
    }

    pub fn next_name(&self) -> String {
        let taken: BTreeSet<String> = self.groups.iter().map(|g| g.name.trim().to_lowercase()).collect();
        for n in 1..=self.groups.len() + 1 {
            let candidate = t!("navigation.tabGroup.unnamed", number = n);
            if !taken.contains(&candidate.to_lowercase()) {
                return candidate;
            }
        }
        t!("navigation.tabGroup.unnamed", number = self.groups.len() + 1)
    }

    pub fn create_group(&mut self, group: NavGroup, keys: &[String]) -> bool {
        if self.groups.iter().any(|g| g.id == group.id) {
            return false;
        }
        let mut left = Vec::new();
        for k in keys {
            if let Some(prev) = self.membership.insert(k.clone(), group.id.clone()) {
                left.push(prev);
            }
        }
        let mut next_groups = std::mem::take(&mut self.groups);
        next_groups.push(group);
        self.groups = without_empty(next_groups, &self.membership, &left);
        true
    }

    pub fn recolor_group(&mut self, id: &str, color: PinColor) -> bool {
        let Some(g) = self.groups.iter_mut().find(|g| g.id == id) else { return false };
        if g.color == color {
            return false;
        }
        g.color = color;
        true
    }

    pub fn ungroup(&mut self, id: &str) -> bool {
        let before = self.groups.len();
        self.groups.retain(|g| g.id != id);
        if self.groups.len() == before {
            return false;
        }
        self.membership.retain(|_, v| v != id);
        true
    }

    pub fn assign_group(&mut self, key: &str, group_id: Option<&str>) -> bool {
        if self.membership.get(key).map(String::as_str) == group_id {
            return false;
        }
        if let Some(gid) = group_id
            && !self.groups.iter().any(|g| g.id == gid)
        {
            return false;
        }
        let prev = match group_id {
            Some(gid) => self.membership.insert(key.to_owned(), gid.to_owned()),
            None => self.membership.remove(key),
        };
        if let Some(left_id) = prev {
            let groups = std::mem::take(&mut self.groups);
            self.groups = without_empty(groups, &self.membership, &[left_id]);
        }
        true
    }


}

#[derive(Default)]
pub struct Store {
    pub doc: GroupsDoc,
}

pub fn restore(s: &mut App) {
    let doc = crate::storage::json(crate::restore::GLOBAL, KEY)
        .map(|v| GroupsDoc::from_json(&v))
        .unwrap_or_default();
    super::state_mut(s).groups.doc = doc;
}

pub fn update(s: &mut App, f: impl FnOnce(&mut GroupsDoc) -> bool) {
    if !f(&mut super::state_mut(s).groups.doc) {
        return;
    }
    if s.persists() {
        let val = super::state(s).groups.doc.to_json();
        crate::storage::set_json(crate::restore::GLOBAL, KEY, &val);
    }
}

pub fn new_group_for(s: &mut App, key: String) {
    update(s, |doc| {
        let group = NavGroup {
            id: opencode_kit::client::session_id(),
            name: doc.next_name(),
            color: doc.next_color(),
        };
        doc.create_group(group, &[key])
    });
}

/// Visual swatch tint for a manual group's color token (matching `pinned_area.rs:33-45`).
pub fn swatch_color(p: &Pal, color: PinColor) -> Color {
    let (h, bd, bl) = match color {
        PinColor::Blue => (254.0, 0.12, 0.11),
        PinColor::Cyan => (206.0, 0.10, 0.095),
        PinColor::Green => (158.0, 0.10, 0.095),
        PinColor::Orange => (56.0, 0.11, 0.10),
        PinColor::Purple => (292.0, 0.12, 0.11),
        PinColor::Pink => (350.0, 0.11, 0.10),
        PinColor::Gray => (260.0, 0.012, 0.01),
    };
    if p.dark { rune::color::oklch(0.62, bd, h) } else { rune::color::oklch(0.64, bl, h) }
}

/// Builds the "Add to group" submenu lines for a session or tab under New navigation.
pub fn group_menu_lines(s: &App, key: &str) -> Vec<Line> {
    let doc = &super::state(s).groups.doc;
    let current = doc.group_of(key).map(|g| g.id.as_str());
    let mut sub = Menu::new(t!("navigation.tabGroup.add"))
        .min_width(164.0)
        .item(Item::new("navgrp:new", t!("navigation.tabGroup.new")).icon(&rune_theme_opencode::icons::PLUS));
    if !doc.groups.is_empty() {
        sub = sub.separator();
        for g in &doc.groups {
            sub = sub.item(
                Item::new(format!("navgrp:in:{}", g.id), g.name.clone())
                    .checked(current == Some(g.id.as_str())),
            );
        }
    }
    if current.is_some() {
        sub = sub
            .separator()
            .item(Item::new("navgrp:out", t!("navigation.tabGroup.remove")));
    }
    vec![Line::Sub {
        id: "navgrp:add".into(),
        title: t!("navigation.tabGroup.add").into(),
        menu: sub,
    }]
}

/// Handles a picked menu item emitted by [`group_menu_lines`].
pub fn run_group_menu(s: &mut App, key: &str, menu_id: &str) -> bool {
    let Some(rest) = menu_id.strip_prefix("navgrp:") else { return false };
    match rest {
        "new" => new_group_for(s, key.to_owned()),
        "out" => update(s, |d| d.assign_group(key, None)),
        _ => match rest.strip_prefix("in:") {
            Some(gid) => {
                let already = super::state(s).groups.doc.group_of(key).is_some_and(|g| g.id == gid);
                if already {
                    update(s, |d| d.assign_group(key, None));
                } else {
                    update(s, |d| d.assign_group(key, Some(gid)));
                }
            }
            None => return false,
        },
    }
    true
}

/// Builds the group options menu (Color submenu + Ungroup) for a manual group header.
pub fn open_group_options(s: &mut App, group_id: &str, at: rune::PopupAnchor, tx: &mut rune::Tx) {
    let Some(cur_color) = super::state(s).groups.doc.groups.iter().find(|g| g.id == group_id).map(|g| g.color) else { return };
    let mut color_sub = Menu::new(t!("navigation.tabGroup.colorMenu"));
    for c in [PinColor::Gray, PinColor::Blue, PinColor::Green, PinColor::Orange, PinColor::Purple, PinColor::Pink, PinColor::Cyan] {
        color_sub = color_sub.item(Item::new(format!("gopt:color:{}", c.name()), c.label()).checked(c == cur_color));
    }
    let menu = Menu::new(t!("navigation.group.options"))
        .submenu("gopt:sub:color", t!("navigation.tabGroup.colorMenu"), color_sub)
        .separator()
        .item(Item::new("gopt:ungroup", t!("navigation.tabGroup.ungroup")));
    let gid = group_id.to_owned();
    crate::popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        let Some(id) = picked else { return };
        tx.instant();
        if let Some(cname) = id.strip_prefix("gopt:color:") {
            if let Some(col) = PinColor::parse(Some(cname)) {
                update(s, |d| d.recolor_group(&gid, col));
            }
        } else if id == "gopt:ungroup" {
            update(s, |d| d.ungroup(&gid));
        }
    });
}

/// Tab context menu additions for New navigation (`SessionMenuHost::tab_menu_extra`).
pub fn tab_menu_lines(s: &App, uid: &str) -> Vec<Line> {
    let Some(t) = s.tab(uid) else { return Vec::new() };
    if t.is_draft() {
        return Vec::new();
    }
    let key = nav_key(&t.server, &t.id);
    group_menu_lines(s, &key)
}

/// Executes a New navigation tab context menu item (`SessionMenuHost::run_tab_menu_extra`).
pub fn run_tab_menu(s: &mut App, uid: &str, menu_id: &str) -> bool {
    let Some(t) = s.tab(uid) else { return false };
    if t.is_draft() {
        return false;
    }
    let key = nav_key(&t.server, &t.id);
    run_group_menu(s, &key, menu_id)
}
