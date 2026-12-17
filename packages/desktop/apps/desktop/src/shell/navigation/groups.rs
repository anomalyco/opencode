//! Manual groups shared by New navigation's Tabs mode and Sessions "Group by: Manual" mode
//! (`packages/app/src/shell/navigation/groups.ts`, `opencode#67793`), persisted globally under
//! `opencode.global.dat` key `"navigation.groups"`.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use super::rename::{Rename, RenameEffect, RenameEvent};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{Item, Menu};
use rune::{Color, El, Key, TextEdit, TextStyle, Tx, row};
use rustc_hash::FxHashSet;
use serde_json::{Value, json};

use crate::App;
use crate::session_menu::Line;
use crate::tabs::pins::{AUTO_COLORS, PinColor};

mod lifecycle;
pub(crate) use lifecycle::prune_deleted;

const KEY: &str = "navigation.groups";

/// Element key for the inline manual group rename input.
pub const RENAME_FIELD: &str = "nav-group-name";
const RENAME_ARM_TIMEOUT: Duration = Duration::from_millis(500);
const RENAME_ARM_STEP: Duration = Duration::from_millis(16);

/// Canonical session key used across New navigation: `"<server>\0<session_id>"`.
pub fn nav_key(server: &ServerKey, session_id: &str) -> String {
    let mut key = String::with_capacity(server.as_str().len() + 1 + session_id.len());
    nav_key_in(&mut key, server, session_id);
    key
}

/// Writes [`nav_key`] into `buf` (reusing its capacity) and borrows it, so hot lookups that
/// only read the key allocate once per pass instead of once per probe.
#[inline]
pub fn nav_key_in<'a>(buf: &'a mut String, server: &ServerKey, session_id: &str) -> &'a str {
    buf.clear();
    buf.push_str(server.as_str());
    buf.push('\0');
    buf.push_str(session_id);
    buf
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
    let used: FxHashSet<&str> = membership.values().map(String::as_str).collect();
    let emptied: FxHashSet<&str> = left.iter().map(String::as_str).filter(|id| !used.contains(*id)).collect();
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

    /// Remove duplicate groups and memberships referencing unknown groups without consulting
    /// loaded sessions. Empty groups may be mid-creation; saved session order is independent.
    fn sanitize(&mut self) -> bool {
        let mut seen = FxHashSet::default();
        let before_groups = self.groups.len();
        self.groups.retain(|g| seen.insert(g.id.clone()));
        let before_members = self.membership.len();
        self.membership.retain(|_, gid| seen.contains(gid.as_str()));
        before_groups != self.groups.len() || before_members != self.membership.len()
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

    pub fn rename_group(&mut self, id: &str, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(g) = self.groups.iter_mut().find(|g| g.id == id) else { return false };
        if g.name == trimmed {
            return false;
        }
        g.name = trimmed.to_owned();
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
    pub rename: Rename,
}

pub fn restore(s: &mut App) {
    let enabled = s.settings.new_navigation.enabled;
    let mut doc = crate::storage::json(crate::restore::GLOBAL, KEY)
        .map(|v| GroupsDoc::from_json(&v))
        .unwrap_or_default();
    if enabled {
        doc.sanitize();
    }
    let nav = super::state_mut(s);
    nav.rename_arm_deadline.set(None);
    nav.groups.doc = doc;
    nav.groups.rename = Rename::Idle;
    if enabled {
        lifecycle::prune_sections(nav);
    }
}

pub fn update(s: &mut App, f: impl FnOnce(&mut GroupsDoc) -> bool) {
    let enabled = s.settings.new_navigation.enabled;
    let nav = super::state_mut(s);
    let store = &mut nav.groups;
    if !f(&mut store.doc) {
        return;
    }
    let gone = match &store.rename {
        Rename::Arming { group, .. } | Rename::Editing { group, .. } => {
            !store.doc.groups.iter().any(|g| g.id == *group)
        }
        Rename::Idle => false,
    };
    if gone {
        store.rename.step(RenameEvent::Done);
        nav.rename_arm_deadline.set(None);
    }
    if enabled {
        lifecycle::prune_sections(nav);
    }
    if s.persists() {
        let val = super::state(s).groups.doc.to_json();
        crate::storage::set_json(crate::restore::GLOBAL, KEY, &val);
    }
}

/// Reconcile saved groups after New navigation is enabled, without consulting loaded sessions.
pub(crate) fn reconcile(s: &mut App) {
    update(s, GroupsDoc::sanitize);
}

pub fn editing<'a>(s: &'a App, group_id: &str) -> Option<&'a TextEdit> {
    super::state(s).groups.rename.editing(group_id)
}

