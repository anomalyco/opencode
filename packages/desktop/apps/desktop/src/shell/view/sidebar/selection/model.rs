//! Selectable sidebar row inventory and selection summary projection
//! (`packages/app/src/shell/titlebar/sidebar-selection.tsx`, `opencode#69476`).

use std::collections::hash_map::Entry;

use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::App;
use crate::session_menu::SessionMenuHost as _;
use crate::tabs::actions::NavSurface;
use crate::tabs::pins::{self, PinRef};

/// How a selectable row pins or unpins its session.
#[derive(Clone, Debug)]
pub(crate) enum PinTarget {
    /// `Organize::Recent`: stored in `project_state.recent.pins` (`${server}\0${id}`).
    Recent(String),
    /// Consolidated / New Navigation / Inbox: stored in `navigation.pins` (`PinRef`).
    Nav(PinRef),
}

#[derive(Clone, Debug)]
pub(crate) struct SelectablePin {
    pub pinned: bool,
    pub target: PinTarget,
}

/// How a selectable row hides its session.
#[derive(Clone, Debug)]
pub(crate) enum HideAction {
    /// `Organize::Recent` / Consolidated List: `session.preferences.hidden`.
    Recent { server: ServerKey, session_id: String },
    /// New Navigation: hide until the session has newer activity.
    UntilReply { server: ServerKey, session_id: String, uid: String, activity: i64 },
}

/// One selectable sidebar row in rendered top-to-bottom order.
#[derive(Clone, Debug)]
pub(crate) struct SelectableItem {
    pub key: String,
    pub active: bool,
    pub server: Option<ServerKey>,
    pub session_id: Option<String>,
    pub tab_uid: Option<String>,
    /// Overrides the live session's archived status when the row's list treats it as archived/hidden.
    pub archived: Option<bool>,
    /// False when the row's list refuses to archive/restore it (e.g. a non-hidden subagent in New Nav).
    pub archivable: bool,
    pub can_mute: bool,
    pub pin: Option<SelectablePin>,
    pub hide: Option<HideAction>,
    /// New Navigation row UID (for advancing selection when archiving/hiding the active row).
    pub nav_uid: Option<String>,
    /// Inbox row key (for `App::on_inbox_row`).
    pub inbox_key: Option<String>,
}

/// A deduplicated selected session across one or more selected sidebar rows.
#[derive(Clone, Debug)]
pub(crate) struct SelectedSessionTarget {
    pub server: ServerKey,
    pub session_id: String,
    pub archived: bool,
    pub items: Vec<SelectableItem>,
}

/// Computed bulk-action summary for the current selection (`SidebarSelectionSummary`).
#[derive(Clone, Debug, Default)]
pub(crate) struct SelectionSummary {
    pub count: usize,
    pub sessions: Vec<SelectedSessionTarget>,
    pub archivable: Vec<SelectedSessionTarget>,
    pub unarchivable: Vec<SelectedSessionTarget>,
    pub regenerable: Vec<SelectedSessionTarget>,
    pub regenerating_all: bool,
    pub unread: Vec<SelectedSessionTarget>,
    pub mark_unread_targets: Vec<SelectedSessionTarget>,
    pub pin_targets: Vec<SelectedSessionTarget>,
    pub all_pinned: bool,
    pub mute_targets: Vec<SelectedSessionTarget>,
    pub all_muted: bool,
    pub hide_items: Vec<HideAction>,
    pub tabs: Vec<String>,
}

impl SelectableItem {
    fn base(key: String, active: bool) -> Self {
        Self {
            key,
            active,
            server: None,
            session_id: None,
            tab_uid: None,
            archived: None,
            archivable: true,
            can_mute: false,
            pin: None,
            hide: None,
            nav_uid: None,
            inbox_key: None,
        }
    }
}

fn tab_item(tab: &crate::tabs::Tab, current: Option<&str>) -> SelectableItem {
    let uid = tab.uid();
    SelectableItem {
        server: (!tab.is_draft()).then(|| tab.server.clone()),
        session_id: (!tab.is_draft()).then(|| tab.id.clone()),
        tab_uid: Some(uid.clone()),
        ..SelectableItem::base(format!("tab:{uid}"), current == Some(uid.as_str()))
    }
}

