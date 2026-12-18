//! The selected automation as one reading column: its header, what it does, how its last run
//! went and where it runs.

use std::borrow::Cow;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTrigger};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Direction, El, Span, Tx, col, el, row, spacer, text};
use rune_kit::{ButtonVariant, ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::App;
use crate::popup::MenuButton as _;
use crate::popup::{self, Align, Item, Menu};

use super::AUTOMATIONS;
use super::format::{at_trigger_instant, format_date, instant_zone_tooltip, relative_time, status_label, trigger_time_span};
use super::parts::{BODY, BODY_MED, CODE, META, META_MED, TITLE, Body, Pieces, Section, copy_path_button, inline_token, selectable_text, session_link};
use super::source::{self, Entry, MutatePhase, Operation};

/// The slots that hold what a run does, the arguments a script is passed and what the last run
/// printed.
pub(super) const DO_BODY: &str = "auto-do-body";
pub(super) const DO_ARGS: &str = "auto-do-args";
pub(super) const LAST_OUTPUT: &str = "auto-last-output";

/// A failed run that still matters: the automation has not ended.
pub(super) fn failed(entry: &Entry) -> bool {
    entry.row.last_outcome == Some(AutomationOutcome::Failed) && entry.row.status != AutomationStatus::Done
}

/// The name an automation goes by, on one line: its own with each run of whitespace as a
/// space, or its ID when it has none.
pub(super) fn title(entry: &Entry) -> Cow<'_, str> {
    let name = entry.name.trim();
    if name.is_empty() {
        return Cow::Borrowed(&entry.row.id);
    }
    if !name.contains(|c: char| c.is_whitespace() && c != ' ') {
        return Cow::Borrowed(name);
    }
    Cow::Owned(name.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The automation top to bottom for a page that scrolls, in a column `width` wide. A long
/// prompt, script, command or output folds to its first lines.
pub(super) fn column(s: &App, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    let (desc, kind) = action_desc(p, entry);
    let body = entry.action_body();
    let blank = body.trim().is_empty();
    let Pieces { copy, clip, toggle } = Section { slot: DO_BODY, body, kind }.pieces(s, p, &entry.key, true);
    let mut action = card(p)
        .padding(16.0)
        .gap(12.0)
        .child(caption(desc, (!blank).then_some(copy)))
        .children((!blank).then(|| col().key("auto-do").w_full().child(clip).children(toggle)));
    if let Some(args) = entry.pretty_args() {
        let Pieces { copy, clip, toggle } = Section { slot: DO_ARGS, body: args, kind: Body::Arguments }.pieces(s, p, &entry.key, true);
        action = action.child(col().key("auto-args").w_full().gap(4.0).child(args_label(p, copy)).child(clip).children(toggle));
    }
    let result = if failed(entry) {
        // The header already resumes a paused automation, so a failure offers only the fix.
        let words = failure_words(s, p, entry, Some(128.0));
        Some(card(p).key("auto-failure-card").role("alert").padding(16.0).gap(12.0).child(words).child(row().child(fix_button(p, entry))))
    } else {
        entry.last_output_body().map(|out| {
            let Pieces { copy, clip, toggle } = Section { slot: LAST_OUTPUT, body: out, kind: Body::Output }.pieces(s, p, &entry.key, true);
            col().key("auto-last-run").w_full().gap(6.0).child(output_label(s, p, entry, copy)).child(well(p).child(clip).children(toggle))
        })
    };
    col()
        .key("auto-detail-column")
        .gap(20.0)
        .child(head(s, p, entry, multi_project, width).w_full())
        .child(action)
        .children(result)
        .child(facts(s, p, entry))
}

/// The automation's name over how it stands and what sets it off, its controls at the end, or
/// under them in a column too narrow for both.
pub(super) fn head(s: &App, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    let running = source::is_running(s, entry);
    // The name and what sets it off wrap rather than cut: nothing else on the page holds them
    // whole.
    let name = text(title(entry).into_owned()).key("auto-detail-name").font(TITLE).color(p.text).dir(Direction::Auto).wrap_anywhere().max_lines(3);
    let heading = col()
        .min_w(0.0)
        .child(name)
        .child(status_line(s, p, entry, running, multi_project).mt(4.0))
        .child(col().w_full().child(trigger(p, entry)));
    let actions = actions(s, p, entry, running);
    if width < 560.0 {
        return col().gap(12.0).child(heading.w_full()).child(actions.flex_wrap());
    }
    row().gap(16.0).items_start().child(heading.grow(1.0).shrink()).child(actions)
}

/// How the automation stands, when it runs next and its project, on one line that never wraps:
/// the project gives way.
fn status_line(s: &App, p: &Pal, entry: &Entry, running: bool, multi_project: bool) -> El {
    let info = &entry.row;
    let dot = || text("·").font(BODY).color(p.faint).a11y_hidden();
    let mut line = row().key("auto-detail-status").w_full().gap(8.0).center_y().child(row().child(status(p, entry, running)));
    if info.status == AutomationStatus::Active
        && let Some(at) = info.next_due_at
    {
        line = line.child(dot()).child(
            text(t!("automations.nextRun", time = relative_time(at, s.now_minute_ms())))
                .font(BODY)
                .color(p.muted)
                .help(format_date(at))
                .help_above(),
        );
    }
    if multi_project && !entry.project_name.trim().is_empty() {
        line = line.child(dot()).child(text(&entry.project_name).font(BODY).color(p.muted).dir(Direction::Auto).shrink().min_w(0.0).truncate());
    }
    line
}

/// How it stands: running, failed, ended, live, paused or active.
fn status(p: &Pal, entry: &Entry, running: bool) -> El {
    let info = &entry.row;
    let pill = |ink: rune::Color, label: &str| {
        row()
            .gap(6.0)
            .center_y()
            .child(el().size(6.0, 6.0).radius(3.0).fill(ink).a11y_hidden())
            .child(text(label.to_owned()).font(BODY).color(ink))
    };
    if running {
        return row()
            .gap(6.0)
            .center_y()
            .child(rune_kit::Loader::new().size(12.0).build(&kit(p)))
            .child(text(t!("automations.status.running")).font(BODY).color(p.text));
    }
    if failed(entry) {
        return pill(p.danger, t!("automations.note.failed"));
    }
    if info.status == AutomationStatus::Done
        && info.last_outcome == Some(AutomationOutcome::Expired)
        && let Some(at) = info.expires
    {
        return sentence(t!("automations.endedOn", date = SLOT), instant_with_zone(p, format_date(at), at, &info.tz, BODY), p.muted);
    }
    match info.status {
        AutomationStatus::Active if matches!(info.trigger, AutomationTrigger::Event { .. }) => pill(p.success, t!("automations.note.live")),
        AutomationStatus::Active => text(status_label(info)).font(BODY).color(p.text),
        AutomationStatus::Paused => text(t!("automations.status.paused")).font(BODY).color(p.muted),
        AutomationStatus::Done => text(status_label(info)).font(BODY).color(p.muted),
    }
}

/// What sets it off, as one run of text, so a schedule too long for its line wraps as a
/// sentence does. A time keeps its ink, and the line tells its zone.
fn trigger(p: &Pal, entry: &Entry) -> El {
    let info = &entry.row;
    let line = text(&entry.trigger).key("auto-when-trigger").font(BODY).color(p.muted).wrap_anywhere().dir(Direction::Auto);
    if let AutomationTrigger::Event { args, .. } = &info.trigger {
        return match event_filter_tooltip(args.as_ref()) {
            Some(tip) => line.color(p.text).help(tip).help_above(),
            None => line,
        };
    }
    let Some((before, time, _)) = trigger_time_span(info, &entry.trigger) else { return line };
    let line = line.spans(vec![Span::new(before.len(), before.len() + time.len()).color(p.text)]).help_above();
    match at_trigger_instant(info).map(|at_ms| instant_zone_tooltip(at_ms, &info.tz)) {
        Some((primary, Some(local))) => line.help(primary).help_row(local),
        Some((primary, None)) => line.help(primary),
        None => line.help(info.tz.clone()),
    }
}

/// Run now and Pause or Resume as buttons, then the menu that holds Edit and Delete. An
/// automation that is done has neither button, so Edit stands in their place.
fn actions(s: &App, p: &Pal, entry: &Rc<Entry>, running: bool) -> El {
    let info = &entry.row;
    let busy = !matches!(s.kernel.slots.get(&AUTOMATIONS).mutate, MutatePhase::Idle);
    let mut actions = row().key("auto-detail-actions").gap(8.0).center_y();
    // Event watches run only when their event arrives (`packages/app/src/automations/view.tsx`).
    if info.status == AutomationStatus::Active && !matches!(info.trigger, AutomationTrigger::Event { .. }) {
        if running {
            actions = actions.child(
                button(t!("automations.action.running"), ButtonVariant::Loading)
                    .control_size(ControlSize::Small)
                    .leading(rune_kit::Loader::new().size(14.0).build(&kit(p)))
                    .build(&kit(p))
                    .key("auto-run-now"),
            );
        } else {
            let target = Rc::clone(entry);
            actions = actions.child(
                button(t!("automations.action.runNow"), ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .disabled(busy)
                    .on_press(move |s: &mut App, tx: &mut Tx| source::mutate(s, &target, Operation::Run, tx))
                    .build(&kit(p))
                    .key("auto-run-now"),
            );
        }
    }
    let done = info.status == AutomationStatus::Done;
    if done {
        let target = Rc::clone(entry);
        actions = actions.child(
            button(t!("common.edit"), ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    super::edit::open(s, &target);
                })
                .build(&kit(p))
                .key("auto-edit"),
        );
    } else {
        let paused = info.status == AutomationStatus::Paused;
        let label = if paused { t!("automations.action.resume") } else { t!("automations.action.pause") };
        let op = if paused { Operation::Resume } else { Operation::Pause };
        let target = Rc::clone(entry);
        actions = actions.child(
            button(label, ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press(move |s: &mut App, tx: &mut Tx| source::mutate(s, &target, op, tx))
                .build(&kit(p))
                .key("auto-pause-resume"),
        );
    }
    let target = Rc::clone(entry);
    actions.child(
        IconButton::new(&ic::OUTLINE_DOTS)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(t!("common.moreOptions"))
            .expanded(s.popup.open_at(MORE))
            .disabled(busy)
            .build(&kit(p))
            .key(MORE)
            .menu_button(MORE, move |s: &mut App, tx: &mut Tx| open_more(s, &target, !done, tx)),
    )
}

/// The key of the header's menu button, which its menu hangs from.
const MORE: &str = "auto-more";

/// The header's menu: Edit, unless a button already offers it, and Delete.
fn open_more(s: &mut App, entry: &Rc<Entry>, edit: bool, tx: &mut Tx) {
    let mut menu = Menu::new(t!("common.moreOptions")).min_width(160.0).align(Align::End).gap(6.0);
    if edit {
        menu = menu.item(Item::new("edit", t!("common.edit"))).separator();
    }
    menu = menu.item(Item::new("delete", t!("automations.delete.button")).danger(true));
    let target = Rc::clone(entry);
    popup::open_drawn(s, menu, MORE, tx, move |s: &mut App, picked, tx| match picked {
        Some("edit") => {
            tx.instant();
            super::edit::open(s, &target);
        }
        Some("delete") => {
            tx.instant();
            super::ask_delete(s, target.key.clone(), target.server.clone(), target.row.id.clone(), target.row.name.clone());
        }
        _ => {}
    });
}
/// What the action does, in a sentence, with Copy at its end. The line keeps Copy's height when
/// there is nothing to copy.
pub(super) fn caption(desc: El, copy: Option<El>) -> El {
    row().w_full().min_h(24.0).gap(8.0).items_start().child(col().grow(1.0).shrink().min_w(0.0).child(desc)).children(copy)
}

/// The line over a script's arguments.
pub(super) fn args_label(p: &Pal, copy: El) -> El {
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(t!("automations.argsHint")).font(META).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate())
        .child(copy)
}

/// The line over what the last run printed: when it ran, and Copy.
pub(super) fn output_label(s: &App, p: &Pal, entry: &Entry, copy: El) -> El {
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(t!("automations.lastOutput")).font(META_MED).color(p.text))
        .children(entry.row.last_run_at.map(|at| text(relative_time(at, s.now_minute_ms())).font(META).color(p.muted).help(format_date(at)).help_above()))
        .child(spacer())
        .child(copy)
}

/// Where the automation runs, who created it and when it stops, a line each. A value too long
/// for its line is cut, a folder from its start so the part that names it stays.
pub(super) fn facts(s: &App, p: &Pal, entry: &Entry) -> El {
    let info = &entry.row;
    let fact = |label: &str, value: El| row().w_full().gap(6.0).center_y().child(text(label.to_owned()).font(META).color(p.faint)).child(value);
    let shown = s.tilde(&entry.server, &info.directory);
    let mut lines = col()
        .key("auto-detail-meta")
        .w_full()
        .child(fact(t!("automations.folder"), copy_path_button(s, p, &entry.key, shown, info.directory.clone())));
    // The sentence over a prompt already links the session it goes to, which is most often the
    // one that made it.
    let prompts_creator = matches!(&info.action, AutomationAction::Prompt { to: AutomationTarget::Session(to), .. } if info.session_id.as_ref() == Some(to));
    if !prompts_creator
        && let (Some(id), Some(name)) = (&info.session_id, &entry.creator)
    {
        lines = lines.child(fact(t!("automations.creator"), session_link(p, "auto-creator-link", entry.server.clone(), id, name.clone(), META_MED)));
    }
    if info.status != AutomationStatus::Done
        && let Some(at) = info.expires
    {
        lines = lines.child(fact(t!("automations.expires"), instant_with_zone(p, format_date(at), at, &info.tz, META)));
    }
    lines
}

/// Settings' card: a raised surface inside a hairline ring.
pub(super) fn card(p: &Pal) -> El {
    col().w_full().radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted)).clip_rounded(8.0)
}

