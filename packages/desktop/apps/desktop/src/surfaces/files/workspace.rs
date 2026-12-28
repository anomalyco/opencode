//! App entry points for workspace file tabs, links, search, and previews.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_feature_files::{FilesHost, data};
use rune::Tx;

use super::{app_link_directory, reply, split};
use crate::App;

impl App {
    /// Whether any concrete `file:*` tab or the workspace file tree is currently visible.
    pub(crate) fn files_visible(&self) -> bool {
        split::ready_module(self).is_some_and(|m| (m.files_visible)(self))
    }

    /// Returns `(session_id, Some(file_path) | None /* file:open */)` when a `file:*` tab is active & visible:
    /// the routed session, which the tab draws for (a subagent on its root's strip).
    pub fn active_file_tab(&self) -> Option<(String, Option<String>)> {
        if !(self.side_open() || self.fixture_run.stage.is_some()) {
            return None;
        }
        let view_sid = self.active_session_id()?;
        let plugins = rune::Tracked::untracked(&self.plugins);
        let (_, fp) = plugins.running().find(|(_, p)| p.manifest.id == "file")?;
        let (no_panels, all_list, builtin_main_list) = {
            let c = fp.half.contribs.borrow();
            let all_list = c.panels.iter().all(|p| p.f("list").is_some());
            let builtin_main = fp.half.is_builtin("file")
                && c.panels.len() == 1
                && c.panels[0].spec.id == "main"
                && c.panels[0].f("list").is_some()
                && c.panels[0].f("enabled").is_none()
                && c.panels[0].spec.enabled != Some(false);
            (c.panels.is_empty(), all_list, builtin_main)
        };
        if no_panels || (all_list && fp.adopted_script().is_none()) {
            return None;
        }
        let panel_sid = self.panel_root(view_sid);
        let side = self.kernel.slots.get(&crate::panels::SIDE);
        let stored = side.sessions.get(panel_sid).map(|st| &st.tab_state.tabs);
        if all_list && stored.is_none_or(|s| !s.all.iter().any(|k| k.starts_with("file:"))) {
            return None;
        }
        if let Some(stored) = stored
            && let Some(act) = stored.active.as_deref()
            && stored.all.iter().any(|k| k == act)
        {
            if let Some(id) = act.strip_prefix("file:") {
                if builtin_main_list {
                    if id == data::OPEN_TAB_ID {
                        return Some((view_sid.to_owned(), None));
                    }
                    if let Some(path) = data::file_tab_path(id) {
                        return Some((view_sid.to_owned(), Some(path)));
                    }
                }
            } else if let Some((plugin, tab_id)) = act.split_once(':')
                && let Some((_, other)) = plugins.running().find(|(_, p)| p.manifest.id == plugin)
                && reply::active_non_file_tab_listed(self, plugins, other, plugin, tab_id, view_sid, stored)
            {
                return None;
            }
        }
        let reg = self.resolve_side_region()?;
        let act = reg.active.as_deref()?;
        let id = act.strip_prefix("file:")?;
        if id == data::OPEN_TAB_ID {
            Some((reg.view_session.clone(), None))
        } else {
            data::file_tab_path(id).map(|p| (reg.view_session.clone(), Some(p)))
        }
    }

    pub fn ensure_workspace_files(&mut self, session_id: &str) { split::ensure_workspace_files(self, session_id); }
    pub fn refresh_workspace_tree(&mut self, session_id: &str, force: bool) { split::refresh_workspace_tree(self, session_id, force); }
    pub fn toggle_workspace_dir(&mut self, dir_path: &str) { split::toggle_workspace_dir(self, dir_path); }
    pub fn ensure_file_loaded(&mut self, session_id: &str, path: &str) { split::ensure_file_loaded(self, session_id, path); }
    pub fn open_workspace_file(&mut self, path: &str, preview: bool, line: Option<u32>, tx: &mut Tx) {
        split::open_file_at(self, path, preview, line.map(|l| (l, l)), opencode_feature_files::ops::OpenOrigin::Elsewhere, tx);
    }
    pub fn open_workspace_file_at(&mut self, path: &str, preview: bool, lines: Option<(u32, u32)>, tx: &mut Tx) {
        split::open_file_at(self, path, preview, lines, opencode_feature_files::ops::OpenOrigin::Elsewhere, tx);
    }
    pub fn open_workspace_file_at_from(&mut self, path: &str, preview: bool, lines: Option<(u32, u32)>, origin: opencode_feature_files::ops::OpenOrigin, tx: &mut Tx) {
        split::open_file_at(self, path, preview, lines, origin, tx);
    }
    pub fn open_workspace_file_for_session(&mut self, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx) {
        split::open_file_for_session(self, sid, path, preview, lines, steal_focus, opencode_feature_files::ops::OpenOrigin::Elsewhere, tx);
    }
    pub fn open_workspace_file_from(&mut self, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, origin: opencode_feature_files::ops::OpenOrigin, tx: &mut Tx) {
        split::open_file_for_session(self, sid, path, preview, lines, steal_focus, origin, tx);
    }
    pub fn open_workspace_file_viewer(&mut self, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx) {
        split::open_file_viewer(self, sid, path, preview, lines, steal_focus, tx);
    }
    pub fn open_workspace_file_source(&mut self, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx) {
        split::open_file_source(self, sid, path, preview, lines, steal_focus, tx);
    }
    pub fn filtered_sidebar_files(&self, session_id: &str) -> Vec<String> {
        split::ready_module(self).map_or_else(Vec::new, |m| (m.filtered_sidebar_files)(self, session_id))
    }
    pub fn filtered_files(&self, session_id: &str, query: &str) -> Vec<String> {
        split::ready_module(self).map_or_else(Vec::new, |m| (m.filtered_files)(self, session_id, query))
    }
    pub fn submit_files_filter(&mut self, tx: &mut Tx) { split::submit_files_filter(self, tx); }
    pub fn request_sidebar_file_search(&mut self) { split::request_sidebar_file_search(self); }
    pub fn request_file_search(&mut self, session_id: &str, query: &str) { split::request_file_search(self, session_id, query); }
    pub fn link_directory(&self, sid: &str) -> String { app_link_directory(self, sid) }
    pub fn open_reply_link(&mut self, href: &str, tx: &mut Tx) { split::open_reply_link(self, href, opencode_feature_files::ops::OpenOrigin::Timeline, tx); }

