//! Drive inline draft editors, including mention search and undoing a dismissal.

use std::collections::HashMap;

use rune::Tx;

use super::cards::{add_line_comment, remove_line_comment, update_line_comment};
use super::{
    Discarded, LineCommentsHost, Mode, Spot, Surface, host, machine, selection,
    sync_view_selection,
};
use crate::quote::comment::{self as field, Config, FieldEffect, FieldEvent, Mention};
use crate::quote::editor::{dispatch_path_search, insert_mention, mod_only, prepare_path_search};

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
            if let Some(draft) = host.line_comments_mut().draft_mut(&d.spot) {
                draft.text.replace_text(d.comment);
                let end = draft.text.text.len();
                draft.text.set_caret(end);
            }
        }
    }
}

fn same_spot_key(a: &Spot, b: &Spot) -> bool {
    a.session == b.session && a.surface == b.surface && a.path == b.path
}

fn clear_idle_mention_for(host: &mut dyn LineCommentsHost, spot: &Spot) {
    let lc = host.line_comments_untracked();
    let clear = lc.mention_for.as_ref().is_some_and(|m| same_spot_key(m, spot))
        && !matches!(lc.mode(spot).draft().map(|d| &d.field.mention), Some(Mention::Loading { .. }));
    if clear {
        host.line_comments_mut().mention_for = None;
    }
}

/// Steps the mode at `spot` and carries out its effects.
pub fn line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, event: machine::Event, tx: &mut Tx) {
    if !host.spot_on_active_server(spot) {
        return;
    }
    tx.instant();
    let before = host.line_comments().version(&spot.session);
    let effects = {
        let lc = host.line_comments_mut();
        let modes = lc
            .sessions
            .entry(spot.session.clone())
            .or_default()
            .modes
            .entry(spot.surface)
            .or_default();
        let effects = if spot.surface == Surface::Narrow {
            machine::step_files(modes, &spot.path, event)
        } else {
            let mut mode = modes.remove(&spot.path).unwrap_or_default();
            let effects = machine::step(&mut mode, event).effects;
            if !matches!(mode, Mode::Idle) {
                modes.insert(spot.path.clone(), mode);
            }
            effects
        };
        if lc.mention_for.as_ref().is_some_and(|m| {
            m.session == spot.session
                && m.surface == spot.surface
                && !matches!(
                    modes.get(&m.path).and_then(Mode::draft).map(|d| &d.field.mention),
                    Some(Mention::Loading { .. })
                )
        }) {
            lc.mention_for = None;
        }
        effects
    };
    // A box that opens takes the keyboard from the prompt (its field mounts focused).
    if host.line_comments().mode(spot).draft().is_some_and(|d| d.text.focused) {
        host.set_composer_focused(false);
    }
    for effect in effects {
        match effect {
            machine::Effect::Sync(range) => sync_view_selection(host, spot, range),
            machine::Effect::SubmitDraft { comment, selection, send } => add_line_comment(host, spot, selection, comment, send, tx),
            machine::Effect::SubmitEdit { id, comment, selection, send } => update_line_comment(host, spot, &id, selection, comment, send, tx),
            machine::Effect::Delete { id } => remove_line_comment(host, &spot.session, &id),
            machine::Effect::Discarded { comment, selection, edit } => {
                let discarded = Discarded { spot: spot.clone(), selection, comment, edit };
                host.offer_discarded_comment(opencode_i18n::t!("rune.undo.commentDiscarded"), discarded);
            }
        }
    }
    if host.line_comments().version(&spot.session) != before {
        host.line_comments_mut().plus_quiet = Some(spot.clone());
        tx.follow_edge();
    }
}

