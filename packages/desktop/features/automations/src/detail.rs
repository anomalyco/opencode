//! Right-hand 40% automation inspector: header, fluid 32-bar strip, and label-free body.

use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{
    AutomationAction, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTrigger,
};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Color, Direction, El, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use serde_json::Value;
use session_view::focus::FocusExt as _;

use super::fold::{self, Fold};
use super::format::{
    at_trigger_instant, format_date, instant_zone_tooltip, relative_time, status_label,
    trigger_time_span,
};
use super::list::strip;
use super::parts::{
    Body, META, SHELL_CODE, SUB, SUB_TNUM, copy_icon_button, copy_path_button, fold_key,
    muted_rule, render_body, selectable_text, session_link,
};
use super::source::{self, Entry, MutatePhase, Operation};
use super::{AutomationsHost, DETAIL_STRIP_LEN, RunTick};

/// The container that holds what a run does: its prompt, code or command.
pub const DO_BODY: &str = "auto-do-body";
const SOURCE_FOLD: &str = "auto-source-open";
const OUTPUT_SLOT: &str = "auto-last-output";
const ARGS_SLOT: &str = "auto-do-args";
const RECENT_LIMIT: usize = 5;

const DETAIL_TITLE: TextStyle = TextStyle::new(16.0, 560.0).lh(22.0).tracking(-0.16);
const TALLY_TNUM: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).features("\"tnum\"");

#[derive(Clone, Copy)]
enum EntryAction {
    Run,
    Pause,
    Resume,
    Edit,
    Delete,
    Fix,
}

fn run_entry_action(s: &mut dyn AutomationsHost, target: &Entry, action: EntryAction, tx: &mut Tx) {
    match action {
        EntryAction::Run => source::mutate(s, target, Operation::Run, tx),
        EntryAction::Pause => source::mutate(s, target, Operation::Pause, tx),
        EntryAction::Resume => source::mutate(s, target, Operation::Resume, tx),
        EntryAction::Edit => {
            tx.instant();
            super::edit::open(s, target);
        }
        EntryAction::Delete => {
            tx.instant();
            super::ask_delete(
                s,
                target.key.clone(),
                target.server.clone(),
                target.row.id.clone(),
                target.row.name.clone(),
            );
        }
        EntryAction::Fix => super::fix_in_session(s, target, tx),
    }
}

struct HeaderSpec<'a> {
    server_label: Option<&'a str>,
    failed: bool,
    busy: bool,
    running: bool,
    now_ms: i64,
    width: f32,
}

struct SessionLinkArgs<'a> {
    key: &'a str,
    server: ServerKey,
    id: &'a str,
    title: String,
    font: TextStyle,
}

trait DetailOps {
    fn session_link(&self, p: &Pal, args: SessionLinkArgs<'_>) -> El;
    fn copy_path_button(&self, p: &Pal, id: &str, shown: String, full_path: String) -> El;
    fn copy_icon(&self, p: &Pal, id: &str, slot: &'static str, body: Rc<str>) -> El;
    fn render_body(&self, p: &Pal, id: &str, slot: &'static str, body: &Rc<str>, kind: Body) -> El;
    fn scroll_pane(&self, p: &Pal, viewport: El, content: El) -> El;
    fn wire_entry_button(&self, btn: Button, target: &Rc<Entry>, action: EntryAction) -> Button;
    fn wire_select_run(&self, el: El, idx: usize) -> El;
    fn wire_fold_button(&self, btn: Button, key: String) -> Button;
}

const _: Option<&dyn DetailOps> = None;

impl<H: AutomationsHost + 'static> DetailOps for H {
    fn session_link(&self, p: &Pal, args: SessionLinkArgs<'_>) -> El {
        session_link::<H>(p, args.key, args.server, args.id, args.title, args.font)
    }

    fn copy_path_button(&self, p: &Pal, id: &str, shown: String, full_path: String) -> El {
        copy_path_button(self, p, id, shown, full_path)
    }

    fn copy_icon(&self, p: &Pal, id: &str, slot: &'static str, body: Rc<str>) -> El {
        copy_icon_button(self, p, id, slot, body)
    }

    fn render_body(&self, p: &Pal, id: &str, slot: &'static str, body: &Rc<str>, kind: Body) -> El {
        render_body(self, p, id, slot, body, kind)
    }

    fn scroll_pane(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("automations-detail-scroll")
            .bar(session_view::scroller::Bar::ScrollView)
            .build::<H>(p, viewport, content)
    }

    fn wire_entry_button(&self, btn: Button, target: &Rc<Entry>, action: EntryAction) -> Button {
        let target = Rc::clone(target);
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_entry_action(s, &target, action, tx))
    }

    fn wire_select_run(&self, el: El, idx: usize) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            s.automations_mut().selected_run = Some(idx);
        })
    }

    fn wire_fold_button(&self, btn: Button, key: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            s.automations_mut().folds.step(&key, fold::Event::Toggle);
        })
    }
}