/// A sunken block for what a run printed.
pub(super) fn well(p: &Pal) -> El {
    col().w_full().px(12.0).py(10.0).radius(6.0).fill(p.bg_base).box_shadow(Pal::ring_in(p.border_muted))
}

/// What failed: how the automation stands, when it last ran and what that run printed, in a box
/// `cap` tall at most.
pub(super) fn failure_words(s: &App, p: &Pal, entry: &Entry, cap: Option<f32>) -> El {
    let info = &entry.row;
    let heading = if info.status == AutomationStatus::Paused {
        status_label(info)
    } else {
        t!("automations.lastRunFailed")
    };
    let mut title_line = row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .center_y()
        .child(text(heading).font(BODY_MED).color(p.danger));
    if let Some(at) = info.last_run_at {
        title_line = title_line.child(rune::el::text_fmt(format_args!("· {}", relative_time(at, s.now_minute_ms()))).font(BODY).color(p.muted));
    }
    let mut left = col().w_full().shrink().min_h(0.0).gap(6.0).child(title_line);
    if let Some(out) = entry.last_output_body() {
        let vp = col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(12.0));
        let vp = match cap {
            Some(cap) => vp.max_h(cap),
            None => vp,
        };
        let excerpt = selectable_text(out, CODE, p.muted, Direction::Ltr);
        left = left.child(session_view::scroller::scroller("auto-failure-output").build::<App>(p, vp, excerpt));
    }
    left
}