pub fn is_renaming(s: &App) -> bool {
    !matches!(super::state(s).groups.rename, Rename::Idle)
}

pub fn start_rename(s: &mut App, group_id: &str, tx: &mut Tx) {
    let current = match &super::state(s).groups.rename {
        Rename::Arming { group, .. } | Rename::Editing { group, .. } => Some(group.clone()),
        Rename::Idle => None,
    };
    if current.as_deref() == Some(group_id) {
        s.kernel.slots.untracked(&super::NEW_NAV).rename_arm_deadline.set(None);
        tx.focus_when_shown(RENAME_FIELD, false);
        return;
    }
    if current.is_some() {
        commit_rename(s);
    }
    let Some(name) = super::state(s)
        .groups
        .doc
        .groups
        .iter()
        .find(|g| g.id == group_id)
        .map(|g| g.name.clone())
    else {
        return;
    };
    s.kernel.slots.untracked(&super::NEW_NAV).rename_arm_deadline.set(None);
    tx.instant();
    if super::state_mut(s)
        .groups
        .rename
        .step(RenameEvent::Start { group: group_id, name: &name })
        == RenameEffect::Focus
    {
        tx.focus_when_shown(RENAME_FIELD, false);
    }
}

pub fn commit_rename(s: &mut App) {
    s.kernel.slots.untracked(&super::NEW_NAV).rename_arm_deadline.set(None);
    let pending = match &super::state(s).groups.rename {
        Rename::Arming { group, field } | Rename::Editing { group, field } => {
            Some((group.clone(), field.text.clone()))
        }
        Rename::Idle => None,
    };
    let Some((group, text)) = pending else { return };
    super::state_mut(s).groups.rename.step(RenameEvent::Done);
    update(s, |d| d.rename_group(&group, &text));
}

pub fn cancel_rename(s: &mut App) {
    s.kernel.slots.untracked(&super::NEW_NAV).rename_arm_deadline.set(None);
    if !matches!(super::state(s).groups.rename, Rename::Idle) {
        super::state_mut(s).groups.rename.step(RenameEvent::Done);
    }
}

enum RenamePoll {
    Focus,
    Retry { first: bool, wait: Duration },
    Commit,
    Cancel,
}

fn surface_active(s: &App) -> bool {
    use crate::tabs::actions::NavSurface;
    let top = s.settings.new_navigation.enabled
        && s.nav_surface() == NavSurface::Tabs
        && s.settings.new_navigation.tab_position == opencode_feature_settings::new_navigation::TabPosition::Top;
    (top || (s.shows_sidebar() && (*s.sidebar_open || s.peek_state().open())))
        && !s.settings_open()
        && !s.window.is_settings()
        && !s.kernel.overlays.has_kind(opencode_kernel::OverlayKind::Dialog)
        && matches!(s.nav_surface(), NavSurface::Sessions | NavSurface::Tabs)
}

fn group_rendered(s: &App, doc: &GroupsDoc, group_id: &str) -> bool {
    if !doc.groups.iter().any(|g| g.id == group_id) {
        return false;
    }
    if s.nav_surface() != crate::tabs::actions::NavSurface::Tabs {
        return true;
    }
    let mut key = String::new();
    rune::Tracked::untracked(&s.tabs).iter().any(|t| {
        !t.is_draft()
            && s.tab_in_strip(t)
            && !crate::tabs::pins::holds(s, t)
            && doc.membership.get(nav_key_in(&mut key, &t.server, &t.id)).map(String::as_str)
                == Some(group_id)
    })
}