pub(super) fn inspector<H: AutomationsHost + 'static>(
    s: &H,
    p: &Pal,
    entry: &Rc<Entry>,
    multi_server: bool,
    width: f32,
) -> El {
    inspector_inner(s, s, p, entry, multi_server, width)
}

#[inline(never)]
fn inspector_inner(
    s: &dyn AutomationsHost,
    ops: &dyn DetailOps,
    p: &Pal,
    entry: &Rc<Entry>,
    multi_server: bool,
    width: f32,
) -> El {
    let st = s.automations();
    let info = &entry.row;
    let busy = !matches!(st.mutate, MutatePhase::Idle);
    let running = source::is_running(s, entry);
    let failed = !running && info.last_outcome == Some(AutomationOutcome::Failed) && info.status != AutomationStatus::Done;
    let now_ms = s.now_minute_ms();
    let server_label = multi_server
        .then(|| s.server_label(&entry.server))
        .filter(|lbl| !lbl.trim().is_empty());

    let mut fallback = None;
    let runs = strip::effective_runs(st, entry, &mut fallback);
    let active_run = strip::active_run_index(st.selected_run, runs.len());

    let pad_x = if width >= 440.0 { 28.0 } else { 20.0 };
    let inner_w = (width - 2.0 * pad_x).max(200.0);

    let head = header(
        s,
        p,
        entry,
        HeaderSpec {
            server_label: server_label.as_deref(),
            failed,
            busy,
            running,
            now_ms,
            width,
        },
        ops,
    );

    let mut content = col()
        .w_full()
        .px(pad_x)
        .py(24.0)
        .gap(20.0)
        .child(head)
        .child(muted_rule(p));

    if runs.len() >= 2 {
        content = content.child(chart_block(p, runs, active_run, inner_w, ops));
    }

    let runs_el = recent_runs(p, entry, runs, active_run, ops);
    let creator_el = creator_link(p, entry, ops);

    content = match &info.action {
        AutomationAction::Prompt { to, .. } if !failed => content
            .child(prompt_block(p, entry, to, ops))
            .child(muted_rule(p))
            .child(runs_el)
            .children(creator_el.map(|link| row().w_full().min_w(0.0).child(link))),
        AutomationAction::Prompt { to, .. } => content
            .child(runs_el)
            .child(muted_rule(p))
            .child(prompt_block(p, entry, to, ops))
            .children(creator_el.map(|link| row().w_full().min_w(0.0).child(link))),
        AutomationAction::Shell { .. } | AutomationAction::Code { .. } => content
            .child(runs_el)
            .child(muted_rule(p))
            .child(source_block(s, p, entry, creator_el, ops)),
    };

    let viewport = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .scroll_fade(rune::ScrollFade::strength(16.0));

    col()
        .key("auto-detail-article")
        .role("article")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(p.bg_base.mix(p.bg_deep, 0.35))
        .child(ops.scroll_pane(p, viewport, content))
}

