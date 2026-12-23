//! Drive inline draft editors, including mention search and undoing a dismissal.

use std::collections::HashMap;

use opencode_kit::servers::ServerKey;
use rune::{Tx, WakeKey};

#[cfg(not(target_arch = "wasm32"))]
use super::cards::{add_line_comment, remove_line_comment, update_line_comment};
use super::{
    Discarded, LineCommentsHost, Mode, Spot, Surface, host, machine, resolve_bucket, selection,
    session_bucket, sync_view_selection,
};
use crate::quote::comment::{self as field, Config, FieldEffect, FieldEvent, Mention};
use crate::quote::editor::{
    PathSearch, insert_mention, mod_only, prepare_path_search, request_path_search,
};

/// Unique even ASCII `WakeKey` (`b"lnc_mnt0"`, LSB `0`) for line-comment `@` mention timeout wakes.
const LINE_COMMENT_MENTION_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_6d6e_7430);

fn is_loading_mode(mode: &Mode) -> bool {
    matches!(mode.draft().map(|d| &d.field.mention), Some(Mention::Loading { .. }))
}

/// Earliest finite `Mention::Loading` deadline to keep `LINE_COMMENT_MENTION_WAKE_KEY` armed:
/// any active-server draft (including already-elapsed ones that the next `poll` times out), or a
/// strictly future draft on another server so switching back still wakes on schedule without
/// spinning on already-elapsed inactive-server drafts.
fn earliest_loading_due(host: &dyn LineCommentsHost, now: f64) -> Option<f64> {
    let lc = host.line_comments_untracked();
    if !lc.mode_summary().any_mode {
        return None;
    }
    let mut active: Option<ServerKey> = None;
    let mut earliest: Option<f64> = None;
    for (server, sessions) in &lc.by_server {
        let mut is_active: Option<bool> = None;
        for c in sessions.values() {
            for m in c.modes.values() {
                for mode in m.values() {
                    let Some(Mention::Loading { due, .. }) = mode.draft().map(|d| &d.field.mention) else {
                        continue;
                    };
                    if !due.is_finite() {
                        continue;
                    }
                    let on_active = *is_active.get_or_insert_with(|| {
                        let cur = active.get_or_insert_with(|| host.active_server());
                        host.same_peer_key(server, cur)
                    });
                    if on_active || (now.is_finite() && now + 1e-9 < *due) {
                        earliest = Some(earliest.map_or(*due, |e| e.min(*due)));
                    }
                }
            }
        }
    }
    earliest
}

fn apply_mention_wake(due: Option<f64>, tx: &mut Tx) {
    match due {
        Some(due) => tx.wake_at_key(LINE_COMMENT_MENTION_WAKE_KEY, due),
        None => tx.cancel_wake(LINE_COMMENT_MENTION_WAKE_KEY),
    }
}

// Non-`Tx` session/server pruning helpers in `peers.rs` cannot cancel directly; any armed wake
// they orphan is resynced on the next `poll` scan while another mode remains open, replaced by
// the next `wake_at_key`, or drains once as a no-op.
fn sync_mention_wake(host: &dyn LineCommentsHost, tx: &mut Tx) {
    apply_mention_wake(earliest_loading_due(host, tx.clock()), tx);
}

/// Undo on a closed comment box's toast: it opens again where it stood, its words in it and
/// the caret after them.
pub fn restore_discarded_comment(host: &mut dyn LineCommentsHost, d: Discarded, tx: &mut Tx) {
    if !host.spot_on_active_server(&d.spot) {
        return;
    }
    match d.edit {
        Some(id) => line_comment(host, &d.spot, machine::Event::EditOpened { id, range: d.selection, text: d.comment }, tx),
        None => {
            line_comment(host, &d.spot, machine::Event::DraftOpened(d.selection), tx);
            if let Some(bucket) = session_bucket(host, &d.spot.server, &d.spot.session) {
                let resolved = Spot { server: bucket, session: d.spot.session, surface: d.spot.surface, path: d.spot.path };
                if let Some(draft) = host.line_comments_mut().draft_mut(&resolved) {
                    draft.text.replace_text(d.comment);
                    let end = draft.text.text.len();
                    draft.text.set_caret(end);
                }
            }
        }
    }
}

fn same_spot_key(a: &Spot, b: &Spot, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
    a.session == b.session && a.surface == b.surface && a.path == b.path && same_peer(&a.server, &b.server)
}

fn mention_matches_spot(host: &dyn LineCommentsHost, spot: &Spot) -> bool {
    host.line_comments_untracked()
        .mention_for
        .as_ref()
        .is_some_and(|m| same_spot_key(m, spot, |a, b| host.same_peer_key(a, b)))
}