    /// Handles `Links:Open` from a third-party plugin or any tool-scoped call: refuses raw UNC,
    /// `file://`, `oc-preview://`, `workspace://`, and `artifact://` links; opens relative
    /// workspace files strictly in the Files source viewer (never minting an `oc-preview://`
    /// grant); ignores outside local files; and routes regular web links safely (refusing
    /// same-server artifact URLs and marking tool-opened tabs `agent_driven`).
    pub fn open_restricted_plugin_link(&mut self, sid: Option<&str>, href: &str, agent: bool, tx: &mut Tx) {
        let trimmed = href.trim();
        if trimmed.is_empty()
            || browser_policy::is_raw_unc_href(trimmed)
            || browser_policy::is_file_scheme(trimmed)
            || browser_policy::preview::is_preview_scheme(trimmed)
            || browser_policy::preview::is_workspace_scheme(trimmed)
            || browser_policy::preview::is_artifact_scheme(trimmed)
        {
            return;
        }
        let Some(sid) = sid.map(str::to_owned) else { return };
        let dir = app_link_directory(self, &sid);
        let home = FilesHost::home_directory(self).into_owned();
        match crate::files::links::classify(trimmed, "", &dir, &home) {
            crate::files::links::Link::Inside { path, lines, .. }
            | crate::files::links::Link::Skill { path, lines }
            | crate::files::links::Link::Machine { path, lines } => {
                self.open_workspace_file_source(&sid, &path, false, lines, true, tx);
            }
            crate::files::links::Link::Web(url) => {
                let is_http = url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
                    || url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
                if !is_http {
                    if !agent && browser_policy::classify_app_link(&url, browser_policy::AppSchemeSource::Conversation).is_some() {
                        tx.copy(url.clone());
                        crate::status_toast::say(self, opencode_i18n::t!("common.copied").to_owned(), String::new());
                    }
                    return;
                }
                self.route_plugin_web_or_app_link(Some(&sid), &url, crate::browser::links::LinkSource::Chat, agent, tx);
            }
            crate::files::links::Link::Heading(_) | crate::files::links::Link::Outside { .. } => {}
        }
    }

    pub fn open_link(&mut self, sid: &str, from: Option<&str>, href: &str, tx: &mut Tx) { split::open_link(self, sid, from, href, tx); }
    pub fn reply_code_links(&self, session: &str, body: &str, live: bool) -> Option<Rc<HashMap<String, Option<String>>>> {
        if let Some(m) = split::ready_module(self) { return (m.reply_code_links)(self, session, body, live); }
        if !live && self.live() && split::has_code_path_candidate(body) { split::request_load_from_render(self, false); }
        None
    }
    pub fn toggle_rendered(&mut self, sid: &str, path: &str, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) { (m.toggle_rendered)(self, sid, path, tx); }
    }
    pub fn set_file_wrap(&mut self, sid: &str, path: &str, wrap: bool) {
        if let Some(m) = split::ready_module(self) { (m.set_file_wrap)(self, sid, path, wrap); }
    }
    pub fn sync_rendered_find(&mut self, sid: &str, path: &str, tx: &mut Tx) -> bool {
        split::ready_module(self).is_some_and(|m| (m.sync_rendered_find)(self, sid, path, tx))
    }
    pub fn file_find_step(&mut self, sid: &str, path: &str, forward: bool, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) { (m.file_find_step)(self, sid, path, forward, tx); }
    }
    pub fn scroll_to_heading(&mut self, sid: &str, path: &str, anchor: &str, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) { (m.scroll_to_heading)(self, sid, path, anchor, tx); }
    }
}