fn push_pinned_area(s: &App, push: &mut impl FnMut(SelectableItem)) {
    for r in pins::visible_refs(s) {
        push(SelectableItem {
            server: Some(r.server.clone()),
            session_id: Some(r.session_id.clone()),
            can_mute: true,
            pin: Some(SelectablePin { pinned: true, target: PinTarget::Nav(r.clone()) }),
            ..SelectableItem::base(format!("pinned:{}", r.key()), pins::is_current(s, &r))
        });
    }
}

fn push_tab_uids(s: &App, uids: impl IntoIterator<Item = String>, current: Option<&str>, push: &mut impl FnMut(SelectableItem)) {
    for uid in uids {
        if let Some(tab) = s.tab(&uid) { push(tab_item(tab, current)); }
    }
}

fn active_root_id(s: &App, here: &ServerKey) -> Option<String> {
    match &*s.route {
        crate::Route::Session { id, server } if *server == *here && !s.settings_open() => Some(s.root_of(id).to_owned()),
        _ => None,
    }
}

fn lookup_session<'a>(s: &'a App, here: &ServerKey, server: &ServerKey, id: &str) -> Option<&'a opencode_kit::model::SessionInfo> {
    (server == here).then(|| s.session(id).or_else(|| s.inbox_archived().iter().find(|a| a.id == id))).flatten()
}

