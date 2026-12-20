//! Expandable background shell event rows (both single-shell icon tiles and listed items in
//! classic / multi-shell event disclosures).
//!
//! Matches [`super::script_notice`]: quiet hover-reveal chevron, `disclosure::body_slot` under a
//! gap-free `col()`, and `ConsoleFold::Static` output card via [`crate::tools::shell_console`].

use std::borrow::Cow;

use opencode_kit::model::ShellFinished;
use opencode_ui::virtual_key::format_index_key;
use rune::{El, Transition, Tx, col, el, row, text};

use super::event_row;
use super::events::{self, Event, Kind, Verb};
use super::script_notice;
use super::tiles::{self, TileKind, TileOpts, TileState};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{NESTED_GAP, TOOL_CODE, UI, align_baseline, nested_collapsible, readable};
use crate::tools::CallActivity;

#[derive(Clone, Copy, Default)]
struct ShellMeta {
    exit: Option<i64>,
    timeout: bool,
    killed: bool,
    has_finished: bool,
    has_body: bool,
}

impl ShellMeta {
    fn from_finished(sr: &ShellFinished) -> Self {
        Self {
            exit: sr.exit,
            timeout: sr.timeout,
            killed: sr.killed,
            has_finished: true,
            has_body: sr.body.as_deref().is_some_and(|b| !b.is_empty()),
        }
    }
}

fn non_empty_shell(e: &Event) -> Option<&str> {
    e.shell.as_deref().filter(|id| !id.is_empty())
}

fn resolve_meta<S: TimelineHost>(s: &S, session: &str, e: &Event) -> ShellMeta {
    if let Some(sr) = e.shell_result.as_deref() {
        return ShellMeta::from_finished(sr);
    }
    let Some(id) = non_empty_shell(e) else { return ShellMeta::default() };
    let has_live = s.shell_output(id).is_some_and(|o| !o.is_empty());
    if let Some(mut meta) = crate::tools::with_finished_shell(s, session, id, ShellMeta::from_finished) {
        meta.has_body |= has_live;
        return meta;
    }
    ShellMeta { has_body: has_live, ..ShellMeta::default() }
}

fn is_expandable(e: &Event, meta: ShellMeta) -> bool {
    e.kind == Kind::Shell && (meta.has_body || meta.has_finished || non_empty_shell(e).is_some())
}

fn status_tag(e: &Event, meta: ShellMeta) -> Option<(String, bool)> {
    if e.verb == Verb::Stopped || meta.killed {
        return Some((opencode_i18n::t!("ui.timeline.shell.stopped").to_owned(), false));
    }
    if meta.timeout {
        return Some((opencode_i18n::t!("ui.timeline.shell.timedOut").to_owned(), true));
    }
    if let Some(code) = meta.exit.filter(|&c| c != 0) {
        return Some((opencode_i18n::t!("ui.timeline.shell.exit", code = code), true));
    }
    e.failed.then(|| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true))
}