pub(super) fn fix_button(p: &Pal, entry: &Rc<Entry>) -> El {
    let fix_entry = Rc::clone(entry);
    button(t!("automations.action.fixInSession"), ButtonVariant::Neutral)
        .control_size(ControlSize::Small)
        .on_press(move |s: &mut App, tx: &mut Tx| super::fix_in_session(s, &fix_entry, tx))
        .build(&kit(p))
        .key("auto-fix-in-session")
}

/// What the action does, in a sentence, and the kind of body it runs.
pub(super) fn action_desc(p: &Pal, entry: &Entry) -> (El, Body) {
    match &entry.row.action {
        AutomationAction::Prompt { to, .. } => {
            let desc = match to {
                AutomationTarget::Session(id) => {
                    let link = session_link(p, "auto-recipient-link", entry.server.clone(), id, unknown_session(entry.recipient.clone()), BODY_MED);
                    sentence(t!("automations.do.prompt", session = SLOT), link, p.muted)
                }
                AutomationTarget::Subagent { agent, .. } => text(t!("automations.do.subagent", agent = agent)).font(BODY).color(p.muted).wrap(),
            };
            (desc, Body::Prompt)
        }
        AutomationAction::Code { .. } => {
            let desc = sentence(t!("automations.do.code", token = SLOT), inline_token(p, "send"), p.muted);
            (desc, Body::Script)
        }
        AutomationAction::Shell { .. } => {
            let desc = text(t!("automations.do.shell")).font(BODY).color(p.muted).wrap();
            (desc, Body::Command)
        }
    }
}

fn instant_with_zone(p: &Pal, words: String, at_ms: i64, tz: &str, font: rune::TextStyle) -> El {
    let (primary, secondary) = instant_zone_tooltip(at_ms, tz);
    let el = text(words).font(font).color(p.text).help(primary).help_above();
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

fn unknown_session(title: Option<String>) -> String {
    title.unwrap_or_else(|| t!("automations.session.unknown").to_owned())
}

const SLOT: &str = "\u{1}";

fn sentence(template: String, slot: El, ink: rune::Color) -> El {
    let (before, after) = template.split_once(SLOT).unwrap_or((&template, ""));
    let words = |part: &str| (!part.is_empty()).then(|| text(part.to_owned()).font(BODY).color(ink));
    row().w_full().flex_wrap().center_y().children(words(before)).child(slot).children(words(after))
}