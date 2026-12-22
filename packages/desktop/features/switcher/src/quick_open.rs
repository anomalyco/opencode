//! ⌘O, Quick Open (`DialogSessionSearch projects`, `shell/commands/session-search.tsx`): the
//! search dialog's Projects tab. It lists every project the servers know, the ones this client
//! used first, most recent first; with a query, each one whose name or folder holds it. Choosing
//! a project shows its sessions, a new session there first (`scope::drill`).

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::LowerQuery;
use opencode_ui::keymap::Bind;
use rune::{KeyEvent, Tx};

use crate::entries::{Action, Entry};
use crate::{SwitcherHost, SwitcherMode, close_with_tx, open_with_tx, servers};


/// `RECENT_PROJECT_LIMIT`: the projects an empty query lists without the unified dialog.
pub const RECENT_PROJECTS: usize = 5;

/// Opens the palette as Quick Open.
pub fn open_quick_open(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    tx.instant();
    open_with_tx(host, SwitcherMode::QuickOpen, tx);
}

/// ⌘O while the palette is open: closes Quick Open, or turns another mode into it. A closed
/// palette leaves the key to the window's `quick.open` command, so the project dialog and the
/// draft's project picker keep it for Add project.
pub(crate) fn key(host: &mut dyn SwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.switcher().is_open() || !Bind::QuickOpen.matches_tx(ev, tx) {
        return false;
    }
    if host.unified_search() {
        tx.instant();
        if host.switcher().pick.is_some() {
            crate::scope::cancel_pick(host, tx);
        } else {
            crate::scope::open_pick(host, Some(tx));
        }
        return true;
    }
    if host.switcher().mode == SwitcherMode::QuickOpen {
        tx.instant();
        close_with_tx(host, true, tx);
    } else {
        open_quick_open(host, tx);
    }
    true
}

enum Filter<'a> {
    Recent,
    All,
    Query { query: LowerQuery<'a>, crosses_sep: bool },
}

/// The project rows for `q`, every server's: this client's used ones first, most recent first,
/// then the others; each one that matches once something is typed. Without the unified dialog
/// (`unified_search`) an empty query lists only the first few used ones, as Quick Open did.
pub(crate) fn projects(host: &dyn SwitcherHost, q: &str) -> Vec<Entry> {
    let trimmed = q.trim();
    let every = host.unified_search() || !q.is_empty();
    let filter = if !every {
        Filter::Recent
    } else if trimmed.is_empty() {
        Filter::All
    } else {
        // `palette.session.location` joins `<directory>` and `<server>` with `" · "` (plus bidi
        // isolates `U+2068`/`U+2069` in RTL locales); a trimmed query can span the join only if it
        // contains one of those characters.
        Filter::Query {
            query: LowerQuery::new(trimmed),
            crosses_sep: trimmed.contains(['·', '\u{2068}', '\u{2069}']),
        }
    };
    let own = host.active_server();
    let own_tag = servers::own_tag(host);
    let (used, other) = host.listed_projects();
    let mut out = Vec::new();
    push_projects(&mut out, &own, own_tag.as_deref(), used.into_iter().chain(other.into_iter().filter(|_| every)), &filter);
    for r in &host.switcher().remotes {
        if !every && out.len() >= RECENT_PROJECTS {
            break;
        }
        push_projects(&mut out, &r.server, r.tag.as_deref(), r.used.iter().chain(r.other.iter().filter(|_| every)), &filter);
    }
    out
}

fn push_projects<'a>(
    out: &mut Vec<Entry>,
    server: &ServerKey,
    tag: Option<&str>,
    projects: impl Iterator<Item = &'a Project>,
    filter: &Filter<'_>,
) {
    match filter {
        Filter::Recent => {
            let remain = RECENT_PROJECTS.saturating_sub(out.len());
            out.extend(projects.take(remain).map(|p| entry(server, tag, p, None)));
        }
        Filter::All => out.extend(projects.map(|p| entry(server, tag, p, None))),
        Filter::Query { query, crosses_sep } => {
            let tag_matches = tag.is_some_and(|t| query.matches(t));
            for p in projects {
                let description = if tag_matches || query.matches(title_str(p)) || query.matches(&p.directory) {
                    None
                } else if *crosses_sep && tag.is_some() {
                    let located = servers::located(&p.directory, tag);
                    if !query.matches(&located) {
                        continue;
                    }
                    Some(located)
                } else {
                    continue;
                };
                out.push(entry(server, tag, p, description));
            }
        }
    }
}

pub(crate) fn title_str(p: &Project) -> &str {
    if !p.name.is_empty() {
        return &p.name;
    }
    let base = opencode_kit::path::basename(&p.directory);
    if base.is_empty() { &p.directory } else { base }
}

/// A project's row: its name and avatar, and its folder, with its server's name once two or more
/// are searched.
fn entry(server: &ServerKey, tag: Option<&str>, p: &Project, description: Option<String>) -> Entry {
    Entry {
        key: format!("project:{server}:{}", p.directory),
        action: Action::Project { server: server.clone(), id: p.id.clone(), directory: p.directory.clone() },
        title: title_str(p).to_owned(),
        project: p.id.clone(),
        description: description.unwrap_or_else(|| servers::located(&p.directory, tag)),
        hint: None,
        chord: None,
        group: t!("palette.group.projects"),
        updated: None,
        open: false,
        archived: false,
    }
}
