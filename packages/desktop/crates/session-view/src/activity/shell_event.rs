//! Expandable background shell event rows (both single-shell icon tiles and listed items in
//! classic / multi-shell event disclosures).
//!
//! Matches [`super::script_notice`]: quiet hover-reveal chevron, `disclosure::body_slot` under a
//! gap-free `col()`, and `ConsoleFold::Static` output card via [`crate::tools::shell_console`].

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::model::ShellFinished;
use opencode_ui::virtual_key::{format_index_key, format_u64};
use rune::{El, Transition, Tx, col, el, row, text};

use super::event_row;
use super::events::{self, Event, Kind, Verb};
use super::script_notice;
use super::tiles::{self, TileKind, TileOpts, TileState};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{NESTED_GAP, TOOL_CODE, UI, align_baseline, nested_collapsible, readable};
use crate::tools::{CallActivity, ResolvedShellOutput};

fn non_empty_shell(e: &Event) -> Option<&str> {
    e.shell.as_deref().filter(|id| !id.is_empty())
}

fn sub_disclosure_key(key: &str, k: usize, shell_id: Option<&str>, nested: bool) -> String {
    let mut buf = [0u8; 20];
    let k = format_u64(k as u64, &mut buf);
    match (shell_id, nested) {
        (Some(id), true) => [key, ":item-", k, ":g:sh:", id].concat(),
        (Some(id), false) => [key, ":item-", k, ":sh:", id].concat(),
        (None, _) => [key, ":item-", k].concat(),
    }
}

fn resolve_finished<S: TimelineHost>(s: &S, session: &str, e: &Event) -> Option<Arc<ShellFinished>> {
    e.shell_result.clone().or_else(|| {
        let id = non_empty_shell(e)?;
        crate::tools::lookup_finished_shell(s, session, id)
    })
}

fn is_expandable(e: &Event, sr: Option<&ShellFinished>) -> bool {
    e.kind == Kind::Shell && (sr.is_some() || non_empty_shell(e).is_some())
}

fn stopped_label(signal: Option<&str>) -> Cow<'static, str> {
    let stopped = opencode_i18n::t!("ui.timeline.shell.stopped");
    match signal {
        Some(sig) => Cow::Owned(format!("{stopped} ({sig})")),
        None => Cow::Borrowed(stopped),
    }
}

fn status_tag(e: &Event, sr: Option<&ShellFinished>) -> Option<(Cow<'static, str>, bool)> {
    let signal = sr.and_then(|r| r.signal.as_deref());
    if e.verb == Verb::Stopped || sr.is_some_and(|r| r.killed) {
        return Some((stopped_label(signal), false));
    }
    if sr.is_some_and(|r| r.timeout) {
        return Some((Cow::Borrowed(opencode_i18n::t!("ui.timeline.shell.timedOut")), true));
    }
    if let Some(code) = sr.and_then(|r| r.exit).filter(|&c| c != 0) {
        return Some((Cow::Owned(opencode_i18n::t!("ui.timeline.shell.exit", code = code)), true));
    }
    if let Some(sig) = signal {
        return Some((stopped_label(Some(sig)), true));
    }
    e.failed.then(|| (Cow::Borrowed(opencode_i18n::t!("ui.toolErrorCard.failed")), true))
}

