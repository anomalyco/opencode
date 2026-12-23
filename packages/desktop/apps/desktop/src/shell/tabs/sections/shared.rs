//! Sections as every window, and with Sync sidebar every app, has them.

use super::{App, Doc, SectionsState, Tab, arrange_tabs, model, ops, prune_live_rects, save, state, state_mut};

/// Changes the sections and saves them.
pub(crate) fn update(s: &mut App, f: impl FnOnce(&mut Doc)) {
    update_removing(s, None, f);
}

/// [`update`], section `removed` gone for good and not only out of tabs.
pub(super) fn update_removing(s: &mut App, removed: Option<&str>, f: impl FnOnce(&mut Doc)) {
    let before = crate::shell::sidebar_sync::on().then(|| state(s).doc.clone());
    f(&mut state_mut(s).doc);
    prune_live_rects(s);
    save(s);
    if let Some(before) = before {
        crate::shell::sidebar_sync::sections_changed(s, &before, removed);
    }
}

/// Another window changed the shared sections: this one shows `doc`, its tabs in the list's
/// order and its sections in the doc's. Whether anything changed.
pub fn adopt(s: &mut App, doc: Doc) -> bool {
    if state(s).doc == doc {
        return false;
    }
    state_mut(s).doc = doc;
    prune_live_rects(s);
    lay_tabs(s);
    true
}

/// The window's tabs in the list's order, after its sections or project groups moved.
fn lay_tabs(s: &mut App) {
    let mut order: Vec<String> = s.tabs.iter().filter(|t| crate::tabs::pins::holds(s, t)).map(Tab::uid).collect();
    let mut items = ops::canonical_items(s);
    model::sort_sections(&mut items, &state(s).doc);
    order.extend(model::split(items).1);
    arrange_tabs(s, &order, true);
}

/// Another app changed the sections. The steps ⌘Z had would take its change back, so they go.
pub(crate) fn follow(s: &mut App, doc: Doc) -> bool {
    if !adopt(s, doc) {
        return false;
    }
    let st: &mut SectionsState = state_mut(s);
    st.history = Default::default();
    save(s);
    true
}

/// Another app put the tabs in `order` (uids).
pub(crate) fn follow_tabs(s: &mut App, order: &[String]) {
    arrange_tabs(s, order, true);
    if super::on(s) {
        lay_tabs(s);
    }
}

/// Another app put the project groups in `order`.
pub(crate) fn follow_group_order(s: &mut App, order: Vec<String>) -> bool {
    if state(s).group_order == order {
        return false;
    }
    state_mut(s).group_order = order;
    lay_tabs(s);
    save(s);
    true
}