fn tile_state_and_tag(e: &Event, meta: ShellMeta, activity: CallActivity) -> (TileState, Option<(String, bool)>) {
    let mut tag = status_tag(e, meta);
    let failed = e.failed || meta.timeout || meta.exit.is_some_and(|c| c != 0);
    let stopped = e.verb == Verb::Stopped || meta.killed || (!meta.has_finished && activity == CallActivity::Orphan);
    let state = if failed {
        TileState::Failed
    } else if stopped {
        tag.get_or_insert_with(|| (opencode_i18n::t!("ui.timeline.shell.stopped").to_owned(), false));
        TileState::Stopped
    } else if meta.has_finished {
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

fn right_status(p: &Pal, tag: Option<&(String, bool)>) -> Option<El> {
    let (label, danger) = tag?;
    let ink = if *danger { p.danger } else { p.muted };
    Some(row().key("right").gap(6.0).center_y().transition(Transition::none()).child(text(label.clone()).key("word").font(UI).color(ink)))
}

fn command_line(p: &Pal, command: &str, font: rune::TextStyle, expandable: bool) -> El {
    let line = text(crate::tools::plain::one_line(command)).key("title").dir(rune::Direction::Ltr).font(font).color(p.text).truncate_fade();
    let line = if expandable { line.shrink().min_w(0.0) } else { readable(p, line).shrink().min_w(0.0) };
    align_baseline(line, UI, font)
}

fn resolve_body<'a, S: TimelineHost>(s: &'a S, session: &str, e: &'a Event) -> Option<Cow<'a, str>> {
    if let Some(body) = e.shell_result.as_deref().and_then(|sr| sr.body.as_deref()).filter(|b| !b.is_empty()) {
        return Some(Cow::Borrowed(body));
    }
    let id = non_empty_shell(e)?;
    if let Some(live) = s.shell_output(id).filter(|o| !o.is_empty()) {
        return Some(Cow::Borrowed(live));
    }
    crate::tools::with_finished_shell(s, session, id, |sr| sr.body.as_deref().filter(|b| !b.is_empty()).map(str::to_owned))
        .flatten()
        .map(Cow::Owned)
}

fn lookup_output<S: TimelineHost>(s: &S, session: &str, sid: &str, prefer_finished: bool) -> Option<String> {
    let from_finished = || {
        crate::tools::with_finished_shell(s, session, sid, |sr| sr.body.as_deref().filter(|b| !b.is_empty()).map(str::to_owned)).flatten()
    };
    let from_live = || s.shell_output(sid).filter(|o| !o.is_empty()).map(str::to_owned);
    if prefer_finished { from_finished().or_else(from_live) } else { from_live().or_else(from_finished) }
}

#[allow(clippy::too_many_arguments)]
fn build_card<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, card_id: &str, command: Option<&str>, e: &Event, meta: ShellMeta, live: bool,
) -> El {
    let body = resolve_body(s, session, e);
    let empty_label = if body.is_some() {
        None
    } else if live && !meta.has_finished {
        Some(opencode_i18n::t!("session.activity.shell.empty"))
    } else if meta.exit == Some(0) {
        Some("(no output, exit code 0)")
    } else {
        Some("(no output)")
    };
    let cmd_owned = command.filter(|c| !c.is_empty()).map(str::to_owned);
    let copy_command = move |_: &mut S| cmd_owned.clone();
    let shell_id = non_empty_shell(e).map(str::to_owned);
    let prefer_finished = e.shell_result.as_deref().and_then(|sr| sr.body.as_deref()).is_some_and(|b| !b.is_empty());
    let fallback = if shell_id.is_some() { None } else { e.shell_result.as_deref().and_then(|sr| sr.body.clone()) };
    let sess = session.to_owned();
    let copy_output = move |s: &mut S| {
        let raw = match shell_id.as_deref() {
            Some(sid) => lookup_output(s, &sess, sid, prefer_finished)?,
            None => fallback.as_deref().filter(|b| !b.is_empty())?.to_owned(),
        };
        Some(crate::tools::plain::clean(&raw).into_owned())
    };
    crate::tools::shell_console(s, p, session, card_id, command, body.as_deref(), empty_label, copy_command, copy_output)
}

fn owning_row_key(key: &str) -> String {
    if let Some(id) = key.strip_prefix("ev-") {
        format!("n-{id}")
    } else if let Some((group, _)) = key.split_once(":events:") {
        group.to_owned()
    } else {
        key.to_owned()
    }
}

fn said_label(prefix: &str, command: &str, tag: Option<&(String, bool)>) -> String {
    match tag {
        Some((w, _)) => format!("{prefix} {command}, {w}"),
        None => format!("{prefix} {command}"),
    }
}

/// Standalone single-shell row rendered when `Timeline icon tiles` is enabled.
#[allow(clippy::too_many_arguments)]
pub(super) fn single_tile<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, e: &Event, command: &str, open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    if e.verb == Verb::Updated {
        return col();
    }
    let opts = TileOpts::from_knobs(s.knobs(), 0, s.reduced_motion() || s.software_decorative_reduced());
    let meta = resolve_meta(s, session, e);
    let activity = event_row::shell_live_activity(s, session, e);
    let expandable = is_expandable(e, meta);
    let (st, tag) = tile_state_and_tag(e, meta, activity);
    let prefix = format!("{} {}", events::verb_word(e.verb), opencode_i18n::t!("ui.tool.shell"));
    let said = said_label(&prefix, command, tag.as_ref());
    let slot_el = tiles::slot(p, opts, TileKind::Shell, st);
    let right = right_status(p, tag.as_ref());
    let left = row().key("left").gap(6.0).center_y().shrink().min_w(0.0)
        .child(command_line(p, command, tiles::CODE_LINE, expandable))
        .children(crate::tools::codemode::repeat_badge(p, e.count));
    if !expandable {
        let line = tiles::row_line("trigger", slot_el, left, right).role("group").label(said).help(command.to_owned());
        return col().w_full().child(line);
    }
    let left = left.child(script_notice::disclosure_arrow(p, open, 24.0));
    let trigger = tiles::hoverable_row_line(p, "trigger", slot_el, left, right)
        .role("button").label(said).expanded(open).help(command.to_owned()).on_press(press);
    let shutting = crate::disclosure::is_shutting(s, key);
    let out = col().w_full().child(trigger);
    if !open && !shutting {
        return out;
    }
    let card = build_card(s, p, session, key, Some(command), e, meta, activity.live());
    let body = crate::disclosure::reveal(s.knobs(), nested_collapsible(p, NESTED_GAP, card, collapse));
    out.child(crate::disclosure::body_slot(body, shutting))
}