/// Collects every currently visible selectable row in the active sidebar layout, in exact
/// top-to-bottom visual order.
pub(crate) fn collect_items(s: &App) -> Vec<SelectableItem> {
    let surface = s.nav_surface();
    let current_tab = if s.settings_open() { None } else { s.current_tab() };
    let mut out = Vec::new();
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let mut push = |item: SelectableItem| {
        if seen.insert(item.key.clone()) {
            out.push(item);
        }
    };

    match surface {
        // Rune's own Sidebar sections mode has its dedicated multi-select + ⌘G bar; mobile drawer
        // has no desktop multi-select.
        NavSurface::Sections | NavSurface::ConsolidatedSections | NavSurface::Narrow => {}
        NavSurface::PlainTabs => {
            for tab in s.tabs.iter().filter(|t| s.tab_in_strip(t)) {
                push(tab_item(tab, current_tab.as_deref()));
            }
        }
        NavSurface::TabGroups => {
            let uids = crate::tabs::groups::visible_uids(s)
                .unwrap_or_else(|| s.tabs.iter().filter(|t| s.tab_in_strip(t)).map(crate::tabs::Tab::uid).collect());
            push_tab_uids(s, uids, current_tab.as_deref(), &mut push);
        }
        NavSurface::ConsolidatedTabs => {
            push_pinned_area(s, &mut push);
            let rest_uids: Vec<String> = match crate::tabs::auto_groups::groups(s) {
                Some(groups) => crate::tabs::auto_groups::visible_uids(&groups, &s.tabs),
                None => s.tabs.iter().filter(|t| s.tab_in_strip(t) && !pins::holds(s, t)).map(crate::tabs::Tab::uid).collect(),
            };
            push_tab_uids(s, rest_uids, current_tab.as_deref(), &mut push);
        }
        NavSurface::NewNavTabs => {
            push_pinned_area(s, &mut push);
            for uid in crate::shell::navigation::tabs::visible_uids(s) {
                if let Some(tab) = s.tab(&uid) && !pins::holds(s, tab) {
                    push(tab_item(tab, current_tab.as_deref()));
                }
            }
        }
        NavSurface::Customize => {
            for entry in super::super::customized::visible_entries(s) {
                push(SelectableItem {
                    server: entry.session_id.is_some().then_some(entry.server),
                    session_id: entry.session_id,
                    tab_uid: entry.tab_uid,
                    archivable: entry.archivable,
                    ..SelectableItem::base(entry.key, entry.active)
                });
            }
        }
        NavSurface::Recent => {
            let here = crate::servers::runtime::active(s).clone();
            let (draft_uids, pinned_ids, recent_ids) = super::super::recent::recent_entries(s);
            let active_id = active_root_id(s, &here);
            push_tab_uids(s, draft_uids, current_tab.as_deref(), &mut push);
            for (is_pinned, ids) in [(true, pinned_ids), (false, recent_ids)] {
                for id in ids {
                    let rkey = super::super::state::key(here.as_str(), &id);
                    let active = active_id.as_deref() == Some(id.as_str());
                    push(SelectableItem {
                        server: Some(here.clone()),
                        session_id: Some(id.clone()),
                        can_mute: true,
                        pin: Some(SelectablePin { pinned: is_pinned, target: PinTarget::Recent(rkey.clone()) }),
                        hide: Some(HideAction::Recent { server: here.clone(), session_id: id }),
                        ..SelectableItem::base(format!("recent:{rkey}"), active)
                    });
                }
            }
        }
        NavSurface::ConsolidatedList => {
            let here = crate::servers::runtime::active(s).clone();
            let (draft_uids, recent_ids) = super::super::recent::consolidated_entries(s);
            let active_id = active_root_id(s, &here);
            push_tab_uids(s, draft_uids, current_tab.as_deref(), &mut push);
            push_pinned_area(s, &mut push);
            for id in recent_ids {
                let rkey = super::super::state::key(here.as_str(), &id);
                let pin_ref = PinRef::new(here.clone(), id.clone());
                let pinned = pins::state(s).doc.is_pinned(&pin_ref);
                let active = active_id.as_deref() == Some(id.as_str());
                push(SelectableItem {
                    server: Some(here.clone()),
                    session_id: Some(id.clone()),
                    can_mute: true,
                    pin: Some(SelectablePin { pinned, target: PinTarget::Nav(pin_ref) }),
                    hide: Some(HideAction::Recent { server: here.clone(), session_id: id }),
                    ..SelectableItem::base(format!("recent:{rkey}"), active)
                });
            }
        }
        NavSurface::Inbox => {
            use crate::session::inbox::order::{Folds, Group};
            let ui = s.kernel.slots.get(&crate::restore::RESTORE).inbox;
            let folds = Folds::from(ui);
            let order = s.inbox_order();
            let groups = match ui.working_placement {
                crate::restore::WorkingPlacement::Inline => [Group::Current, Group::Needs, Group::Recent, Group::Working, Group::Snoozed, Group::Archived],
                crate::restore::WorkingPlacement::Shelf => [Group::Current, Group::Needs, Group::Recent, Group::Snoozed, Group::Archived, Group::Working],
            };
            for group in groups {
                for idx in order.shows(group, folds) {
                    let row = &order.rows[idx];
                    let Some(entry) = s.inbox_entry_of(&row.server, &row.id) else { continue };
                    let ekey = entry.key();
                    push(SelectableItem {
                        server: Some(row.server.clone()),
                        session_id: Some(row.id.clone()),
                        archived: Some(entry.session.is_archived()),
                        inbox_key: Some(ekey.clone()),
                        ..SelectableItem::base(format!("inbox:{ekey}"), s.inbox_selected(&entry))
                    });
                }
            }
        }
        NavSurface::NewNavSessions => {
            use crate::shell::navigation::model::{Row, SectionKind};
            let (_, view) = crate::shell::navigation::cached_view(s);
            let running_at_bottom = s.settings.new_navigation.running_at_bottom;
            let (mut order_sections, mut shelf_sections) = (Vec::with_capacity(view.sections.len()), Vec::new());
            for (i, sec) in view.sections.iter().enumerate() {
                if sec.kind == SectionKind::Working && running_at_bottom { shelf_sections.push(i); } else { order_sections.push(i); }
            }
            order_sections.extend(shelf_sections);
            for si in order_sections {
                for r in &view.sections[si].rows {
                    let Row::Session(sr) = r else { continue };
                    let away = sr.session.archived || sr.archived;
                    let hide = (!away).then(|| HideAction::UntilReply {
                        server: sr.session.server.clone(),
                        session_id: sr.session.id.to_string(),
                        uid: sr.uid().to_owned(),
                        activity: sr.session.activity,
                    });
                    push(SelectableItem {
                        server: Some(sr.session.server.clone()),
                        session_id: Some(sr.session.id.to_string()),
                        archived: Some(away),
                        archivable: sr.can_archive(),
                        can_mute: true,
                        pin: Some(SelectablePin {
                            pinned: sr.pinned,
                            target: PinTarget::Nav(PinRef::new(sr.session.server.clone(), sr.session.id.clone())),
                        }),
                        hide,
                        nav_uid: Some(sr.uid().to_owned()),
                        ..SelectableItem::base(format!("nav:{}", sr.session.key), sr.selected)
                    });
                }
            }
        }
    }
    out
}

