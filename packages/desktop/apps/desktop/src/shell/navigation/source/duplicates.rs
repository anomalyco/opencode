//! Match snapshots within an authenticated endpoint. Only redirect display identity:
//! the original rows still own requests, pins, visibility preferences and actions.

use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{NavSession, Status, ViewInput};
use crate::shell::navigation::hide::{is_hidden_until_reply, replied_since};
use crate::shell::navigation::view_model::{family_requests, resolve_ancestors};

pub(super) fn resolve(
    keys: &[ServerKey],
    active: &ServerKey,
    input: &mut ViewInput,
    authoritative: impl Fn(&NavSession) -> bool,
) {
    let groups = crate::servers::registry::endpoint_groups(keys);
    if groups.is_empty() { return; }
    let aliases = Rc::get_mut(&mut input.aliases).expect("fresh navigation input");
    aliases.endpoints.extend(groups.iter().map(|(&k, &v)| (k.clone(), v.clone())));
    let rows = &input.sessions;
    let mut copies = FxHashMap::default();
    for (i, row) in rows.iter().enumerate() {
        if let Some(&endpoint) = groups.get(&row.server) {
            copies.entry((endpoint, row.id.as_str())).or_insert_with(Vec::new).push(i);
        }
    }
    let pins: FxHashSet<_> = input.pins.iter().map(String::as_str).collect();
    let placed: FxHashSet<_> = input.user_sections.iter().flat_map(|s| s.members.iter().map(String::as_str)).collect();
    // A request can be acted on through its root even when subagents aren't shown.
    let requests = family_requests(rows, false);
    let ancestry = if rows.iter().any(|r| r.parent_id.is_some()) {
        let index = rows.iter().enumerate().map(|(i, r)| (&*r.key, i)).collect();
        resolve_ancestors(rows, &index, &|_| false)
    } else {
        Vec::new()
    };
    for ids in copies.values().filter(|ids| ids.len() > 1) {
        let first = &rows[ids[0]];
        if ids.iter().any(|&i| rows[i].parent_id != first.parent_id) { continue; }
        for &i in ids {
            let row = &rows[i];
            if let Some(at) = row.hidden_at
                && ids.iter().any(|&j| replied_since(&rows[j], at))
            {
                aliases.replied.insert(row.key.clone());
            }
        }
        let hidden = |row: &NavSession| row.hidden || (is_hidden_until_reply(row, row.hidden_at)
            && !aliases.replied.contains(&row.key));
        // Writes and stream events outrank stale pages, historical archive entries do not.
        let archived = ids.iter().copied().find(|&i| rows[i].archived && authoritative(&rows[i]));
        let latest = ids.iter().copied().filter(|&i| !rows[i].archived && !requests.contains_key(&i))
            .max_by_key(|&i| (rows[i].activity, rows[i].status != Status::Idle, &rows[i].server == active));
        let owns_action = |i: usize| {
            let row = &rows[i];
            !row.archived && (requests.contains_key(&i) || hidden(row) || pins.contains(&*row.key) || placed.contains(&*row.uid))
        };
        // Leave distinct actions addressable. Passive copies never need a second row.
        let preferred = archived.or_else(|| ids.iter().copied().find(|&i| owns_action(i))).unwrap_or_else(|| {
            *ids.iter().max_by_key(|&&i| {
                let row = &rows[i];
                let reachable = ancestry.is_empty() || !ancestry[i].missing;
                (!row.archived, reachable, row.activity, row.status != Status::Idle, &row.server == active)
            }).expect("nonempty group")
        });
        for &i in ids {
            let row = &rows[i];
            if let Some(j) = latest && !row.archived && !requests.contains_key(&i)
                && (rows[j].activity > row.activity || rows[j].status != row.status || pins.contains(&*row.key))
            {
                aliases.signals.insert(row.key.clone(), j);
            }
            if i == preferred { continue; }
            if requests.contains_key(&i) || (archived.is_none() && owns_action(i)) { continue; }
            aliases.redirects.insert(row.key.clone(), preferred);
        }
    }
    // Pins outlive their checkout's page. Borrow a loaded copy until the owner arrives.
    for pin in &input.pins {
        let Some((server, id)) = pin.split_once('\0') else { continue };
        let Some((_, endpoint)) = groups.iter().find(|(key, _)| key.as_str() == server) else { continue };
        let Some(ids) = copies.get(&(*endpoint, id)) else { continue };
        if !ids.iter().any(|&i| rows[i].key.as_ref() == pin.as_str())
            && let Some(i) = ids.iter().copied().find(|&i| !rows[i].archived)
        {
            let owner = aliases.redirects.get(&rows[i].key).copied().unwrap_or(i);
            aliases.redirects.insert(Rc::from(pin.as_str()), owner);
        }
    }
    input.selected = input.selected.take().map(|key| input.redirect_selection(key));
}
