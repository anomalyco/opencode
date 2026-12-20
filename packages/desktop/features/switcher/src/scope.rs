//! The session tabs' project scope: the project the query names, offered at the field's end, and
//! the one the search is narrowed to, a chip before the query (`view/scope.rs`).

use std::ops::Range;

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::{TextEdit, Tx};

use opencode_i18n::t;

use crate::entries::{Action, Entry, contains_fold};
use crate::{SwitcherHost, SwitcherMode, quick_open, servers, shown};

/// The project a session search is narrowed to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProjectFilter {
    pub server: ServerKey,
    pub id: String,
}

/// The session tabs list a project's sessions; the other tabs keep the filter for them.
fn applies(mode: SwitcherMode) -> bool {
    matches!(mode, SwitcherMode::Sessions | SwitcherMode::Archived)
}

/// The filter the open tab is narrowed to.
pub(crate) fn active(host: &dyn SwitcherHost) -> Option<&ProjectFilter> {
    let sw = host.switcher();
    sw.filter.as_ref().filter(|_| applies(sw.mode) && host.unified_search())
}

/// Narrows the session tabs to `filter`, or to every project with None: the servers are asked
/// again and the list starts from its first row. The field keeps the keys and its query.
pub(crate) fn set(host: &mut dyn SwitcherHost, filter: Option<ProjectFilter>, tx: &mut Tx) {
    let now = tx.clock();
    let sw = host.switcher_mut();
    sw.filter = filter;
    sw.fetch.cancel();
    sw.sessions = Default::default();
    sw.loaded.clear();
    sw.loaded_rev = sw.loaded_rev.wrapping_add(1);
    sw.matches_cache.get_mut().clear();
    for remote in &mut sw.remotes {
        remote.reset_query();
    }
    sw.active.clear();
    *sw.order.get_mut() = Default::default();
    sw.shown.step(shown::Event::Opened { now });
    sw.search.focused = true;
    tx.instant();
    tx.scroll_to_y("switcher-scroll", 0.0);
    tx.focus("switcher-input", false);
}

/// Picking a project: the Sessions tab narrowed to it, from an empty query (the name typed to
/// find it has done its work).
pub(crate) fn drill(host: &mut dyn SwitcherHost, filter: ProjectFilter, tx: &mut Tx) {
    let sw = host.switcher_mut();
    sw.search = TextEdit::new("");
    sw.filter = Some(filter);
    sw.query_changed();
    crate::tabs::switch(host, SwitcherMode::Sessions, tx);
}

/// The Sessions tab narrowed to a project offers a new session there first, while nothing is
/// typed: picking a project and pressing Enter twice starts one, as Quick Open's single Enter did.
pub(crate) fn new_session(host: &dyn SwitcherHost, q: &str, group: &'static str) -> Option<Entry> {
    if host.switcher().mode != SwitcherMode::Sessions || !q.trim().is_empty() {
        return None;
    }
    let filter = active(host)?;
    let project = chosen(host, filter)?;
    Some(Entry {
        key: format!("new-session:{}:{}", filter.server, project.directory),
        action: Action::NewSession { server: filter.server.clone(), directory: project.directory.clone() },
        title: t!("command.session.new").to_owned(),
        project: project.id.clone(),
        description: name(host, &filter.server, Some(project), &filter.id),
        hint: None,
        chord: None,
        group,
        updated: None,
        open: false,
        archived: false,
    })
}

/// The project `filter` names, from its server's list.
pub(crate) fn chosen<'a>(host: &'a dyn SwitcherHost, filter: &ProjectFilter) -> Option<&'a Project> {
    if filter.server == host.active_server() {
        return host.project(&filter.id);
    }
    host.switcher().remotes.iter().find(|r| r.server == filter.server).and_then(|r| r.project(&filter.id))
}

/// What the field calls a project: its name, with its server's once two or more are searched.
pub(crate) fn name(host: &dyn SwitcherHost, server: &ServerKey, project: Option<&Project>, fallback: &str) -> String {
    let tag = if *server == host.active_server() {
        servers::own_tag(host)
    } else {
        host.switcher().remotes.iter().find(|r| r.server == *server).and_then(|r| r.tag.clone())
    };
    servers::located(project.map_or(fallback, quick_open::title_str), tag.as_deref())
}

/// A project the typed query names, and the word that names it.
pub(crate) struct Suggestion<'a> {
    pub server: ServerKey,
    pub project: &'a Project,
    word: Range<usize>,
}

/// The project a session tab offers to narrow to: the one the query's last matching word names.
/// A whole name comes before a name that starts with the word, and that before a name with a
/// word that does; three letters or more start a name, so a first syllable offers nothing.
/// None once the search is narrowed, or with fewer than two projects to tell apart.
pub(crate) fn suggestion(host: &dyn SwitcherHost) -> Option<Suggestion<'_>> {
    let sw = host.switcher();
    let query = sw.search.text.as_str();
    if sw.filter.is_some() || !applies(sw.mode) || query.trim().is_empty() || !host.unified_search() {
        return None;
    }
    let (used, other) = host.listed_projects();
    let mine = used.into_iter().chain(other).map(|project| (None, project));
    let theirs = sw.remotes.iter().flat_map(|r| r.projects.iter().map(move |project| (Some(&r.server), project)));
    let all: Vec<(Option<&ServerKey>, &Project)> = mine.chain(theirs).collect();
    if all.len() < 2 {
        return None;
    }
    let mut end = query.len();
    for word in query.split_whitespace().rev() {
        let start = query[..end].rfind(word)?;
        end = start;
        let letters = word.chars().count();
        let needle = word.to_lowercase();
        let rank = |project: &Project| {
            let name = quick_open::title_str(project);
            if letters < 2 || !contains_fold(name, &needle) {
                return None;
            }
            let name = name.to_lowercase();
            match () {
                () if name == needle => Some(0u8),
                () if letters < 3 => None,
                () if name.starts_with(&needle) => Some(1),
                () if name.split(|c: char| !c.is_alphanumeric()).any(|part| part.starts_with(&needle)) => Some(2),
                () => None,
            }
        };
        let Some((_, at)) = all.iter().enumerate().filter_map(|(at, (_, project))| Some((rank(project)?, at))).min() else {
            continue;
        };
        let (server, project) = all[at];
        return Some(Suggestion { server: server.cloned().unwrap_or_else(|| host.active_server()), project, word: start..start + word.len() });
    }
    None
}

/// Tab: narrows the search to the project the query names and takes its word out of the query.
pub(crate) fn accept(host: &mut dyn SwitcherHost, tx: &mut Tx) -> bool {
    let Some(found) = suggestion(host) else { return false };
    let filter = ProjectFilter { server: found.server.clone(), id: found.project.id.clone() };
    let query = host.switcher().search.text.as_str();
    let rest = [query[..found.word.start].trim(), query[found.word.end..].trim()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let sw = host.switcher_mut();
    sw.search = TextEdit::new(&rest);
    sw.search.anchor = rest.len();
    sw.search.focus = rest.len();
    sw.query_changed();
    set(host, Some(filter), tx);
    true
}