pub(crate) fn poll_rename(s: &mut App, tx: &mut Tx) -> bool {
    let action = {
        let nav = s.kernel.slots.untracked(&super::NEW_NAV);
        let store = &nav.groups;
        match &store.rename {
            Rename::Idle => {
                if nav.rename_arm_deadline.get().is_some() {
                    nav.rename_arm_deadline.set(None);
                }
                return false;
            }
            Rename::Arming { group, field } => {
                if !surface_active(s) || !group_rendered(s, &store.doc, group) {
                    nav.rename_arm_deadline.set(None);
                    Some(RenamePoll::Cancel)
                } else if field.focused {
                    nav.rename_arm_deadline.set(None);
                    Some(RenamePoll::Focus)
                } else {
                    let now_inst = rune::time::Instant::now();
                    match nav.rename_arm_deadline.get() {
                        None => {
                            nav.rename_arm_deadline.set(Some(now_inst + RENAME_ARM_TIMEOUT));
                            Some(RenamePoll::Retry { first: true, wait: Duration::ZERO })
                        }
                        Some(deadline) if now_inst >= deadline => {
                            nav.rename_arm_deadline.set(None);
                            Some(RenamePoll::Cancel)
                        }
                        Some(deadline) => Some(RenamePoll::Retry {
                            first: false,
                            wait: deadline
                                .saturating_duration_since(now_inst)
                                .min(RENAME_ARM_STEP),
                        }),
                    }
                }
            }
            Rename::Editing { group, field } => {
                if nav.rename_arm_deadline.get().is_some() {
                    nav.rename_arm_deadline.set(None);
                }
                if !group_rendered(s, &store.doc, group) {
                    Some(RenamePoll::Cancel)
                } else if !field.focused || !surface_active(s) {
                    Some(RenamePoll::Commit)
                } else {
                    None
                }
            }
        }
    };
    match action {
        None => false,
        Some(RenamePoll::Cancel) => {
            cancel_rename(s);
            true
        }
        Some(RenamePoll::Commit) => {
            commit_rename(s);
            true
        }
        Some(RenamePoll::Focus) => {
            if super::state_mut(s).groups.rename.step(RenameEvent::Focused(true))
                == RenameEffect::Focus
            {
                tx.focus_when_shown(RENAME_FIELD, false);
            }
            true
        }
        Some(RenamePoll::Retry { first, wait }) => {
            if first {
                tx.focus_when_shown(RENAME_FIELD, false);
            }
            tx.wake_after(wait);
            false
        }
    }
}

/// Complete a keyboard edit and return focus to the heading that replaces the field.
pub(crate) fn finish_rename(s: &mut App, key: &Key, tx: &mut Tx) -> bool {
    if !matches!(key, Key::Enter | Key::Escape) {
        return false;
    }
    let target = match &super::state(s).groups.rename {
        Rename::Arming { group, .. } | Rename::Editing { group, .. } if s.settings.new_navigation.enabled => {
            match s.nav_surface() {
                crate::tabs::actions::NavSurface::Tabs => Some(format!("nav-tabgrp-hdr-{group}")),
                crate::tabs::actions::NavSurface::Sessions => Some(format!("nav-sec-hdr-group:{group}")),
                _ => None,
            }
        }
        _ => None,
    };
    if *key == Key::Enter {
        commit_rename(s);
    } else {
        cancel_rename(s);
    }
    tx.instant();
    if let Some(target) = target {
        tx.focus_when_shown(target, true);
    } else {
        tx.blur();
    }
    true
}

/// Inline text input rendered inside a manual group header while renaming.
pub fn rename_field(p: &Pal, field: &TextEdit, style: TextStyle) -> El {
    let style = style.lh(style.line_px().max(20.0));
    let input = opencode_ui::style::field(field, style)
        .key(RENAME_FIELD)
        .label(t!("navigation.tabGroup.name"))
        .placeholder(t!("navigation.tabGroup.name"), p.faint)
        .spellcheck(false)
        .single_line()
        .dir(rune::Direction::Auto)
        .truncate_fade()
        .h(20.0)
        .w_full()
        .color(p.text)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .on_edit_opt(|s: &mut App| match &mut super::state_mut(s).groups.rename {
            Rename::Arming { field, .. } | Rename::Editing { field, .. } => Some(field),
            Rename::Idle => None,
        })
        .on_input_key(|s: &mut App, ev, tx| finish_rename(s, &ev.key, tx));
    row()
        .key("nav-group-name-box")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(20.0)
        .px(4.0)
        .center_y()
        .radius(4.0)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(p.accent.alpha(0.5)))
        .child(input)
}

