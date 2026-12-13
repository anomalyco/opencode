//! Per-server inbox session cutoffs (`packages/app/src/shell/titlebar/inbox-cutoff.ts`, `opencode#67442`).
//!
//! Already-connected servers start at `0` (no cutoff) on first initialization so existing inbox
//! items do not vanish on upgrade. Servers added afterwards start at `now_ms` so their older
//! settled and archived sessions do not flood the inbox.

use std::collections::BTreeMap;

use opencode_kit::model::SessionInfo;

use crate::App;

/// Reconciles persisted per-server inbox cutoffs against the currently listed server scopes.
///
/// Returns `Some(next)` only when the map changed (and at least one server scope is known).
pub fn reconcile(
    current: Option<&BTreeMap<String, i64>>,
    scopes: &[String],
    now_ms: i64,
) -> Option<BTreeMap<String, i64>> {
    if scopes.is_empty() {
        return None;
    }

    let Some(current) = current else {
        return Some(scopes.iter().map(|scope| (scope.clone(), 0)).collect());
    };

    let mut next: Option<BTreeMap<String, i64>> = None;
    for scope in scopes {
        if current.contains_key(scope) {
            continue;
        }
        next.get_or_insert_with(|| current.clone()).insert(scope.clone(), now_ms);
    }
    next
}

thread_local! {
    /// Last `(restore_cell_id, runtime_version, restore_version)` reconciled once hydrated.
    static RECONCILE_STAMP: std::cell::Cell<Option<(u64, u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// Reconciles `App`'s persisted per-server cutoffs once restore has hydrated.
/// Returns `true` when any cutoff was added or initialized.
pub fn reconcile_app(s: &mut App) -> bool {
    let slots = &s.kernel.slots;
    if !slots.untracked(&crate::restore::RESTORE).hydrated() {
        return false;
    }
    let cell_id = slots.cell_id(&crate::restore::RESTORE);
    let runtime_ver = crate::servers::runtime::version();
    let stamp = (cell_id, runtime_ver, slots.version(&crate::restore::RESTORE));
    if RECONCILE_STAMP.get() == Some(stamp) {
        return false;
    }

    let scopes: Vec<String> = crate::servers::runtime::listed()
        .into_iter()
        .map(|l| l.key.scope().as_str().to_owned())
        .collect();

    let now_ms = *s.now_ms;
    let next = {
        let restore = s.kernel.slots.untracked(&crate::restore::RESTORE);
        reconcile(restore.inbox_server_cutoffs.as_ref(), &scopes, now_ms)
    };

    let Some(next) = next else {
        RECONCILE_STAMP.set(Some(stamp));
        return false;
    };

    s.kernel.slots.get_mut(&crate::restore::RESTORE).inbox_server_cutoffs = Some(next);
    RECONCILE_STAMP.set(Some((
        cell_id,
        runtime_ver,
        s.kernel.slots.version(&crate::restore::RESTORE),
    )));
    true
}

/// Looks up the persisted cutoff for `server`'s scope, if any.
pub fn for_server(s: &App, server: &opencode_kit::servers::ServerKey) -> Option<i64> {
    s.kernel.slots.get(&crate::restore::RESTORE).inbox_server_cutoffs.as_ref()?.get(server.scope().as_str()).copied()
}

/// Whether a settled session passes its server's inbox cutoff.
/// `None` or `Some(0)` means no cutoff.
pub fn passes(session: &SessionInfo, since: Option<i64>, cutoff: Option<i64>) -> bool {
    let Some(cutoff) = cutoff.filter(|&c| c > 0) else {
        return true;
    };
    let activity = since.unwrap_or(0).max(session.updated).max(session.created);
    activity >= cutoff
}

/// Whether an archived session passes its server's inbox cutoff.
/// `None` or `Some(0)` means no cutoff.
pub fn archived_passes(session: &SessionInfo, cutoff: Option<i64>) -> bool {
    let Some(cutoff) = cutoff.filter(|&c| c > 0) else {
        return true;
    };
    session.archived().unwrap_or(0) >= cutoff
}