#[inline(never)]
fn header(
    s: &dyn AutomationsHost,
    p: &Pal,
    entry: &Rc<Entry>,
    spec: HeaderSpec<'_>,
    ops: &dyn DetailOps,
) -> El {
    let HeaderSpec { server_label, failed, busy, running, now_ms, width } = spec;
    let info = &entry.row;
    let is_event = matches!(info.trigger, AutomationTrigger::Event { .. });
    let expired = info.status == AutomationStatus::Done && info.last_outcome == Some(AutomationOutcome::Expired);

    let trigger_el = if let AutomationTrigger::Event { args, .. } = &info.trigger {
        match event_filter_tooltip(args.as_ref()) {
            Some(tip) => text(&entry.trigger)
                .key("auto-when-trigger")
                .font(SUB)
                .color(p.muted)
                .help(tip)
                .help_above()
                .dir(Direction::Auto),
            None => text(&entry.trigger).key("auto-when-trigger").font(SUB).color(p.muted).dir(Direction::Auto),
        }
    } else if let Some((before, time, after)) = trigger_time_span(info, &entry.trigger) {
        let time_el = match at_trigger_instant(info) {
            Some(at_ms) => instant_with_zone(time, at_ms, &info.tz, SUB, p.muted),
            None => text(time).font(SUB).color(p.muted).help(info.tz.clone()).help_above(),
        };
        let mut r = row().key("auto-when-trigger").center_y().shrink().min_w(0.0);
        if !before.is_empty() {
            r = r.child(text(before).font(SUB).color(p.muted));
        }
        r = r.child(time_el);
        if !after.is_empty() {
            r = r.child(text(after).font(SUB).color(p.muted));
        }
        r
    } else {
        text(&entry.trigger).key("auto-when-trigger").font(SUB).color(p.muted).dir(Direction::Auto)
    };

    let status_el = if running {
        row()
            .gap(5.0)
            .center_y()
            .child(opencode_ui::widgets::loader().size(11.0).build(&kit(p)).a11y_hidden())
            .child(text(t!("automations.status.running")).font(SUB).color(p.text).nowrap())
    } else if failed {
        let label = if info.status == AutomationStatus::Paused {
            status_label(info)
        } else {
            t!("automations.note.failed")
        };
        let mut r = row()
            .gap(4.0)
            .center_y()
            .child(text(label).font(SUB).color(p.danger).nowrap());
        if let Some(at) = info.last_run_at {
            r = r.child(text(relative_time(at, now_ms)).font(SUB_TNUM).color(p.danger).nowrap());
        }
        r
    } else if info.status == AutomationStatus::Active
        && let Some(at) = info.next_due_at
    {
        instant_with_zone(
            t!("automations.nextRun", time = relative_time(at, now_ms)),
            at,
            &info.tz,
            SUB_TNUM,
            p.faint,
        )
    } else if info.status == AutomationStatus::Active && is_event {
        text(t!("automations.note.live")).font(SUB).color(p.faint).nowrap()
    } else if info.status == AutomationStatus::Paused {
        text(t!("automations.status.paused")).font(SUB).color(p.faint).nowrap()
    } else if expired && let Some(at) = info.expires {
        let template = t!("automations.endedOn", date = SLOT);
        sentence(template, instant_with_zone(format_date(at), at, &info.tz, SUB_TNUM, p.faint), p.faint, SUB)
    } else {
        text(status_label(info)).font(SUB).color(p.faint).nowrap()
    };

    let shown_dir = s.tilde(&entry.server, &info.directory);
    let mut sub = row()
        .key("auto-detail-status")
        .w_full()
        .flex_wrap()
        .gaps(3.0, 10.0)
        .center_y()
        .child(trigger_el)
        .child(ops.copy_path_button(p, &entry.key, shown_dir, info.directory.clone()));
    if let Some(srv) = server_label {
        sub = sub.child(text(srv.to_owned()).font(SUB).color(p.faint).dir(Direction::Auto));
    }
    sub = sub.child(status_el);
    if info.status != AutomationStatus::Done
        && let Some(at) = info.expires
    {
        sub = sub.child(
            row()
                .gap(4.0)
                .center_y()
                .child(text(t!("automations.expires")).font(SUB).color(p.faint).nowrap())
                .child(instant_with_zone(format_date(at), at, &info.tz, SUB_TNUM, p.faint)),
        );
    }

    let show_run = info.status == AutomationStatus::Active && !is_event;
    let show_pause = info.status != AutomationStatus::Done;
    let btn_count = usize::from(failed) + usize::from(show_run) + usize::from(show_pause) + 2;
    let btn_size = if width >= 520.0 || (btn_count <= 4 && width >= 440.0) {
        ControlSize::Regular
    } else {
        ControlSize::Small
    };

    let k = &kit(p);
    let mut actions = row().key("auto-detail-actions").w_full().gap(8.0).flex_wrap().center_y();
    if failed {
        let fix_btn = button(t!("automations.action.fixInSession"), ButtonVariant::Neutral)
            .control_size(btn_size);
        actions = actions.child(
            ops.wire_entry_button(fix_btn, entry, EntryAction::Fix)
                .build(k)
                .key("auto-fix-in-session"),
        );
    }
    // Event watches run only when their event arrives (`packages/app/src/automations/view.tsx`).
    if show_run {
        if running {
            actions = actions.child(
                button(t!("automations.action.running"), ButtonVariant::Loading)
                    .control_size(btn_size)
                    .leading(opencode_ui::widgets::loader().size(13.0).build(k).a11y_hidden())
                    .build(k)
                    .key("auto-run-now"),
            );
        } else {
            let btn = button(t!("automations.action.runNow"), ButtonVariant::Neutral)
                .control_size(btn_size)
                .disabled(busy);
            actions = actions.child(ops.wire_entry_button(btn, entry, EntryAction::Run).build(k).key("auto-run-now"));
        }
    }
    if show_pause {
        let paused = info.status == AutomationStatus::Paused;
        let label = if paused { t!("automations.action.resume") } else { t!("automations.action.pause") };
        let action = if paused { EntryAction::Resume } else { EntryAction::Pause };
        let btn = button(label, ButtonVariant::Neutral).control_size(btn_size).disabled(busy);
        actions = actions.child(ops.wire_entry_button(btn, entry, action).build(k).key("auto-pause-resume"));
    }
    let edit_btn = button(t!("common.edit"), ButtonVariant::Neutral).control_size(btn_size).disabled(busy);
    actions = actions.child(ops.wire_entry_button(edit_btn, entry, EntryAction::Edit).build(k).key("auto-edit"));
    let delete_btn = button(t!("automations.delete.button"), ButtonVariant::Danger).control_size(btn_size).disabled(busy);
    actions = actions.child(ops.wire_entry_button(delete_btn, entry, EntryAction::Delete).build(k).key("auto-delete"));

    col()
        .key("auto-detail-header")
        .w_full()
        .gap(14.0)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text(&entry.name)
                        .key("auto-detail-name")
                        .role("heading")
                        .level(2)
                        .font(DETAIL_TITLE)
                        .color(p.text)
                        .w_full()
                        .wrap()
                        .dir(Direction::Auto),
                )
                .child(sub),
        )
        .child(actions)
}