/// Projects `selected_keys` against `items` into the bulk-action summary.
pub(crate) fn summarize(s: &App, selected_keys: &[String], items: &[SelectableItem]) -> SelectionSummary {
    if selected_keys.is_empty() {
        return SelectionSummary::default();
    }
    let by_key: FxHashMap<&str, &SelectableItem> = items.iter().map(|i| (i.key.as_str(), i)).collect();
    let here = crate::servers::runtime::active(s);

    let mut sessions: Vec<SelectedSessionTarget> = Vec::new();
    let mut session_idx: FxHashMap<(ServerKey, String), usize> = FxHashMap::default();
    let mut tabs: Vec<String> = Vec::new();
    let mut seen_tabs: FxHashSet<String> = FxHashSet::default();
    let mut hide_items: Vec<HideAction> = Vec::new();
    let mut standalone_tab_count: usize = 0;

    for key in selected_keys {
        let Some(item) = by_key.get(key.as_str()).copied() else {
            continue;
        };
        if let Some(uid) = &item.tab_uid
            && seen_tabs.insert(uid.clone())
        {
            tabs.push(uid.clone());
        }
        if let Some(hide) = &item.hide {
            hide_items.push(hide.clone());
        }
        let (Some(server), Some(session_id)) = (&item.server, &item.session_id) else {
            if item.tab_uid.is_some() {
                standalone_tab_count += 1;
            }
            continue;
        };
        let sid_key = (server.clone(), session_id.clone());
        match session_idx.entry(sid_key) {
            Entry::Occupied(e) => {
                sessions[*e.get()].items.push(item.clone());
            }
            Entry::Vacant(v) => {
                let live_archived = lookup_session(s, here, server, session_id).is_some_and(|i| i.is_archived());
                let archived = item.archived.unwrap_or(live_archived);
                let idx = sessions.len();
                v.insert(idx);
                sessions.push(SelectedSessionTarget {
                    server: server.clone(),
                    session_id: session_id.clone(),
                    archived,
                    items: vec![item.clone()],
                });
            }
        }
    }

    let archive_targets: Vec<SelectedSessionTarget> = sessions
        .iter()
        .filter(|t| t.items.iter().all(|i| i.archivable))
        .cloned()
        .collect();
    let archivable: Vec<SelectedSessionTarget> = archive_targets.iter().filter(|t| !t.archived).cloned().collect();
    let unarchivable: Vec<SelectedSessionTarget> = archive_targets.iter().filter(|t| t.archived).cloned().collect();

    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let regenerable: Vec<SelectedSessionTarget> = sessions
        .iter()
        .filter(|t| !lookup_session(s, here, &t.server, &t.session_id).is_some_and(|i| i.parent.is_some()))
        .cloned()
        .collect();
    let regenerating_all = !regenerable.is_empty()
        && regenerable.iter().all(|t| menus.generating(&t.server, &t.session_id));

    let unread_ready = menus.unread_generation() > 0;
    let mut unread = Vec::new();
    let mut mark_unread_targets = Vec::new();
    if unread_ready {
        for target in &sessions {
            let state = if &target.server == here {
                s.session(&target.session_id).and_then(|info| {
                    let root = s.root_of(&info.id);
                    let marks = s.session_marks(root);
                    (!marks.busy && !marks.attention && (marks.unread || info.idle.is_some())).then_some(marks.unread)
                })
            } else {
                s.checkout.read_menu(&target.server, &target.session_id)
            };
            match state {
                Some(true) => unread.push(target.clone()),
                Some(false) => mark_unread_targets.push(target.clone()),
                None => {}
            }
        }
    }

    let pin_targets: Vec<SelectedSessionTarget> = sessions
        .iter()
        .filter(|t| t.items.iter().any(|i| i.pin.is_some()))
        .cloned()
        .collect();
    let all_pinned = !pin_targets.is_empty()
        && pin_targets
            .iter()
            .all(|t| t.items.iter().any(|i| i.pin.as_ref().is_some_and(|p| p.pinned)));

    let mute_targets: Vec<SelectedSessionTarget> = sessions
        .iter()
        .filter(|t| t.items.iter().any(|i| i.can_mute))
        .cloned()
        .collect();
    let all_muted = !mute_targets.is_empty()
        && mute_targets
            .iter()
            .all(|t| crate::session_menu::preferences::muted(&t.server, &t.session_id));

    SelectionSummary {
        count: sessions.len() + standalone_tab_count,
        sessions,
        archivable,
        unarchivable,
        regenerable,
        regenerating_all,
        unread,
        mark_unread_targets,
        pin_targets,
        all_pinned,
        mute_targets,
        all_muted,
        hide_items,
        tabs,
    }
}