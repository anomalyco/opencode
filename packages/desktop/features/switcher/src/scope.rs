//! The search dialog's project filter and inline project picker: shown on the right of the tab
//! strip (`view/scope.rs`), opened by clicking it, pressing `⌘O`/`Ctrl+O`, or typing `project:`.

use std::ops::Range;

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::LowerQuery;
use rune::{TextEdit, Tx};

use crate::entries::{Action, Entry};
use crate::{Switcher, SwitcherHost, SwitcherMode, quick_open, servers, shown};

const INLINE_PREFIX: &str = "project:";

/// The project a search is narrowed to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProjectFilter {
    pub server: ServerKey,
    pub id: String,
}

/// State of the explicit inline project-filter picker (`All projects ⌄` or `⌘O`/`Ctrl+O`).
#[derive(Clone, Debug)]
pub(crate) struct Pick {
    /// Tab to return to on cancel (`None` when `⌘O` opened the dialog from closed).
    pub return_to: Option<SwitcherMode>,
    /// Tab to land on after picking a project (`Commands` and `None` land on `Sessions`).
    pub target: SwitcherMode,
    /// Query typed before opening the picker, restored on pick or cancel.
    pub saved: String,
}

/// An active `project:<needle>` token under the caret in `Switcher::search`.
pub(crate) struct InlineToken<'a> {
    pub range: Range<usize>,
    pub needle: &'a str,
}

/// Modes whose sessions obey the project filter.
pub(crate) fn applies(mode: SwitcherMode) -> bool {
    matches!(mode, SwitcherMode::Sessions | SwitcherMode::Archived)
}

/// The filter the open session search is narrowed to (inactive in `>` command mode).
pub(crate) fn active(host: &dyn SwitcherHost) -> Option<&ProjectFilter> {
    let sw = host.switcher();
    let unified = host.unified_search();
    sw.filter.as_ref().filter(|_| unified && applies(sw.mode) && !sw.is_command_mode(unified))
}

/// Whether `server` / `id` is the currently selected project filter.
pub(crate) fn is_checked(host: &dyn SwitcherHost, server: &ServerKey, id: &str) -> bool {
    host.switcher().filter.as_ref().is_some_and(|f| f.server == *server && f.id == id)
}

/// Whether at least two projects exist across this and other searched servers.
pub(crate) fn has_projects(host: &dyn SwitcherHost) -> bool {
    let (used, other) = host.listed_projects();
    let remote: usize = host.switcher().remotes.iter().map(|r| r.projects.len()).sum();
    used.len() + other.len() + remote >= 2
}

/// Parses an active `project:<needle>` token around the caret when the explicit picker isn't open.
pub(crate) fn inline_token_in(sw: &Switcher) -> Option<InlineToken<'_>> {
    if sw.pick.is_some() || !applies(sw.mode) || sw.is_command_mode(true) {
        return None;
    }
    let text = sw.search.text.as_str();
    let caret = sw.search.focus.min(text.len());
    if sw.search.anchor != sw.search.focus || !text.is_char_boundary(caret) {
        return None;
    }
    let start = text[..caret]
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + text[i..].chars().next().map_or(1, char::len_utf8));
    let end = text[caret..].find(char::is_whitespace).map_or(text.len(), |i| caret + i);
    let token = &text[start..end];
    let prefix = token.get(..INLINE_PREFIX.len())?;
    prefix.eq_ignore_ascii_case(INLINE_PREFIX).then_some(InlineToken { range: start..end, needle: &token[INLINE_PREFIX.len()..] })
}

pub(crate) fn inline_token(host: &dyn SwitcherHost) -> Option<InlineToken<'_>> {
    host.unified_search().then(|| inline_token_in(host.switcher())).flatten()
}

pub(crate) fn explicit_pick(host: &dyn SwitcherHost) -> bool {
    host.unified_search() && host.switcher().pick.is_some()
}

pub(crate) fn picking(host: &dyn SwitcherHost) -> bool {
    host.switcher().is_picking_project(host.unified_search())
}

/// The query filtering the project picker, when either the explicit picker or `project:` is open.
pub(crate) fn pick_query(host: &dyn SwitcherHost) -> Option<&str> {
    if !host.unified_search() {
        return None;
    }
    let sw = host.switcher();
    if sw.pick.is_some() {
        return Some(sw.query());
    }
    inline_token_in(sw).map(|tok| tok.needle.trim())
}

fn strip_range(text: &str, range: Range<usize>) -> (String, usize) {
    let before = text[..range.start].trim_end();
    let after = text[range.end..].trim_start();
    match (before.is_empty(), after.is_empty()) {
        (true, true) => (String::new(), 0),
        (true, false) => (after.to_owned(), 0),
        (false, true) => (before.to_owned(), before.len()),
        (false, false) => (format!("{before} {after}"), before.len()),
    }
}

pub(crate) fn set_input(sw: &mut Switcher, value: &str, caret: usize) {
    sw.search = TextEdit::new(value);
    sw.search.anchor = caret;
    sw.search.focus = caret;
    sw.search.focused = true;
    sw.query_changed();
}