fn clear_idle_mention_for(host: &mut dyn LineCommentsHost, spot: &Spot, tx: &mut Tx) {
    let clear = mention_matches_spot(host, spot)
        && !is_loading_mode(
            host.line_comments_untracked().mode_matching(spot, |a, b| host.same_peer_key(a, b)),
        );
    if clear {
        host.line_comments_mut().mention_for = None;
        sync_mention_wake(host, tx);
    }
}

/// Steps the mode at `spot` and carries out its effects.
pub fn line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, event: machine::Event, tx: &mut Tx) {
    if !host.spot_on_active_server(spot) {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    let Some(hooks) = super::cards_hooks() else {
        return;
    };
    tx.instant();
    let bucket = resolve_bucket(host, &spot.server);
    let resolved = Spot { server: bucket.clone(), session: spot.session.clone(), surface: spot.surface, path: spot.path.clone() };
    let before = host.line_comments().version_matching(&spot.server, &spot.session, |a, b| host.same_peer_key(a, b));
    let mention_on_surface = host.line_comments_untracked().mention_for.as_ref().is_some_and(|m| {
        m.session == spot.session && m.surface == spot.surface && host.same_peer_key(&m.server, &spot.server)
    });
    let (effects, resync_wake) = {
        let lc = host.line_comments_mut();
        #[cfg(not(target_arch = "wasm32"))]
        let session = lc.by_server.entry(bucket).or_default().entry(spot.session.clone()).or_default();
        #[cfg(target_arch = "wasm32")]
        let session = (hooks.ensure_session)(&mut lc.by_server, bucket, spot.session.clone());
        let modes = session.modes.entry(spot.surface).or_default();
        let had_loading = modes.values().filter(|m| is_loading_mode(m)).count();
        let (effects, changed) = if spot.surface == Surface::Narrow {
            let prev_len = modes.len();
            let prev_sel = modes.get(&spot.path).and_then(Mode::selected);
            let effects = machine::step_files(modes, &spot.path, event);
            let changed = modes.len() != prev_len
                || modes.get(&spot.path).and_then(Mode::selected) != prev_sel
                || !effects.is_empty();
            (effects, changed)
        } else {
            let mut mode = modes.remove(&spot.path).unwrap_or_default();
            let step = machine::step(&mut mode, event);
            if !matches!(mode, Mode::Idle) {
                modes.insert(spot.path.clone(), mode);
            }
            (step.effects, step.changed)
        };
        let cleared_mention = mention_on_surface
            && lc.mention_for.as_ref().is_some_and(|m| modes.get(&m.path).is_none_or(|mode| !is_loading_mode(mode)));
        if cleared_mention {
            lc.mention_for = None;
        }
        let lost_loading =
            had_loading > 0 && modes.values().filter(|m| is_loading_mode(m)).count() < had_loading;
        if changed {
            lc.bump_modes();
        }
        (effects, cleared_mention || lost_loading)
    };
    if resync_wake {
        sync_mention_wake(host, tx);
    }
    // A box that opens takes the keyboard from the prompt (its field mounts focused).
    if host.line_comments().mode(&resolved).draft().is_some_and(|d| d.text.focused) {
        host.set_composer_focused(false);
    }
    for effect in effects {
        match effect {
            machine::Effect::Sync(range) => sync_view_selection(host, &resolved, range),
            machine::Effect::SubmitDraft { comment, selection, send } => {
                #[cfg(not(target_arch = "wasm32"))]
                add_line_comment(host, &resolved, selection, comment, send, tx);
                #[cfg(target_arch = "wasm32")]
                (hooks.add)(host, &resolved, selection, comment, send, tx);
            }
            machine::Effect::SubmitEdit { id, comment, selection, send } => {
                #[cfg(not(target_arch = "wasm32"))]
                update_line_comment(host, &resolved, &id, selection, comment, send, tx);
                #[cfg(target_arch = "wasm32")]
                (hooks.update)(host, &resolved, &id, selection, comment, send, tx);
            }
            machine::Effect::Delete { id } => {
                #[cfg(not(target_arch = "wasm32"))]
                remove_line_comment(host, &resolved.server, &resolved.session, &id);
                #[cfg(target_arch = "wasm32")]
                (hooks.remove)(host, &resolved.server, &resolved.session, &id);
            }
            machine::Effect::Discarded { comment, selection, edit } => {
                let discarded = Discarded { spot: resolved.clone(), selection, comment, edit };
                host.offer_discarded_comment(opencode_i18n::t!("rune.undo.commentDiscarded"), discarded);
            }
        }
    }
    if host.line_comments().version_matching(&resolved.server, &resolved.session, |a, b| host.same_peer_key(a, b)) != before {
        host.line_comments_mut().plus_quiet = Some(resolved);
        tx.follow_edge();
    }
}

/// The editor field's own event at `spot` (keys, buttons, the `@` list).
pub fn line_comment_field(host: &mut dyn LineCommentsHost, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool {
    step_line_comment_field(host, spot, event, tx, true)
}

fn step_line_comment_field(
    host: &mut dyn LineCommentsHost,
    spot: &Spot,
    event: FieldEvent,
    tx: &mut Tx,
    sync_on_exit: bool,
) -> bool {
    if !host.spot_on_active_server(spot) {
        return false;
    }
    let Some(bucket) = session_bucket(host, &spot.server, &spot.session) else {
        return false;
    };
    let resolved = Spot { server: bucket, session: spot.session.clone(), surface: spot.surface, path: spot.path.clone() };
    let mode = host.line_comments().mode(&resolved);
    if mode.draft().is_none() {
        return false;
    }
    let editing = matches!(mode, Mode::Editing { .. });
    let mention_matches = mention_matches_spot(host, &resolved);
    let (effects, handled, was_loading, exited_loading) = {
        let lc = host.line_comments_mut();
        let mode = lc
            .by_server
            .get_mut(&resolved.server)
            .and_then(|m| m.get_mut(&resolved.session))
            .and_then(|s| s.modes.get_mut(&resolved.surface))
            .and_then(|m| m.get_mut(&resolved.path));
        let Some(draft) = mode.and_then(Mode::draft_mut) else { return false };
        let was_loading = matches!(draft.field.mention, Mention::Loading { .. });
        let (effects, handled) = field::field_step(&mut lc.field_seq, &mut draft.field, event);
        let is_loading = matches!(draft.field.mention, Mention::Loading { .. });
        if !is_loading && mention_matches {
            lc.mention_for = None;
        }
        let exited_loading = was_loading && !is_loading;
        if exited_loading {
            lc.poll.invalidate_mention();
        }
        (effects, handled, was_loading, exited_loading)
    };
    if exited_loading && sync_on_exit {
        sync_mention_wake(host, tx);
    }
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, .. } => {
                let ps = prepare_path_search(host, &query);
                let clear_if_immediate = mention_matches_spot(host, &resolved);
                match ps {
                    PathSearch::Immediate(items) => {
                        if clear_if_immediate {
                            host.line_comments_mut().mention_for = None;
                        }
                        step_line_comment_field(
                            host,
                            &resolved,
                            FieldEvent::Loaded { attempt, items },
                            tx,
                            was_loading || clear_if_immediate,
                        );
                    }
                    PathSearch::Live { server, directory } => {
                        {
                            let lc = host.line_comments_mut();
                            request_path_search(&mut lc.mention_fetch, server, directory, attempt, query);
                            lc.mention_for = Some(resolved.clone());
                        }
                        sync_mention_wake(host, tx);
                    }
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(d) = host.line_comments_mut().mode_mut(&resolved).and_then(Mode::draft_mut) {
                    insert_mention(&mut d.text, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => {
                line_comment(
                    host,
                    &resolved,
                    if editing {
                        machine::Event::EditSubmitted { send: alternate }
                    } else {
                        machine::Event::DraftSubmitted { send: alternate }
                    },
                    tx,
                );
            }
            FieldEffect::Cancel => {
                line_comment(host, &resolved, if editing { machine::Event::EditCancelled } else { machine::Event::DraftCancelled }, tx);
            }
        }
    }
    handled
}

/// Tracks held `Ctrl` / `Cmd` so open file and review comment editors flip live between Comment/Save
/// and Send/Steer/Queue comment (`UP-137` `#65264`).
pub fn modifiers(host: &mut dyn LineCommentsHost, mods: rune::Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let has_change = host.line_comments_untracked().by_server.values().flat_map(HashMap::values).any(|s| {
        s.modes
            .values()
            .flat_map(|m| m.values())
            .filter_map(Mode::draft)
            .any(|d| d.field.alternate != held)
    });
    if !has_change {
        return false;
    }
    for sessions in host.line_comments_mut().by_server.values_mut() {
        for session in sessions.values_mut() {
            for modes in session.modes.values_mut() {
                for mode in modes.values_mut() {
                    if let Some(d) = mode.draft_mut() {
                        d.field.alternate = held;
                    }
                }
            }
        }
    }
    tx.instant();
    true
}

/// What the editor's field reads at `spot` (`LineCommentEditorConfig`): offers `Mod+Enter` direct
/// send when the session can send (`UP-137` `#65264`), and an empty draft doesn't submit.
pub fn line_comment_config(host: &dyn LineCommentsHost, spot: &Spot) -> Config {
    let blank = host
        .line_comments()
        .mode_matching(spot, |a, b| host.same_peer_key(a, b))
        .draft()
        .is_none_or(|d| d.text.text.trim().is_empty());
    Config { alternate: Some(!host.can_send_comment()), submitting: false, allow_empty: false, blank }
}

/// Lands the editors' `@` searches, reveals a comment a card or a new comment asked for, and
/// lets a lapsed request go.
pub fn poll(host: &mut dyn LineCommentsHost, tx: &mut Tx) -> bool {
    {
        let lc = host.line_comments_untracked();
        let foreign_selection = matches!(
            &lc.selection,
            selection::State::Settling { offer, .. } | selection::State::Shown(offer)
                if !host.spot_on_active_server(&offer.spot)
        );
        if !foreign_selection
            && !matches!(lc.selection, selection::State::Settling { .. })
            && lc.mention_for.is_none()
            && !lc.mode_summary().any_mode
            && !lc.has_pending_focus()
        {
            return false;
        }
    }
    let now = tx.clock();
    let mut changed = selection::dispatch(host, selection::Event::Tick(now), tx);
    let fetched = {
        let lc = host.line_comments_untracked();
        lc.mention_fetch.take().and_then(|res| Some((res, lc.mention_for.clone()?)))
    };
    if let Some(((attempt, items), spot)) = fetched {
        if host.spot_on_active_server(&spot) {
            line_comment_field(
                host,
                &spot,
                items.map_or(FieldEvent::Failed { attempt }, |items| FieldEvent::Loaded { attempt, items }),
                tx,
            );
            clear_idle_mention_for(host, &spot, tx);
            changed = true;
        } else {
            host.line_comments_mut().mention_for = None;
            sync_mention_wake(host, tx);
        }
    }
    let check_mentions = {
        let lc = host.line_comments_untracked();
        lc.mode_summary().any_mode && lc.poll.mentions_need_scan(lc.field_seq, now)
    };
    if check_mentions {
        let mut active: Option<ServerKey> = None;
        let mut spots = Vec::new();
        let mut earliest_future: Option<f64> = None;
        let mut has_unsettled_other = false;
        let seq = {
            let ro: &dyn LineCommentsHost = &*host;
            let lc = ro.line_comments_untracked();
            for (server, sessions) in &lc.by_server {
                for (sid, c) in sessions {
                    for (&surface, m) in &c.modes {
                        for (path, mode) in m {
                            let Some(Mention::Loading { due, .. }) = mode.draft().map(|d| &d.field.mention) else {
                                continue;
                            };
                            if !due.is_finite() {
                                has_unsettled_other = true;
                            } else if now + 1e-9 >= *due {
                                let cur = active.get_or_insert_with(|| ro.active_server());
                                if ro.same_peer_key(server, cur) {
                                    spots.push(Spot { server: server.clone(), session: sid.clone(), surface, path: path.clone() });
                                } else {
                                    has_unsettled_other = true;
                                }
                            } else {
                                earliest_future = Some(earliest_future.map_or(*due, |e| e.min(*due)));
                            }
                        }
                    }
                }
            }
            lc.field_seq
        };
        if spots.is_empty() {
            let next = if has_unsettled_other {
                host::MentionCache::Unknown
            } else if let Some(due) = earliest_future {
                host::MentionCache::Due { seq, due }
            } else {
                host::MentionCache::Empty(seq)
            };
            let lc = host.line_comments_untracked();
            if lc.field_seq == seq {
                lc.poll.set_mention_scan(next);
            }
            // Rune drains any keyed wake at `<= now` before calling `poll`, so an elapsed
            // inactive-server draft or a draft pruned without `Tx` can consume the shared key
            // while a later draft is still pending; unconditionally re-arm the earliest
            // strictly-future deadline (`> now + 1e-9`), or cancel when none remains.
            apply_mention_wake(earliest_future.filter(|_| now.is_finite()), tx);
        } else {
            for spot in spots {
                if !host.spot_on_active_server(&spot) {
                    continue;
                }
                let attempt = host.line_comments_untracked().mode(&spot).draft().map(|d| d.field.attempt).unwrap_or_default();
                step_line_comment_field(host, &spot, FieldEvent::Failed { attempt }, tx, false);
                changed = true;
            }
            host.line_comments_untracked().poll.invalidate_mention();
            apply_mention_wake(earliest_future.filter(|_| now.is_finite()), tx);
        }
    }
    changed | host::reveal(host, tx)
}