fn tile_state_and_tag(e: &Event, sr: Option<&ShellFinished>, activity: CallActivity) -> (TileState, Option<(Cow<'static, str>, bool)>) {
    let mut tag = status_tag(e, sr);
    let stopped = e.verb == Verb::Stopped || sr.is_some_and(|r| r.killed) || (sr.is_none() && activity == CallActivity::Orphan);
    let has_signal = sr.and_then(|r| r.signal.as_deref()).is_some();
    let failed = e.failed || sr.is_some_and(|r| r.timeout || r.exit.is_some_and(|c| c != 0)) || (!stopped && has_signal);
    let state = if failed {
        TileState::Failed
    } else if stopped {
        tag.get_or_insert_with(|| (stopped_label(sr.and_then(|r| r.signal.as_deref())), false));
        TileState::Stopped
    } else if sr.is_some() {
        TileState::Done
    } else if activity.live() {
        TileState::Running
    } else if e.verb == Verb::Started {
        TileState::Idle
    } else {
        TileState::Done
    };
    (state, tag)
}

fn right_status(p: &Pal, tag: Option<&(Cow<'static, str>, bool)>) -> Option<El> {
    let (label, danger) = tag?;
    let ink = if *danger { p.danger } else { p.muted };
    Some(row().key("right").gap(6.0).center_y().transition(Transition::none()).child(text(label.as_ref()).key("word").font(UI).color(ink)))
}

fn command_line(p: &Pal, command: &str, font: rune::TextStyle, expandable: bool) -> El {
    let line = text(rune::text::collapse_whitespace(command)).key("title").dir(rune::Direction::Ltr).font(font).color(p.text).truncate_fade();
    let line = if expandable { line.shrink().min_w(0.0) } else { readable(p, line).shrink().min_w(0.0) };
    align_baseline(line, UI, font)
}

fn output_text<'a>(resolved: &'a ResolvedShellOutput<'_>) -> Option<&'a str> {
    match resolved {
        ResolvedShellOutput::Live(l) => Some(*l),
        ResolvedShellOutput::Finished(fin) => fin.body.as_deref(),
        ResolvedShellOutput::FinishedEmpty | ResolvedShellOutput::None => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_card<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, card_id: &str, command: Option<&str>,
    e: &Event, sr: Option<&Arc<ShellFinished>>, live: bool,
) -> El {
    let shell_id = non_empty_shell(e);
    let resolved = crate::tools::resolve_shell_output(s, Some(session), shell_id, sr);
    let body = output_text(&resolved);
    let shared = match &resolved {
        ResolvedShellOutput::Finished(fin) => fin.body.clone(),
        _ => None,
    };
    let empty_label = if body.is_some() {
        None
    } else if matches!(resolved, ResolvedShellOutput::None) && live && sr.is_none() {
        Some(opencode_i18n::t!("session.activity.shell.empty"))
    } else if sr.and_then(|r| r.exit) == Some(0) {
        Some("(no output, exit code 0)")
    } else {
        Some("(no output)")
    };
    let cmd_owned = command.filter(|c| !c.is_empty()).map(str::to_owned);
    let copy_command = move |_: &mut S| cmd_owned.clone();
    let sid_owned = shell_id.map(str::to_owned);
    let fallback = if sid_owned.is_some() { None } else { sr.cloned() };
    let sess = session.to_owned();
    let copy_output = move |s: &mut S| {
        let raw = crate::tools::resolve_shell_output(s, Some(&sess), sid_owned.as_deref(), fallback.as_ref());
        Some(crate::tools::plain::clean(output_text(&raw)?).into_owned())
    };
    crate::tools::shell_console(s, p, session, card_id, command, body, shared, empty_label, copy_command, copy_output)
}

fn said_label(prefix: &str, command: &str, tag: Option<&(Cow<'static, str>, bool)>) -> String {
    match tag {
        Some((w, _)) => format!("{prefix} {command}, {w}"),
        None => format!("{prefix} {command}"),
    }
}

/// Standalone single-shell row rendered when `Timeline icon tiles` is enabled.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn single_tile<S: TimelineHost>(
    s: &S, p: &Pal, (session, key, row_key): (&str, &str, &str), e: &Event, command: &str, open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let mut press = Some(press);
    let mut collapse = Some(collapse);
    single_tile_inner(
        s, p, (session, key, row_key), e, command, open,
        &mut |trigger| if let Some(f) = press.take() { trigger.on_press(f) } else { trigger },
        &mut |card| if let Some(f) = collapse.take() { nested_collapsible(p, NESTED_GAP, card, f) } else { card },
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn single_tile_inner<S: TimelineHost>(
    s: &S, p: &Pal, (session, key, row_key): (&str, &str, &str), e: &Event, command: &str, open: bool,
    attach_press: &mut dyn FnMut(El) -> El,
    attach_collapse: &mut dyn FnMut(El) -> El,
) -> El {
    if e.verb == Verb::Updated {
        return col();
    }
    let opts = TileOpts::from_knobs(s.knobs(), 0, s.reduced_motion() || s.software_decorative_reduced());
    let sr = resolve_finished(s, session, e);
    let activity = event_row::shell_live_activity(s, session, e);
    let expandable = is_expandable(e, sr.as_deref());
    let (st, tag) = tile_state_and_tag(e, sr.as_deref(), activity);
    let (verb, shell) = (events::verb_word(e.verb), opencode_i18n::t!("ui.tool.shell"));
    let said = match &tag {
        Some((w, _)) => format!("{verb} {shell} {command}, {w}"),
        None => format!("{verb} {shell} {command}"),
    };
    let slot_el = tiles::slot(p, opts, TileKind::Shell, st);
    let right = right_status(p, tag.as_ref());
    let left = row().key("left").gap(6.0).center_y().shrink().min_w(0.0)
        .child(command_line(p, command, tiles::CODE_LINE, expandable))
        .children(crate::tools::codemode::repeat_badge(p, e.count));
    if !expandable {
        let line = tiles::row_line("trigger", slot_el, left, right).role("group").label(said).help(command);
        return col().w_full().child(line);
    }
    // Use `:solo:sh:{id}` when a shell id exists so single-shell tiles are distinct from bare
    // `c-ev-{id}` multi-shell list headers (which must not trigger live streaming on expand).
    if let Some(shell_id) = non_empty_shell(e) {
        let disc_key = [key, ":solo:sh:", shell_id].concat();
        let open = s.expanded().contains(&disc_key);
        let shutting = crate::disclosure::is_shutting(s, &disc_key);
        let hold = [row_key, "/trigger"].concat();
        let (press_key, press_hold, body_keys) = if open || shutting {
            (disc_key.clone(), hold.clone(), Some((disc_key, hold)))
        } else {
            (disc_key, hold, None)
        };
        let press = crate::disclosure::set_in_row::<S>(press_key, false, row_key.to_owned(), press_hold, 0.0);
        let left = left.child(script_notice::disclosure_arrow(p, open, 24.0));
        let trigger = tiles::hoverable_row_line(p, "trigger", slot_el, left, right)
            .role("button").label(said).expanded(open).help(command).on_press(press);
        let out = col().w_full().child(trigger);
        let Some((disc_key, hold)) = body_keys else {
            return out;
        };
        let card = build_card(s, p, session, &disc_key, Some(command), e, sr.as_ref(), activity.live());
        let collapse = crate::disclosure::collapse_in_row::<S>(disc_key, false, row_key.to_owned(), hold, 0.0);
        let body = crate::disclosure::reveal(s.knobs(), nested_collapsible(p, NESTED_GAP, card, collapse));
        return out.child(crate::disclosure::body_slot(body, shutting));
    }
    let left = left.child(script_notice::disclosure_arrow(p, open, 24.0));
    let trigger = attach_press(
        tiles::hoverable_row_line(p, "trigger", slot_el, left, right)
            .role("button").label(said).expanded(open).help(command),
    );
    let shutting = crate::disclosure::is_shutting(s, key);
    let out = col().w_full().child(trigger);
    if !open && !shutting {
        return out;
    }
    let card = build_card(s, p, session, key, Some(command), e, sr.as_ref(), activity.live());
    let body = crate::disclosure::reveal(s.knobs(), attach_collapse(card));
    out.child(crate::disclosure::body_slot(body, shutting))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn expandable_item<S: TimelineHost>(
    s: &S, p: &Pal, (session, key, row_key): (&str, &str, &str), k: usize, e: &Event,
    sr: Option<&Arc<ShellFinished>>, command: &str, said: String, (wrap_row, nested): (bool, bool),
    build_trigger: impl FnOnce(bool) -> El,
) -> El {
    let mut build_trigger = Some(build_trigger);
    expandable_item_inner(
        s, p, (session, key, row_key), k, e, sr, command, said, (wrap_row, nested),
        &mut |open| build_trigger.take().map(|f| f(open)),
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn expandable_item_inner<S: TimelineHost>(
    s: &S, p: &Pal, (session, key, row_key): (&str, &str, &str), k: usize, e: &Event,
    sr: Option<&Arc<ShellFinished>>, command: &str, said: String, (wrap_row, nested): (bool, bool),
    build_trigger: &mut dyn FnMut(bool) -> Option<El>,
) -> El {
    let mut key_buf = [0u8; 32];
    let item_key = format_index_key(b"item-", k, &mut key_buf);
    let sub_key = sub_disclosure_key(key, k, non_empty_shell(e), nested);
    let open = s.expanded().contains(&sub_key);
    let shutting = crate::disclosure::is_shutting(s, &sub_key);
    let hold = [row_key, "/trigger"].concat();
    let (press_key, press_hold, body_keys) = if open || shutting {
        (sub_key.clone(), hold.clone(), Some((sub_key, hold)))
    } else {
        (sub_key, hold, None)
    };
    let press = crate::disclosure::set_in_row::<S>(press_key, false, row_key.to_owned(), press_hold, 0.0);
    let Some(trigger) = build_trigger(open) else {
        return col();
    };
    let trigger = event_row::hoverable(p, trigger)
        .role("button").label(said).expanded(open).help(command).on_press(press);
    let head = if wrap_row { row().w_full().min_w(0.0).child(trigger) } else { trigger };
    let out = col().key(&*item_key).w_full().min_w(0.0).child(head);
    let Some((sub_key, hold)) = body_keys else {
        return out;
    };
    let live = event_row::shell_live_activity(s, session, e).live();
    let card = build_card(s, p, session, &sub_key, Some(command), e, sr, live);
    let collapse = crate::disclosure::collapse_in_row::<S>(sub_key, false, row_key.to_owned(), hold, 0.0);
    let body = crate::disclosure::reveal(s.knobs(), nested_collapsible(p, NESTED_GAP, card, collapse));
    out.child(crate::disclosure::body_slot(body, shutting))
}

/// One shell item inside a classic / `ContextGroup` events list (`grouped_view`).
pub(super) fn classic_item<S: TimelineHost>(s: &S, p: &Pal, ids: (&str, &str, &str), nested: bool, k: usize, e: &Event) -> El {
    let shell = opencode_i18n::t!("ui.tool.shell");
    let command = e.title.as_deref().unwrap_or("");
    let sr = resolve_finished(s, ids.0, e);
    let expandable = is_expandable(e, sr.as_deref());
    let tag = status_tag(e, sr.as_deref());
    let said = said_label(shell, command, tag.as_ref());
    let line = command_line(p, command, TOOL_CODE, expandable);
    let tag_el = tag.as_ref().map(|(w, danger)| super::tag(p, w, *danger));
    if !expandable {
        let mut key_buf = [0u8; 32];
        let item_key = format_index_key(b"item-", k, &mut key_buf);
        return row().key(&*item_key).h(28.0).w_full().gap(6.0).center_y().shrink().min_w(0.0)
            .role("group").label(said).help(command)
            .child(text(shell).key("name").font(UI).color(p.muted))
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count)).children(tag_el);
    }
    expandable_item(s, p, ids, k, e, sr.as_ref(), command, said, (true, nested), |open| {
        row().key("trigger").h(28.0).gap(6.0).center_y().shrink().min_w(0.0)
            .child(text(shell).key("name").font(UI).color(p.muted))
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count)).children(tag_el)
            .child(script_notice::disclosure_arrow(p, open, 24.0))
    })
}

/// One shell item inside a multi-shell tiled events list (`view_tiles`).
pub(super) fn tile_item<S: TimelineHost>(s: &S, p: &Pal, ids: (&str, &str, &str), k: usize, e: &Event) -> El {
    let shell = opencode_i18n::t!("ui.tool.shell");
    let command = e.title.as_deref().unwrap_or("");
    let sr = resolve_finished(s, ids.0, e);
    let expandable = is_expandable(e, sr.as_deref());
    let tag = status_tag(e, sr.as_deref());
    let said = said_label(shell, command, tag.as_ref());
    let line = command_line(p, command, tiles::CODE_LINE, expandable);
    if !expandable {
        let mut key_buf = [0u8; 32];
        let item_key = format_index_key(b"item-", k, &mut key_buf);
        let mut r = row().key(&*item_key).h(tiles::ROW_H).w_full().gap(6.0).center_y().shrink().min_w(0.0)
            .role("group").label(said).help(command)
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count));
        if let Some((w, danger)) = tag {
            r = r.child(el().grow(1.0)).child(text(w).key("status").font(UI).color(if danger { p.danger } else { p.muted }));
        }
        return r;
    }
    expandable_item(s, p, ids, k, e, sr.as_ref(), command, said, (false, false), |open| {
        let mut base = row().key("trigger").h(tiles::ROW_H).gap(6.0).center_y().shrink().min_w(0.0)
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count))
            .child(script_notice::disclosure_arrow(p, open, 24.0));
        if let Some((w, danger)) = tag {
            base = base.child(el().grow(1.0)).child(text(w).key("status").font(UI).color(if danger { p.danger } else { p.muted }));
        }
        base.self_stretch()
    })
}