pub(crate) fn reset_list(host: &mut dyn SwitcherHost, now: f64, tx: Option<&mut Tx>) {
    let sw = host.switcher_mut();
    sw.active.clear();
    *sw.order.get_mut() = Default::default();
    sw.matches_cache.get_mut().clear();
    sw.shown.step(shown::Event::Opened { now });
    sw.search.focused = true;
    if let Some(tx) = tx {
        tx.instant();
        tx.scroll_to_y("switcher-scroll", 0.0);
        tx.focus("switcher-input", false);
    }
}

/// Opens the inline project-filter picker while preserving the current tab and typed query.
pub(crate) fn open_pick(host: &mut dyn SwitcherHost, mut tx: Option<&mut Tx>) {
    if !host.unified_search() || host.switcher().pick.is_some() {
        return;
    }
    if let Some(tx) = tx.as_deref_mut()
        && !matches!(host.switcher().remote_seeds, servers::RemoteSeeds::Ready)
    {
        servers::ensure_full(host, tx);
    }
    let (saved, seed, cur) = {
        let sw = host.switcher();
        let text = sw.search.text.as_str();
        let (saved, seed) = match inline_token_in(sw) {
            Some(tok) => (strip_range(text, tok.range).0, tok.needle.to_owned()),
            None => (text.to_owned(), String::new()),
        };
        (saved, seed, sw.mode)
    };
    let target = if applies(cur) { cur } else { SwitcherMode::Sessions };
    let now = tx.as_ref().map_or_else(|| host.clock(), |t| t.clock());
    let seed_len = seed.len();
    {
        let sw = host.switcher_mut();
        sw.pick = Some(Pick { return_to: Some(cur), target, saved });
        set_input(sw, &seed, seed_len);
    }
    reset_list(host, now, tx);
}

/// Exits the explicit project picker, restoring the prior query (or closing if `⌘O` opened it).
pub(crate) fn cancel_pick(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    let Some(pick) = host.switcher_mut().pick.take() else { return };
    if pick.return_to.is_none() {
        crate::close_with_tx(host, true, tx);
        return;
    }
    let len = pick.saved.len();
    set_input(host.switcher_mut(), &pick.saved, len);
    reset_list(host, tx.clock(), Some(tx));
}

/// Strips an active `project:…` token on Escape without closing the dialog.
pub(crate) fn dismiss_inline(host: &mut dyn SwitcherHost, tx: &mut Tx) -> bool {
    let Some(range) = inline_token(host).map(|t| t.range) else { return false };
    let (rest, caret) = strip_range(host.switcher().search.text.as_str(), range);
    set_input(host.switcher_mut(), &rest, caret);
    reset_list(host, tx.clock(), Some(tx));
    true
}

/// Applies a picked project (or `All projects`) from the explicit picker, `project:`, or `All`.
pub(crate) fn choose(host: &mut dyn SwitcherHost, filter: Option<ProjectFilter>, tx: &mut Tx) {
    if let Some(pick) = host.switcher_mut().pick.take() {
        // Picking a project after opening the picker from `>` command mode lands in session search.
        let restored = if pick.saved.trim_start().starts_with('>') { "" } else { pick.saved.as_str() };
        let cur = host.switcher().mode;
        set_input(host.switcher_mut(), restored, restored.len());
        if cur != pick.target {
            host.switcher_mut().filter = filter;
            tx.instant();
            crate::open_with_tx(host, pick.target, tx);
            tx.focus("switcher-input", false);
        } else {
            set(host, filter, tx);
        }
        return;
    }
    if let Some(range) = inline_token(host).map(|t| t.range) {
        let (rest, caret) = strip_range(host.switcher().search.text.as_str(), range);
        set_input(host.switcher_mut(), &rest, caret);
        set(host, filter, tx);
        return;
    }
    match filter {
        Some(f) => drill(host, f, tx),
        None => set(host, None, tx),
    }
}

/// Rows shown while picking a project filter: `All projects` when matching, then every project.
pub(crate) fn picker_entries(host: &dyn SwitcherHost, q: &str) -> Vec<Entry> {
    let all_label = t!("home.projects.all");
    let show_all = q.is_empty() || LowerQuery::new(q).matches(all_label);
    let mut out = Vec::new();
    if show_all {
        out.push(Entry {
            key: "project:all".to_owned(),
            action: Action::AllProjects,
            title: all_label.to_owned(),
            project: String::new(),
            description: String::new(),
            hint: None,
            chord: None,
            group: t!("palette.group.projects"),
            updated: None,
            open: false,
            archived: false,
        });
    }
    out.extend(quick_open::projects(host, q));
    out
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
    for remote in &mut sw.remotes {
        remote.reset_query();
    }
    reset_list(host, now, Some(tx));
}

/// Picking a project row from `All`: the Sessions tab narrowed to it, from an empty query (the
/// name typed to find it has done its work).
pub(crate) fn drill(host: &mut dyn SwitcherHost, filter: ProjectFilter, tx: &mut Tx) {
    set_input(host.switcher_mut(), "", 0);
    if host.switcher().mode == SwitcherMode::Sessions {
        set(host, Some(filter), tx);
        return;
    }
    host.switcher_mut().filter = Some(filter);
    tx.instant();
    crate::open_with_tx(host, SwitcherMode::Sessions, tx);
    tx.focus("switcher-input", false);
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