fn chart_block(
    p: &Pal,
    runs: &[RunTick],
    active_run: Option<usize>,
    inner_w: f32,
    ops: &dyn DetailOps,
) -> El {
    let gap = if inner_w >= 500.0 { 3.0 } else { 2.5 };
    let bars = strip::detail_strip(p, runs, DETAIL_STRIP_LEN, gap, active_run, |bar, idx| {
        ops.wire_select_run(bar, idx)
    });
    let counts = strip::tally(runs, DETAIL_STRIP_LEN);
    let mut items: Vec<(usize, &'static str, Color)> = Vec::new();
    if counts.failed > 0 {
        items.push((counts.failed, t!("automations.note.failed"), p.danger));
    }
    if counts.late > 0 {
        items.push((counts.late, t!("rune.automations.outcome.late"), p.muted));
    }
    if counts.disabled > 0 {
        items.push((counts.disabled, t!("rune.automations.outcome.disabled"), p.muted));
    }
    if counts.skipped > 0 {
        items.push((counts.skipped, t!("rune.automations.outcome.skipped"), p.muted));
    }
    if items.is_empty() {
        return bars;
    }

    let mut tally_row = row().gap(4.0).flex_wrap().justify_end().center_y();
    let last = items.len() - 1;
    for (i, (n, label, ink)) in items.iter().enumerate() {
        let suffix = if i < last { "," } else { "" };
        let phrase = format!("{} {label}{suffix}", opencode_i18n::integer(*n as i64));
        tally_row = tally_row.child(text(phrase).font(TALLY_TNUM).color(*ink).nowrap());
    }

    if inner_w >= 360.0 && items.len() <= 2 && counts.disabled == 0 {
        row()
            .w_full()
            .gap(12.0)
            .center_y()
            .child(col().w(0.0).grow(1.0).shrink().min_w(0.0).child(bars))
            .child(tally_row.pb(2.0))
    } else {
        col()
            .w_full()
            .gap(6.0)
            .child(bars)
            .child(row().w_full().justify_end().child(tally_row))
    }
}

fn prompt_block(p: &Pal, entry: &Entry, to: &AutomationTarget, ops: &dyn DetailOps) -> El {
    let body = entry.action_body();
    let target = match to {
        AutomationTarget::Session(id) => {
            let link = ops.session_link(
                p,
                SessionLinkArgs {
                    key: "auto-recipient-link",
                    server: entry.server.clone(),
                    id,
                    title: entry
                        .recipient
                        .clone()
                        .unwrap_or_else(|| t!("automations.session.unknown").to_owned()),
                    font: META,
                },
            );
            sentence(t!("automations.do.prompt", session = SLOT), link, p.faint, META).w_full()
        }
        AutomationTarget::Subagent { agent, .. } => {
            text(t!("automations.do.subagent", agent = agent)).font(META).color(p.faint).w_full().wrap()
        }
    };

    col()
        .key(DO_BODY)
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_start()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .pt(1.0)
                        .child(ops.render_body(p, &entry.key, DO_BODY, &body, Body::Prompt)),
                )
                .child(ops.copy_icon(p, &entry.key, DO_BODY, body)),
        )
        .child(target)
}