#[allow(clippy::too_many_arguments)]
fn expandable_item<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, k: usize, e: &Event, meta: ShellMeta,
    command: &str, said: String, wrap_row: bool, build_trigger: impl FnOnce(bool) -> El,
) -> El {
    let mut key_buf = [0u8; 32];
    let item_key = format_index_key(b"item-", k, &mut key_buf);
    let sub_key = format!("{key}:item-{k}");
    let open = s.expanded().contains(&sub_key);
    let shutting = crate::disclosure::is_shutting(s, &sub_key);
    let row_key = owning_row_key(key);
    let hold = format!("{row_key}/trigger");
    let press = crate::disclosure::set_in_row::<S>(sub_key.clone(), false, row_key.clone(), hold.clone(), 0.0);
    let trigger = event_row::hoverable(p, build_trigger(open))
        .role("button").label(said).expanded(open).help(command.to_owned()).on_press(press);
    let head = if wrap_row { row().w_full().min_w(0.0).child(trigger) } else { trigger };
    let out = col().key(&*item_key).w_full().min_w(0.0).child(head);
    if !open && !shutting {
        return out;
    }
    let live = event_row::shell_live_activity(s, session, e).live();
    let card = build_card(s, p, session, &sub_key, Some(command), e, meta, live);
    let collapse = crate::disclosure::collapse_in_row::<S>(sub_key, false, row_key, hold, 0.0);
    let body = crate::disclosure::reveal(s.knobs(), nested_collapsible(p, NESTED_GAP, card, collapse));
    out.child(crate::disclosure::body_slot(body, shutting))
}

/// One shell item inside a classic / `ContextGroup` events list (`grouped_view`).
pub(super) fn classic_item<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, k: usize, e: &Event) -> El {
    let shell = opencode_i18n::t!("ui.tool.shell");
    let command = e.title.as_deref().unwrap_or("");
    let meta = resolve_meta(s, session, e);
    let expandable = is_expandable(e, meta);
    let tag = status_tag(e, meta);
    let said = said_label(shell, command, tag.as_ref());
    let line = command_line(p, command, TOOL_CODE, expandable);
    let tag_el = tag.as_ref().map(|(w, danger)| super::tag(p, w, *danger));
    if !expandable {
        let mut key_buf = [0u8; 32];
        let item_key = format_index_key(b"item-", k, &mut key_buf);
        return row().key(&*item_key).h(28.0).w_full().gap(6.0).center_y().shrink().min_w(0.0)
            .role("group").label(said).help(command.to_owned())
            .child(text(shell).key("name").font(UI).color(p.muted))
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count)).children(tag_el);
    }
    expandable_item(s, p, session, key, k, e, meta, command, said, true, |open| {
        row().key("trigger").h(28.0).gap(6.0).center_y().shrink().min_w(0.0)
            .child(text(shell).key("name").font(UI).color(p.muted))
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count)).children(tag_el)
            .child(script_notice::disclosure_arrow(p, open, 24.0))
    })
}

/// One shell item inside a multi-shell tiled events list (`view_tiles`).
pub(super) fn tile_item<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, k: usize, e: &Event) -> El {
    let shell = opencode_i18n::t!("ui.tool.shell");
    let command = e.title.as_deref().unwrap_or("");
    let meta = resolve_meta(s, session, e);
    let expandable = is_expandable(e, meta);
    let tag = status_tag(e, meta);
    let said = said_label(shell, command, tag.as_ref());
    let line = command_line(p, command, tiles::CODE_LINE, expandable);
    if !expandable {
        let mut key_buf = [0u8; 32];
        let item_key = format_index_key(b"item-", k, &mut key_buf);
        let mut r = row().key(&*item_key).h(tiles::ROW_H).w_full().gap(6.0).center_y().shrink().min_w(0.0)
            .role("group").label(said).help(command.to_owned())
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count));
        if let Some((w, danger)) = tag {
            r = r.child(el().grow(1.0)).child(text(w).key("status").font(UI).color(if danger { p.danger } else { p.muted }));
        }
        return r;
    }
    expandable_item(s, p, session, key, k, e, meta, command, said, false, |open| {
        let mut base = row().key("trigger").h(tiles::ROW_H).gap(6.0).center_y().shrink().min_w(0.0)
            .child(line).children(crate::tools::codemode::repeat_badge(p, e.count))
            .child(script_notice::disclosure_arrow(p, open, 24.0));
        if let Some((w, danger)) = tag {
            base = base.child(el().grow(1.0)).child(text(w).key("status").font(UI).color(if danger { p.danger } else { p.muted }));
        }
        base.self_stretch()
    })
}
