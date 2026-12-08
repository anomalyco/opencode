//! Global idle desktop capture LRU cap across `experimental.browser` v4 sessions (Phase 3b).

use std::collections::BTreeMap;

use opencode_kit::servers::ServerKey;

use super::SessionAttachment;

/// Maximum combined desktop-owned capture bytes across all sessions before oldest idle-session
/// captures are evicted (16 MiB). Active-family and busy sessions are never evicted.
pub(in super::super) const MAX_GLOBAL_IDLE_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

/// Whether `att` holds at least one capture and has no active commands or recordings blocking
/// idle capture eviction (shared by [`prune_idle_captures`] and `stamp::step4_quiet`).
pub(in super::super) fn is_idle_evictable(att: &SessionAttachment) -> bool {
    att.active_commands.is_empty()
        && att.trace_recording.is_none()
        && att.cpu_started.is_empty()
        && att.heap_chunks.is_empty()
        && att.captures.values().any(|v| !v.is_empty())
}

/// Enforces [`MAX_GLOBAL_IDLE_CAPTURE_BYTES`] across all sessions by evicting the oldest
/// captures from idle sessions (sorted by oldest `last_activity`). Never evicts from any
/// protected session (active routed family or busy session/subtree) or any session with
/// active commands or recordings.
pub(in super::super) fn prune_idle_captures(
    sessions: &mut BTreeMap<(ServerKey, String), SessionAttachment>,
    mut is_protected: impl FnMut(&ServerKey, &str) -> bool,
) {
    let mut total: usize = sessions
        .values()
        .flat_map(|att| att.captures.values())
        .flat_map(|list| list.iter())
        .map(|c| c.bytes.len())
        .sum();
    if total <= MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        return;
    }

    while total > MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        let victim_key = sessions
            .iter()
            .filter(|((srv, sid), att)| is_idle_evictable(att) && !is_protected(srv, sid))
            .min_by_key(|(_, att)| att.last_activity)
            .map(|(k, _)| k.clone());
        let Some(key) = victim_key else {
            break;
        };
        let Some(att) = sessions.get_mut(&key) else {
            break;
        };
        let Some(evicted) = evict_oldest_capture_except(att, None) else {
            break;
        };
        if att.captures.is_empty() {
            att.captures.shrink_to_fit();
            att.capture_lru.clear();
            att.capture_lru.shrink_to_fit();
        }
        total = total.saturating_sub(evicted);
    }
}

/// Evicts the oldest capture tracked in `att.capture_lru` (falling back to the lowest tab id for
/// untracked entries), never evicting `except` (so `record_capture` never self-evicts its new file).
pub(super) fn evict_oldest_capture_except(
    att: &mut SessionAttachment,
    except: Option<(u64, &str)>,
) -> Option<usize> {
    let is_kept = |tid: u64, cid: &str| except.is_some_and(|(kt, kid)| kt == tid && kid == cid);
    let mut idx = 0;
    while idx < att.capture_lru.len() {
        let (tid, cid) = &att.capture_lru[idx];
        if is_kept(*tid, cid) {
            idx += 1;
            continue;
        }
        let (tid, cid) = att.capture_lru.remove(idx)?;
        if let Some(list) = att.captures.get_mut(&tid)
            && let Some(pos) = list.iter().position(|c| c.id == cid)
        {
            let removed = list.remove(pos);
            if list.is_empty() {
                att.captures.remove(&tid);
            }
            return Some(removed.bytes.len());
        }
    }
    let fallback = att
        .captures
        .iter()
        .filter_map(|(&tid, list)| {
            list.iter()
                .position(|c| !is_kept(tid, &c.id))
                .map(|pos| (tid, pos))
        })
        .min_by_key(|&(tid, _)| tid);
    if let Some((tid, pos)) = fallback
        && let Some(list) = att.captures.get_mut(&tid)
    {
        let removed = list.remove(pos);
        if list.is_empty() {
            att.captures.remove(&tid);
        }
        return Some(removed.bytes.len());
    }
    None
}
