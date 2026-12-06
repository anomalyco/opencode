//! Borrowed-lookup keys and dep-hashing helpers for `panels::answer` and `panels::listed` caches.

use std::borrow::Borrow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_spec::PanelTab;
use rune_psychoscript::Data;

use super::surfaces::hash_dep_scoped;
use crate::App;
use crate::plugin_host::cx;

/// Owned composite key for `panels::answer` (`(plugin_id, key)`), enabling zero-alloc borrowed
/// lookup via `&(plugin, key)`.
#[derive(PartialEq, Eq)]
pub(crate) struct AnswerKey {
    pub(super) plugin: Rc<str>,
    pub(super) key: String,
}

impl AnswerKey {
    pub(crate) fn plugin(&self) -> &str {
        &self.plugin
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }
}

pub(super) trait AnswerKeyRef {
    fn parts(&self) -> (&str, &str);
}

impl AnswerKeyRef for AnswerKey {
    fn parts(&self) -> (&str, &str) {
        (&self.plugin, &self.key)
    }
}

impl AnswerKeyRef for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn AnswerKeyRef + 'a> for AnswerKey {
    fn borrow(&self) -> &(dyn AnswerKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn AnswerKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn AnswerKeyRef + '_ {}

impl Hash for dyn AnswerKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for AnswerKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// Owned composite key for `panels::listed` (`(plugin, panel, session)`), enabling zero-alloc
/// borrowed lookup via `&(plugin, panel, session)`.
#[derive(PartialEq, Eq)]
pub(crate) struct ListedKey {
    pub(super) plugin: String,
    pub(super) panel: String,
    pub(super) session: String,
}

impl ListedKey {
    pub(crate) fn session(&self) -> &str {
        &self.session
    }
}

pub(super) trait ListedKeyRef {
    fn parts(&self) -> (&str, &str, &str);
}

impl ListedKeyRef for ListedKey {
    fn parts(&self) -> (&str, &str, &str) {
        (&self.plugin, &self.panel, &self.session)
    }
}

impl ListedKeyRef for (&str, &str, &str) {
    fn parts(&self) -> (&str, &str, &str) {
        (self.0, self.1, self.2)
    }
}

impl<'a> Borrow<dyn ListedKeyRef + 'a> for ListedKey {
    fn borrow(&self) -> &(dyn ListedKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn ListedKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn ListedKeyRef + '_ {}

impl Hash for dyn ListedKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for ListedKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

pub(crate) type AnswerEntry = (u64, Option<Data>, Vec<cx::Dep>);

/// An instance panel's `list` answer and what it was asked on: the script's version, the open
/// tabs, and what the call read (`cx::Dep`) as it read it.
pub(crate) struct Listed {
    pub(super) asked: u64,
    pub(super) reads: Vec<cx::Dep>,
    pub(super) read: u64,
    pub(super) tabs: Rc<[PanelTab]>,
}

/// Whether stamping `deps` can re-enter `app.side_width` -> `panels::wide` -> `panels::answer`.
pub(super) fn deps_may_reenter(deps: &[cx::Dep]) -> bool {
    deps.iter().any(|d| matches!(d, cx::Dep::SideWidth | cx::Dep::Sidebar))
}

/// Hashes cached `panel_answers` and `panel_listed` deps into `h`, scoping `panel_listed` to
/// `sessions` (`[active_sid, shown_sid, panel_sid, shown_panel_sid]`; all entries are hashed when
/// `sessions[0]` is `None`). Defers `Dep::SideWidth` (`defer.0`) and `Dep::Sidebar` (`defer.1`)
/// so callers invoke `app.side_width` only after every `RefCell` borrow guard drops.
pub(crate) fn hash_cached_deps(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    sessions: [Option<&str>; 4],
    defer: &mut (bool, bool),
    h: &mut impl Hasher,
) {
    let mut hash_deps = |deps: &[cx::Dep]| {
        for dep in deps {
            match dep {
                cx::Dep::SideWidth => defer.0 = true,
                cx::Dep::Sidebar => defer.1 = true,
                _ => hash_dep_scoped(app, plugins, dep, h),
            }
        }
    };
    for (_, _, deps) in plugins.panel_answers.borrow().values() {
        hash_deps(deps);
    }
    for (key, entry) in plugins.panel_listed.borrow().iter() {
        let sid = key.session();
        if sessions[0].is_some() && !sid.is_empty() && !sessions.contains(&Some(sid)) {
            continue;
        }
        hash_deps(&entry.reads);
    }
}
