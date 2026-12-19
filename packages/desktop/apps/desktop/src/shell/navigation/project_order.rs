//! Pinned project groups shared by the session list and the open-tab groups. Drag order lives
//! in `tabs::sections::group_order`; pinning keeps chosen projects ahead of it.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::json;

use crate::App;

const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "navigation.projectFolders";

#[derive(Clone, Default)]
pub(crate) struct Preferences {
    pinned: Vec<String>,
    version: u64,
}

thread_local! {
    static STORE: RefCell<Option<Rc<Preferences>>> = const { RefCell::new(None) };
}

pub(crate) fn id(server: &str, project: &str) -> String {
    format!("project:{server}\0{project}")
}

pub(crate) fn preferences() -> Rc<Preferences> {
    STORE.with_borrow_mut(|store| {
        // The first window can render before the full database has joined.
        if store.is_none() && !crate::storage::is_ready() {
            return Rc::new(Preferences::default());
        }
        store.get_or_insert_with(|| {
            let saved = crate::storage::json(GLOBAL, KEY).unwrap_or_default();
            let pinned = saved["pinned"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            Rc::new(Preferences { pinned, version: 0 })
        }).clone()
    })
}

pub(crate) fn version() -> u64 {
    STORE.with_borrow(|store| store.as_ref().map_or_else(
        || u64::from(crate::storage::is_ready()),
        |p| p.version.wrapping_add(1),
    ))
}

impl Preferences {
    pub(crate) fn pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|item| item == id)
    }
}

fn update(s: &App, f: impl FnOnce(&mut Preferences)) {
    let mut prefs = preferences().as_ref().clone();
    f(&mut prefs);
    prefs.version = prefs.version.wrapping_add(1);
    if s.persists() {
        crate::storage::set_json(GLOBAL, KEY, &json!({ "pinned": prefs.pinned }));
    }
    STORE.with_borrow_mut(|store| *store = Some(Rc::new(prefs)));
    if s.kernel.slots.try_get(&super::NEW_NAV).is_some() {
        s.kernel.slots.touch(&super::NEW_NAV);
    }
    if s.kernel.slots.try_get(&crate::tabs::sections::SECTIONS).is_some() {
        s.kernel.slots.touch(&crate::tabs::sections::SECTIONS);
    }
}

pub(crate) fn toggle_pin(s: &App, id: &str) {
    update(s, |prefs| {
        if prefs.pinned(id) {
            prefs.pinned.retain(|item| item != id);
        } else {
            prefs.pinned.push(id.to_owned());
        }
    });
}
