//! First-enable migration from legacy manual tab groups, pin folders, and Recent pins into
//! `navigation.groups` and `navigation.pins` (`packages/app/src/shell/navigation/migrate.ts`,
//! `opencode#67795`). Legacy pin folders remain intact so Consolidated still reads them.

use opencode_kit::servers::{ServerKey, TabKey};
use rustc_hash::{FxHashMap, FxHashSet};

use super::groups::{self, GroupsDoc, NavGroup, nav_key};
use crate::App;
use crate::tabs::pins::{self, PinColor, PinItem, PinRef};

fn add_members(doc: &mut GroupsDoc, source: &[NavGroup], members: &[(String, String)]) -> bool {
    let mut added: FxHashMap<String, String> = FxHashMap::default();
    for (key, gid) in members.iter().rev() {
        if !doc.membership.contains_key(key) {
            added.insert(key.clone(), gid.clone());
        }
    }
    if added.is_empty() {
        return false;
    }
    // Borrowed `&str` sets: gather what to append first, then extend, instead of cloning every
    // existing group id and order key into owned sets.
    let used: FxHashSet<&str> = added.values().map(String::as_str).collect();
    let known: FxHashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let new_groups: Vec<NavGroup> = source.iter().filter(|g| used.contains(g.id.as_str()) && !known.contains(g.id.as_str())).cloned().collect();
    doc.groups.extend(new_groups);
    let ordered: FxHashSet<&str> = doc.order.iter().map(String::as_str).collect();
    let mut seen_order: FxHashSet<&str> = FxHashSet::default();
    let mut new_order: Vec<String> = Vec::new();
    for (k, _) in members {
        if added.contains_key(k) && !ordered.contains(k.as_str()) && seen_order.insert(k.as_str()) {
            new_order.push(k.clone());
        }
    }
    doc.order.extend(new_order);
    for (k, gid) in added {
        doc.membership.insert(k, gid);
    }
    true
}

/// Migrates manual tab groups, pin folders, and Recent pins on New navigation's first enable.
pub fn run(s: &mut App) {
    let (tab_sources, tab_members) = {
        let tg = &crate::tabs::groups::state(s).doc;
        let ids: FxHashSet<&str> = tg.manual_groups.iter().map(|g| g.id.as_str()).collect();
        let sources: Vec<NavGroup> = tg
            .manual_groups
            .iter()
            .map(|g| NavGroup {
                id: g.id.clone(),
                name: g.name.clone(),
                color: PinColor::parse(Some(g.color.name())).unwrap_or(PinColor::Gray),
            })
            .collect();
        let mut members = Vec::new();
        let mut seen: FxHashSet<String> = FxHashSet::default();
        for t in &s.tabs {
            if t.is_draft() {
                continue;
            }
            if let Some(gid) = tg.manual_assignments.get(&crate::tabs::groups::tab_key(t))
                && ids.contains(gid.as_str())
            {
                let key = nav_key(&t.server, &t.id);
                if seen.insert(key.clone()) {
                    members.push((key, gid.clone()));
                }
            }
        }
        // `manual_assignments` is a `BTreeMap`, so remaining entries visit in sorted `raw_key` order.
        for (raw_key, gid) in &tg.manual_assignments {
            if ids.contains(gid.as_str())
                && let Some(TabKey::Session { server, session_id }) = TabKey::parse(raw_key)
                && !server.as_str().is_empty()
                && !session_id.is_empty()
            {
                let key = nav_key(&server, &session_id);
                if seen.insert(key.clone()) {
                    members.push((key, gid.clone()));
                }
            }
        }
        (sources, members)
    };

    let (folder_sources, folder_members) = {
        let pdoc = &pins::state(s).doc;
        let mut sources = Vec::new();
        let mut members = Vec::new();
        for item in &pdoc.items {
            if let PinItem::Group(g) = item {
                sources.push(NavGroup { id: g.id.clone(), name: g.name.clone(), color: g.color });
                for r in &g.sessions {
                    members.push((nav_key(&r.server, &r.session_id), g.id.clone()));
                }
            }
        }
        (sources, members)
    };

    let recent_pins: Vec<PinRef> = s
        .project_state
        .recent
        .pins
        .iter()
        .filter_map(|k| {
            let (srv, id) = crate::view::sidebar::state::split(k)?;
            if srv.is_empty() || id.is_empty() {
                return None;
            }
            Some(PinRef::new(ServerKey::new(srv), id.to_owned()))
        })
        .collect();

    if !recent_pins.is_empty() {
        pins::update(s, |doc| {
            let mut changed = false;
            for r in recent_pins {
                if doc.pin(r) {
                    changed = true;
                }
            }
            changed
        });
    }

    groups::update(s, |doc| {
        let a = add_members(doc, &tab_sources, &tab_members);
        let b = add_members(doc, &folder_sources, &folder_members);
        a || b
    });
}
