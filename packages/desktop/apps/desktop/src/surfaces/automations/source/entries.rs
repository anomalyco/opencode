//! Title resolution, sorting, filtering, and draft targeting for the Automations screen.

use opencode_kit::{model::AutomationAction, servers::ServerKey};
use std::collections::HashSet;

use super::super::format::{compare_automations, trigger_label};
use super::{AUTOMATIONS, CmdOffer, Entry, ServerState, entry_key};
use crate::App;

/// The title of session `id` on `server`, when the app knows it: from the server the window works
/// against, or from an open tab.
pub fn session_title(s: &App, server: &ServerKey, id: &str) -> Option<String> {
    if server == crate::servers::runtime::active(s)
        && let Some(info) = s.session(id)
        && !info.title.trim().is_empty()
    {
        return Some(info.title.to_string());
    }
    s.tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *server && t.id == id && !t.title.trim().is_empty())
        .map(|t| t.title.clone())
}

pub fn entries(s: &App) -> Vec<Entry> {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active_srv = crate::servers::runtime::active(s);
    let mut out = Vec::new();
    for (srv_key, srv) in &st.servers {
        let on_active = srv_key == active_srv;
        for row in &srv.rows {
            let project_name = if on_active {
                s.projects
                    .iter()
                    .find(|p| {
                        p.id == row.project_id
                            && (row.project_id != "global" || p.directory == row.directory)
                    })
                    .map(|p| p.name.clone())
            } else {
                None
            }
            // An unknown project's ID is a hash; its folder name reads better
            // (packages/app/src/automations/model.ts:projectName).
            .unwrap_or_else(|| {
                row.directory
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .map_or_else(|| row.directory.clone(), str::to_owned)
            });
            let creator = row
                .session_id
                .as_deref()
                .and_then(|id| session_title(s, srv_key, id));
            let recipient = match &row.action {
                AutomationAction::Prompt {
                    to: opencode_kit::model::AutomationTarget::Session(id),
                    ..
                } => session_title(s, srv_key, id),
                _ => None,
            };
            out.push(Entry {
                key: entry_key(srv_key, &row.id),
                server: srv_key.clone(),
                project_name,
                creator,
                recipient,
                trigger: trigger_label(row),
                row: row.clone(),
            });
        }
    }
    out.sort_by(|a, b| compare_automations(&a.row, &b.row));
    out
}

pub fn filtered_entries<'a>(s: &App, all: &'a [Entry]) -> Vec<&'a Entry> {
    let raw = s.kernel.slots.get(&AUTOMATIONS).query.text.trim();
    if raw.is_empty() {
        return all.iter().collect();
    }
    let needle = raw.to_lowercase();
    let mut hay = String::new();
    all.iter()
        .filter(|e| {
            hay.clear();
            let mut push = |part: &str| {
                if !part.is_empty() {
                    hay.push(' ');
                    hay.push_str(part);
                }
            };
            push(&e.row.name);
            push(&e.row.id);
            push(&e.trigger);
            push(&e.project_name);
            push(&e.row.directory);
            if let Some(c) = &e.creator {
                push(c);
            }
            if let Some(r) = &e.recipient {
                push(r);
            }
            if let Some(id) = &e.row.session_id {
                push(id);
            }
            if let AutomationAction::Prompt {
                to: opencode_kit::model::AutomationTarget::Session(id),
                ..
            } = &e.row.action
            {
                push(id);
            }
            if let opencode_kit::model::AutomationTrigger::Event { server, .. } = &e.row.trigger {
                push(server);
            }
            match &e.row.action {
                AutomationAction::Prompt { prompt, .. } => push(prompt),
                AutomationAction::Code { code, .. } => push(code),
                AutomationAction::Shell { command } => push(command),
            }
            hay.to_lowercase().contains(&needle)
        })
        .collect()
}

pub fn selected_entry<'a>(s: &App, filtered: &[&'a Entry]) -> Option<&'a Entry> {
    let sel = s.kernel.slots.get(&AUTOMATIONS).selected.as_deref();
    sel.and_then(|k| filtered.iter().copied().find(|e| e.key == k))
        .or_else(|| filtered.first().copied())
}

pub fn multi_project(all: &[Entry]) -> bool {
    all.iter()
        .map(|e| e.project_name.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1
}

pub(super) fn return_tab_dir(s: &App, server: &ServerKey) -> Option<String> {
    let uid = s.gestures.home_return_tab.as_deref()?;
    let tab = s.tab(uid).filter(|t| crate::servers::runtime::same_peer_key(&t.server, server))?;
    let dir = if !tab.is_draft()
        && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
    {
        s.session(&tab.id)
            .map(|i| i.directory.as_str())
            .filter(|d| !d.is_empty())
            .unwrap_or(tab.directory.as_str())
    } else {
        tab.directory.as_str()
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn default_draft_dir(s: &App, server: &ServerKey) -> Option<String> {
    if let Some(dir) = return_tab_dir(s, server) {
        return Some(dir);
    }
    if server == crate::servers::runtime::active(s) {
        if let Some(dir) = s
            .last_used_project()
            .map(|p| p.directory.as_str())
            .filter(|d| !d.is_empty())
        {
            return Some(dir.to_owned());
        }
        if let Some(dir) = crate::start_location::server_directory(s).filter(|d| !d.is_empty()) {
            return Some(dir.to_owned());
        }
        return (!s.default_dir.is_empty()).then(|| (*s.default_dir).clone());
    }
    s.tabs
        .iter()
        .find(|t| t.server == *server && !t.directory.is_empty())
        .map(|t| t.directory.clone())
}

pub fn draft_target(s: &App, selected: Option<&Entry>) -> Option<(ServerKey, String)> {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    if let Some(entry) = selected {
        let srv = st.servers.get(&entry.server)?;
        let offered = srv.commands.get(&entry.row.directory) == Some(&CmdOffer::Offered)
            || srv.commands.get("") == Some(&CmdOffer::Offered);
        return offered.then(|| (entry.server.clone(), entry.row.directory.clone()));
    }
    let active = crate::servers::runtime::active(s);
    let pick = |key: &ServerKey, srv: &ServerState| -> Option<String> {
        if let Some((d, _)) = srv
            .commands
            .iter()
            .find(|(d, c)| !d.is_empty() && **c == CmdOffer::Offered)
        {
            return Some(d.clone());
        }
        if srv.commands.get("") == Some(&CmdOffer::Offered) {
            return default_draft_dir(s, key);
        }
        None
    };
    if let Some(dir) = st.servers.get(active).and_then(|srv| pick(active, srv)) {
        return Some((active.clone(), dir));
    }
    st.servers
        .iter()
        .find_map(|(k, srv)| pick(k, srv).map(|d| (k.clone(), d)))
}