fn source_well(p: &Pal, inner: El) -> El {
    col()
        .w_full()
        .px(12.0)
        .py(9.0)
        .radius(6.0)
        .fill(p.bg_deep.mix(p.bg_base, 0.28))
        .border(0.5, p.border_muted)
        .child(inner)
}

fn args_block(p: &Pal, entry: &Entry, ops: &dyn DetailOps) -> Option<El> {
    let args = entry.pretty_args()?;
    let inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(t!("automations.argsHint")).font(SUB).color(p.faint).grow(1.0).shrink().truncate())
                .child(ops.copy_icon(p, &entry.key, ARGS_SLOT, Rc::clone(&args))),
        )
        .child(ops.render_body(p, &entry.key, ARGS_SLOT, &args, Body::Arguments));
    Some(source_well(p, inner))
}

fn source_block(
    s: &dyn AutomationsHost,
    p: &Pal,
    entry: &Entry,
    creator: Option<El>,
    ops: &dyn DetailOps,
) -> El {
    let body = entry.action_body();
    let is_code = matches!(entry.row.action, AutomationAction::Code { .. });
    if body.trim().lines().count() <= 3 {
        let trimmed: Rc<str> = Rc::from(body.trim());
        let inline = row()
            .key(DO_BODY)
            .w_full()
            .gap(8.0)
            .items_start()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .pt(3.0)
                    .child(selectable_text(Rc::clone(&trimmed), SHELL_CODE, p.text.mix(p.muted, 0.22), Direction::Ltr)),
            )
            .child(ops.copy_icon(p, &entry.key, DO_BODY, trimmed));
        return col()
            .w_full()
            .gap(10.0)
            .child(inline)
            .children(args_block(p, entry, ops))
            .children(creator.map(|link| row().w_full().min_w(0.0).child(link)));
    }

    let key = fold_key(&entry.key, SOURCE_FOLD);
    let open = s.automations().folds.get(&key) == Fold::Open;
    let verb = if open { t!("automations.group.hide") } else { t!("automations.group.show") };
    let noun = if is_code { t!("rune.automations.edit.code") } else { t!("rune.automations.edit.command") };
    let toggle = ops
        .wire_fold_button(
            button(format!("{verb} {noun}"), ButtonVariant::GhostMuted).control_size(ControlSize::Small),
            key,
        )
        .build(&kit(p))
        .key("auto-source-toggle")
        .expanded(open);

    let mut bar = row().w_full().gap(8.0).center_y().min_w(0.0);
    if let Some(link) = creator {
        bar = bar.child(link).child(spacer()).child(toggle);
    } else {
        bar = bar.child(toggle);
    }

    let mut block = col().w_full().gap(10.0).child(bar);
    if open {
        let kind = if is_code { Body::Script } else { Body::Command };
        let code_row = row()
            .key(DO_BODY)
            .w_full()
            .gap(8.0)
            .items_start()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .child(ops.render_body(p, &entry.key, DO_BODY, &body, kind)),
            )
            .child(ops.copy_icon(p, &entry.key, DO_BODY, body));
        block = block.child(source_well(p, code_row)).children(args_block(p, entry, ops));
    }
    block
}