pub fn new_group_for(s: &mut App, key: String) -> Option<String> {
    let mut created = None;
    update(s, |doc| {
        let id = opencode_kit::client::session_id();
        let group = NavGroup {
            id: id.clone(),
            name: doc.next_name(),
            color: doc.next_color(),
        };
        if doc.create_group(group, &[key]) {
            created = Some(id);
            true
        } else {
            false
        }
    });
    created
}

/// Visual swatch tint for a manual group's color token (matching `pinned_area.rs:33-45`).
pub fn swatch_color(p: &Pal, color: PinColor) -> Color {
    swatch(color, p.dark)[0]
}

fn swatch(color: PinColor, dark: bool) -> [Color; 2] {
    let (h, bd, bl) = match color {
        PinColor::Blue => (254.0, 0.12, 0.11),
        PinColor::Cyan => (206.0, 0.10, 0.095),
        PinColor::Green => (158.0, 0.10, 0.095),
        PinColor::Orange => (56.0, 0.11, 0.10),
        PinColor::Purple => (292.0, 0.12, 0.11),
        PinColor::Pink => (350.0, 0.11, 0.10),
        PinColor::Gray => (260.0, 0.012, 0.01),
    };
    if dark {
        [rune::oklch(0.62, bd, h), rune::oklcha(0.75, bd, h, 0.55)]
    } else {
        [rune::oklch(0.64, bl, h), rune::oklcha(0.45, bl, h, 0.45)]
    }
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
            let item = Item::new(format!("navgrp:in:{}", g.id), g.name.clone())
                .checked(current == Some(g.id.as_str()));
            sub = sub.item(if s.settings.new_navigation.enabled {
                item.swatch(swatch(g.color, false), swatch(g.color, true))
            } else {
                item
            });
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

fn reveal_grouped(s: &mut App, key: &str, group_id: &str, tx: &mut Tx) {
    {
        let collapsed = &mut super::state_mut(s).collapsed;
        collapsed.remove(&format!("group:{group_id}"));
        collapsed.remove(&format!("tabgroup:{group_id}"));
    }
    match s.nav_surface() {
        crate::tabs::actions::NavSurface::Sessions => {
            super::list::reveal_in_group(s, key, group_id, tx);
        }
        crate::tabs::actions::NavSurface::Tabs
            if s.settings.new_navigation.tab_position
                == opencode_feature_settings::new_navigation::TabPosition::Side =>
        {
            let mut buf = String::new();
            let uid = s
                .tabs
                .iter()
                .find(|t| {
                    !t.is_draft()
                        && s.tab_in_strip(t)
                        && !crate::tabs::pins::holds(s, t)
                        && nav_key_in(&mut buf, &t.server, &t.id) == key
                })
                .map(|t| t.uid());
            // Reveal the group's heading first, then the tab's direct `nav-tabs-scroll` anchor so
            // both the group label and added tab appear together when they fit (and the added tab
            // stays visible even in groups taller than the viewport). Also reveal `t-{uid}` inside
            // the group's nested `TabStrip` scroll container.
            tx.scroll_into_view_in("nav-tabs-scroll", format!("nav-tabgrp-hdr-{group_id}"));
            if let Some(uid) = uid {
                tx.scroll_into_view_in("nav-tabs-scroll", format!("nav-tab-anchor-{uid}"));
                tx.scroll_into_view_in("nav-tabs-scroll", format!("t-{uid}"));
            }
        }
        crate::tabs::actions::NavSurface::Tabs if s.settings.new_navigation.enabled => {
            tx.scroll_into_view(format!("nav-tabgrp-hdr-{group_id}"));
        }
        _ => {}
    }
}

/// Handles a picked menu item emitted by [`group_menu_lines`].
pub fn run_group_menu(s: &mut App, key: &str, menu_id: &str, tx: &mut Tx) -> bool {
    let Some(rest) = menu_id.strip_prefix("navgrp:") else { return false };
    match rest {
        "new" => {
            if let Some(gid) = new_group_for(s, key.to_owned()) {
                reveal_grouped(s, key, &gid, tx);
                if s.settings.new_navigation.enabled
                    && surface_active(s)
                    && group_rendered(s, &super::state(s).groups.doc, &gid)
                {
                    start_rename(s, &gid, tx);
                }
            }
        }
        "out" => update(s, |d| d.assign_group(key, None)),
        _ => match rest.strip_prefix("in:") {
            Some(gid) => {
                let already = super::state(s).groups.doc.group_of(key).is_some_and(|g| g.id == gid);
                if already {
                    update(s, |d| d.assign_group(key, None));
                } else {
                    let mut assigned = false;
                    update(s, |d| {
                        assigned = d.assign_group(key, Some(gid));
                        assigned
                    });
                    if assigned {
                        reveal_grouped(s, key, gid, tx);
                    }
                }
            }
            None => return false,
        },
    }
    true
}

/// Builds the group options menu (Rename + Color submenu + Ungroup) for a manual group header.
pub fn group_options_menu(s: &App, group_id: &str) -> Option<Menu> {
    let cur_color = super::state(s).groups.doc.groups.iter().find(|g| g.id == group_id).map(|g| g.color)?;
    let mut color_sub = Menu::new(t!("navigation.tabGroup.colorMenu"));
    for c in [PinColor::Gray, PinColor::Blue, PinColor::Green, PinColor::Orange, PinColor::Purple, PinColor::Pink, PinColor::Cyan] {
        let item = Item::new(format!("gopt:color:{}", c.name()), c.label());
        color_sub = color_sub.item(if s.settings.new_navigation.enabled {
            item.swatch(swatch(c, false), swatch(c, true)).radio(c == cur_color)
        } else {
            item.checked(c == cur_color)
        });
    }
    Some(
        Menu::new(t!("navigation.group.options"))
            .item(Item::new("gopt:rename", t!("common.rename")))
            .submenu("gopt:sub:color", t!("navigation.tabGroup.colorMenu"), color_sub)
            .separator()
            .item(Item::new("gopt:ungroup", t!("navigation.tabGroup.ungroup"))),
    )
}

/// Applies a picked item from [`group_options_menu`]; returns true if handled.
pub fn handle_group_option(s: &mut App, group_id: &str, id: &str, tx: &mut rune::Tx) -> bool {
    match id {
        "gopt:rename" => {
            start_rename(s, group_id, tx);
            true
        }
        "gopt:ungroup" => {
            update(s, |d| d.ungroup(group_id));
            true
        }
        _ => {
            if let Some(col) = id.strip_prefix("gopt:color:").and_then(|c| PinColor::parse(Some(c))) {
                update(s, |d| d.recolor_group(group_id, col));
                true
            } else {
                false
            }
        }
    }
}

/// Opens the group options menu (Rename + Color submenu + Ungroup) for a manual group header.
pub fn open_group_options(s: &mut App, group_id: &str, at: rune::PopupAnchor, tx: &mut rune::Tx) {
    let Some(menu) = group_options_menu(s, group_id) else { return };
    let gid = group_id.to_owned();
    let pick = move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
        let Some(id) = picked else { return };
        tx.instant();
        handle_group_option(s, &gid, id, tx);
    };
    // Native popup conversion discards the swatch glyphs.
    if s.settings.new_navigation.enabled {
        crate::popup::open_drawn(s, menu, at, tx, pick);
    } else {
        crate::popup::open(s, menu, at, tx, pick);
    }
}

/// Bind on the focusable tab group heading. Enter and Space remain disclosure actions.
pub(crate) fn header_key(s: &mut App, group_id: &str, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if !s.settings.new_navigation.enabled || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    match ev.key {
        Key::Function(2) if !ev.mods.shift => start_rename(s, group_id, tx),
        Key::Function(10) if ev.mods.shift => {
            let anchor = rune::PopupAnchor::Key(format!("nav-tabgrp-hdr-{group_id}"));
            open_group_options(s, group_id, anchor, tx);
        }
        _ => return false,
    }
    true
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
pub fn run_tab_menu(s: &mut App, uid: &str, menu_id: &str, tx: &mut Tx) -> bool {
    let Some(t) = s.tab(uid) else { return false };
    if t.is_draft() {
        return false;
    }
    let key = nav_key(&t.server, &t.id);
    run_group_menu(s, &key, menu_id, tx)
}