/// The editor field's own event at `spot` (keys, buttons, the `@` list).
pub fn line_comment_field(host: &mut dyn LineCommentsHost, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool {
    if !host.spot_on_active_server(spot) {
        return false;
    }
    let mode = host.line_comments().mode(spot);
    if mode.draft().is_none() {
        return false;
    }
    let editing = matches!(mode, Mode::Editing { .. });
    let (effects, handled) = {
        let lc = host.line_comments_mut();
        let mode = lc
            .sessions
            .get_mut(&spot.session)
            .and_then(|s| s.modes.get_mut(&spot.surface))
            .and_then(|m| m.get_mut(&spot.path));
        let Some(draft) = mode.and_then(Mode::draft_mut) else { return false };
        let res = field::field_step(&mut lc.field_seq, &mut draft.field, event);
        if !matches!(draft.field.mention, Mention::Loading { .. })
            && lc.mention_for.as_ref().is_some_and(|m| same_spot_key(m, spot))
        {
            lc.mention_for = None;
        }
        res
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => {
                let ps = prepare_path_search(host, &query);
                let immediate = {
                    let lc = host.line_comments_mut();
                    let immediate = dispatch_path_search(ps, &mut lc.mention_fetch, attempt, query, due, tx);
                    if immediate.is_none() {
                        lc.mention_for = Some(spot.clone());
                    } else if lc.mention_for.as_ref().is_some_and(|m| same_spot_key(m, spot)) {
                        lc.mention_for = None;
                    }
                    immediate
                };
                if let Some(items) = immediate {
                    line_comment_field(host, spot, FieldEvent::Loaded { attempt, items }, tx);
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(d) = host.line_comments_mut().mode_mut(spot).and_then(Mode::draft_mut) {
                    insert_mention(&mut d.text, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => {
                line_comment(
                    host,
                    spot,
                    if editing {
                        machine::Event::EditSubmitted { send: alternate }
                    } else {
                        machine::Event::DraftSubmitted { send: alternate }
                    },
                    tx,
                );
            }
            FieldEffect::Cancel => {
                line_comment(host, spot, if editing { machine::Event::EditCancelled } else { machine::Event::DraftCancelled }, tx);
            }
        }
    }
    handled
}

/// Tracks held `Ctrl` / `Cmd` so open file and review comment editors flip live between Comment/Save
/// and Send/Steer/Queue comment (`UP-137` `#65264`).
pub fn modifiers(host: &mut dyn LineCommentsHost, mods: rune::Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let has_change = host.line_comments().sessions.values().any(|s| {
        s.modes
            .values()
            .flat_map(|m| m.values())
            .filter_map(Mode::draft)
            .any(|d| d.field.alternate != held)
    });
    if !has_change {
        return false;
    }
    for session in host.line_comments_mut().sessions.values_mut() {
        for modes in session.modes.values_mut() {
            for mode in modes.values_mut() {
                if let Some(d) = mode.draft_mut() {
                    d.field.alternate = held;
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
    let blank = host.line_comments().mode(spot).draft().is_none_or(|d| d.text.text.trim().is_empty());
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
            && lc.sessions.values().all(|s| {
                s.focus.target().is_none() && s.modes.values().all(HashMap::is_empty)
            })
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
            clear_idle_mention_for(host, &spot);
            changed = true;
        } else {
            host.line_comments_mut().mention_for = None;
        }
    }
    let mut server: Option<String> = None;
    let mut spots = Vec::new();
    {
        let ro: &dyn LineCommentsHost = &*host;
        for (sid, c) in &ro.line_comments_untracked().sessions {
            for (&surface, m) in &c.modes {
                for (path, mode) in m {
                    if let Some(Mention::Loading { due, .. }) = mode.draft().map(|d| &d.field.mention)
                        && now + 1e-9 >= *due
                    {
                        let server = server.get_or_insert_with(|| ro.comment_server()).clone();
                        spots.push(Spot { server, session: sid.clone(), surface, path: path.clone() });
                    }
                }
            }
        }
    }
    for spot in spots {
        if !host.spot_on_active_server(&spot) {
            continue;
        }
        let attempt = host.line_comments_untracked().mode(&spot).draft().map(|d| d.field.attempt).unwrap_or_default();
        line_comment_field(host, &spot, FieldEvent::Failed { attempt }, tx);
        changed = true;
    }
    changed | host::reveal(host, tx)
}