fn recent_runs(
    p: &Pal,
    entry: &Entry,
    runs: &[RunTick],
    active_run: Option<usize>,
    ops: &dyn DetailOps,
) -> El {
    if runs.is_empty() {
        return text(t!("automations.neverRun")).font(SUB).color(p.faint);
    }

    let len = runs.len();
    let newest_start = len.saturating_sub(RECENT_LIMIT);
    let mut indices = Vec::with_capacity(RECENT_LIMIT.min(len));
    if let Some(active) = active_run
        && active < newest_start
    {
        // Keep an older bar clicked in the 24/32-bar strip visible at the top of the list.
        indices.push(active);
        let tail_start = len.saturating_sub(RECENT_LIMIT - 1);
        indices.extend((tail_start..len).rev());
    } else {
        indices.extend((newest_start..len).rev());
    }

    let tz = &entry.row.tz;
    let mut list = col().key("auto-recent-runs").w_full().gap(2.0);
    for idx in indices {
        let tick = &runs[idx];
        let active = active_run == Some(idx);
        let (_, dot_fill) = strip::bar_style(p, tick, active);
        let date_str = format_date(tick.at_ms);
        let outcome = strip::outcome_label(tick.outcome);
        let outcome_ink = if tick.outcome == AutomationOutcome::Failed { p.danger } else { p.muted };
        let ts_ink = if active { p.text } else { p.muted };
        let ts_el = instant_with_zone(date_str.clone(), tick.at_ms, tz, SUB_TNUM, ts_ink).nowrap().a11y_hidden();

        let out_body = if active {
            (idx + 1 == len)
                .then(|| entry.last_output_body())
                .flatten()
                .or_else(|| {
                    tick.output
                        .as_deref()
                        .map(str::trim_end)
                        .filter(|o| !o.is_empty())
                        .map(Rc::<str>::from)
                })
        } else {
            None
        };
        let run_id = active.then(|| format!("{}\0run:{idx}_{}", entry.key, tick.at_ms));

        let mut head = row()
            .role("button")
            .label(format!("{date_str}, {outcome}"))
            .w_full()
            .h(if active { 30.0 } else { 28.0 })
            .px(10.0)
            .gap(8.0)
            .radius(6.0)
            .center_y()
            .hover(if active { Color::TRANSPARENT } else { p.hover })
            .focus_inset(p)
            .child(el().size(5.0, 5.0).radius(2.5).fill(dot_fill).a11y_hidden())
            .child(ts_el)
            .child(text(outcome).font(SUB).color(outcome_ink).truncate().shrink().min_w(0.0).a11y_hidden());

        if let (Some(out), Some(rid)) = (&out_body, &run_id) {
            head = head
                .child(spacer())
                .child(ops.copy_icon(p, rid, OUTPUT_SLOT, Rc::clone(out)));
        }
        let head = ops.wire_select_run(head, idx);

        if active {
            let mut card = col()
                .w_full()
                .radius(6.0)
                .fill(p.bg_base.mix(p.bg_deep, 0.16))
                .border(0.5, p.border_muted)
                .child(head);
            if let (Some(out), Some(rid)) = (&out_body, &run_id) {
                card = card.child(
                    col()
                        .w_full()
                        .px(10.0)
                        .pt(2.0)
                        .pb(10.0)
                        .child(ops.render_body(p, rid, OUTPUT_SLOT, out, Body::Output)),
                );
            }
            list = list.child(card);
        } else {
            list = list.child(head);
        }
    }
    list
}

fn creator_link(p: &Pal, entry: &Entry, ops: &dyn DetailOps) -> Option<El> {
    let id = entry.row.session_id.as_deref()?;
    let name = entry.creator.as_ref()?;
    if matches!(&entry.row.action, AutomationAction::Prompt { to: AutomationTarget::Session(rid), .. } if rid == id) {
        return None;
    }
    Some(ops.session_link(
        p,
        SessionLinkArgs {
            key: "auto-creator-link",
            server: entry.server.clone(),
            id,
            title: name.clone(),
            font: SUB,
        },
    ))
}

fn instant_with_zone(words: String, at_ms: i64, tz: &str, font: TextStyle, ink: Color) -> El {
    let (primary, secondary) = instant_zone_tooltip(at_ms, tz);
    let el = text(words).font(font).color(ink).help(primary).help_above();
    match secondary {
        Some(row) => el.help_row(row),
        None => el,
    }
}

fn event_filter_tooltip(args: Option<&serde_json::Map<String, Value>>) -> Option<String> {
    let map = args.filter(|m| !m.is_empty())?;
    if map.values().any(|v| v.is_object() || v.is_array()) {
        return serde_json::to_string_pretty(&Value::Object(map.clone())).ok();
    }
    Some(map.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join(", "))
}

const SLOT: &str = "\u{1}";

fn sentence(template: String, slot: El, ink: Color, font: TextStyle) -> El {
    let (before, after) = template.split_once(SLOT).unwrap_or((&template, ""));
    let words = |part: &str| (!part.is_empty()).then(|| text(part.to_owned()).font(font).color(ink));
    row().flex_wrap().center_y().min_w(0.0).children(words(before)).child(slot).children(words(after))
}
