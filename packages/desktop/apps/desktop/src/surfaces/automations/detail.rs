//! The inspector beside the list (`packages/app/src/automations/view.tsx:AutomationInspector`,
//! `opencode#67373`): 15 px title with inline status/schedule/context subtitle and Run now/Pause/Delete
//! actions, calm neutral failure card with Fix in session, stacked Action/Arguments/Last output
//! sections, and quiet footer metadata.

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTrigger};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Direction, El, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, ControlSize};
use serde_json::Value;

use crate::App;

use super::AUTOMATIONS;
use super::format::{at_trigger_instant, format_date, instant_zone_tooltip, relative_time, status_label, trigger_time_span};
use super::parts::{
    BODY, BODY_MED, CODE, META, META_MED, SHELL_CODE, TITLE, body_card, copy_path_button, field, inline_token,
    selectable_text, session_link,
};
use super::source::{self, Entry, MutatePhase, Operation};

/// The card that holds what a run does: its prompt, code or command.
pub(super) const DO_BODY: &str = "auto-do-body";

pub(super) fn inspector(s: &App, p: &Pal, entry: &Entry, context: &[String]) -> El {
    let info = &entry.row;
    let failed = info.last_outcome == Some(AutomationOutcome::Failed) && info.status != AutomationStatus::Done;
    let busy = !matches!(s.kernel.slots.get(&AUTOMATIONS).mutate, MutatePhase::Idle);
    let running = source::is_running(s, entry);

    let mut article = col()
        .key("auto-detail-article")
        .role("article")
        .w_full()
        .gap(28.0)
        .child(header(p, entry, context, failed, busy, running));

    if failed {
        article = article.child(failure_card(s, p, entry, busy));
    }

    article = article.child(action_section(p, s, entry));

    if let AutomationAction::Code { args: Some(args), .. } = &info.action {
        let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
        article = article.child(subject_section(
            "auto-section-args",
            p,
            t!("automations.args"),
            Some(text(t!("automations.argsHint")).font(BODY).color(p.muted).wrap()),
            body_card(s, p, &entry.key, "auto-do-args", &pretty, CODE, true),
        ));
    }

    if !failed
        && let Some(out) = info.last_output.as_deref().map(str::trim_end).filter(|o| !o.is_empty())
    {
        let desc = info.last_run_at.map(|at| {
            row()
                .w_full()
                .flex_wrap()
                .gap(8.0)
                .center_y()
                .child(text(relative_time(at, s.now_minute_ms())).font(BODY).color(p.muted))
                .child(text("·").font(BODY).color(p.faint))
                .child(instant_with_zone(p, format_date(at), at, &info.tz, BODY))
        });
        article = article.child(subject_section(
            "auto-section-output",
            p,
            t!("automations.lastOutput"),
            desc,
            body_card(s, p, &entry.key, "auto-last-output", out, CODE, true),
        ));
    }

    article.child(footer_meta(s, p, entry))
}

fn header(p: &Pal, entry: &Entry, context: &[String], failed: bool, busy: bool, running: bool) -> El {
    let info = &entry.row;
    let is_event = matches!(info.trigger, AutomationTrigger::Event { .. });
    let live = info.status == AutomationStatus::Active && is_event;
    let expired = info.status == AutomationStatus::Done && info.last_outcome == Some(AutomationOutcome::Expired);

    let status_el = if running {
        row()
            .gap(6.0)
            .center_y()
            .child(rune_kit::Loader::new().size(12.0).build(&kit(p)))
            .child(text(t!("automations.status.running")).font(BODY).color(p.text))
    } else if failed {
        status_pill(p.danger, true, text(t!("automations.note.failed")).font(BODY).color(p.danger))
    } else if expired && let Some(at) = info.expires {
        let template = t!("automations.endedOn", date = SLOT);
        sentence(template, instant_with_zone(p, format_date(at), at, &info.tz, BODY), p.muted)
    } else if live {
        status_pill(p.success, true, text(t!("automations.note.live")).font(BODY).color(p.success))
    } else if info.status == AutomationStatus::Paused {
        text(t!("automations.status.paused")).font(BODY).color(p.muted)
    } else {
        let ink = if info.status == AutomationStatus::Active { p.text } else { p.muted };
        text(status_label(info)).font(BODY).color(ink)
    };

    let trigger_el = if let AutomationTrigger::Event { args, .. } = &info.trigger {
        match event_filter_tooltip(args.as_ref()) {
            Some(tip) => text(entry.trigger.clone())
                .key("auto-when-trigger")
                .font(BODY)
                .color(p.text)
                .help(tip)
                .help_above()
                .dir(Direction::Auto),
            None => text(entry.trigger.clone()).key("auto-when-trigger").font(BODY).color(p.muted).dir(Direction::Auto),
        }
    } else if let Some((before, time, after)) = trigger_time_span(info, &entry.trigger) {
        let time_el = match at_trigger_instant(info) {
            Some(at_ms) => instant_with_zone(p, time, at_ms, &info.tz, BODY),
            None => time_with_zone(p, time, &info.tz, BODY),
        };
        let mut r = row().key("auto-when-trigger").center_y().shrink().min_w(0.0);
        if !before.is_empty() {
            r = r.child(text(before).font(BODY).color(p.muted));
        }
        r = r.child(time_el);
        if !after.is_empty() {
            r = r.child(text(after).font(BODY).color(p.muted));
        }
        r
    } else {
        text(entry.trigger.clone()).key("auto-when-trigger").font(BODY).color(p.muted).dir(Direction::Auto)
    };

    let mut sub = row()
        .key("auto-detail-status")
        .w_full()
        .mt(4.0)
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(status_el)
        .child(text("·").font(BODY).color(p.faint))
        .child(trigger_el);
    if !context.is_empty() {
        sub = sub
            .child(text("·").font(BODY).color(p.faint))
            .child(text(context.join(" · ")).font(BODY).color(p.muted).dir(Direction::Auto));
    }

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
            let target = entry.clone();
            actions = actions.child(
                button(t!("automations.action.runNow"), ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .disabled(busy)
                    .on_press_tx(move |s: &mut App, tx: &mut Tx| source::mutate(s, &target, Operation::Run, tx))
                    .build(&kit(p))
                    .key("auto-run-now"),
            );
        }
    }
    if info.status != AutomationStatus::Done {
        let paused = info.status == AutomationStatus::Paused;
        let label = if paused { t!("automations.action.resume") } else { t!("automations.action.pause") };
        let op = if paused { Operation::Resume } else { Operation::Pause };
        let target = entry.clone();
        actions = actions.child(
            button(label, ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| source::mutate(s, &target, op, tx))
                .build(&kit(p))
                .key("auto-pause-resume"),
        );
    }
    let (key, server, id, name) = (entry.key.clone(), entry.server.clone(), info.id.clone(), info.name.clone());
    actions = actions.child(
        button(t!("automations.delete.button"), ButtonVariant::Danger)
            .control_size(ControlSize::Small)
            .disabled(busy)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                super::ask_delete(s, key.clone(), server.clone(), id.clone(), name.clone());
            })
            .build(&kit(p))
            .key("auto-delete"),
    );

    col()
        .key("auto-detail-header")
        .w_full()
        .gap(24.0)
        .child(
            row()
                .w_full()
                .gap(24.0)
                .items_start()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .child(text(info.name.clone()).key("auto-detail-name").font(TITLE).color(p.text).truncate().dir(Direction::Auto))
                        .child(sub),
                )
                .child(actions),
        )
        .child(el().w_full().h(0.5).fill(p.border).a11y_hidden())
}

fn failure_card(s: &App, p: &Pal, entry: &Entry, busy: bool) -> El {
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
        title_line = title_line.child(text(format!("· {}", relative_time(at, s.now_minute_ms()))).font(BODY).color(p.muted));
    }
    let mut left = col().grow(1.0).shrink().min_w(0.0).gap(6.0).child(title_line);
    if let Some(out) = info.last_output.as_deref().map(str::trim_end).filter(|o| !o.is_empty()) {
        let vp = col().w_full().max_h(128.0);
        let excerpt = selectable_text(out.to_owned(), CODE, p.muted, Direction::Ltr);
        left = left.child(session_view::scroller::scroller("auto-failure-output").build::<App>(p, vp, excerpt));
    }

    let fix_entry = entry.clone();
    let mut btns = row().gap(8.0).center_y().child(
        button(t!("automations.action.fixInSession"), ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| super::fix_in_session(s, &fix_entry, tx))
            .build(&kit(p))
            .key("auto-fix-in-session"),
    );
    if info.status == AutomationStatus::Paused {
        let resume_entry = entry.clone();
        btns = btns.child(
            button(t!("automations.action.resume"), ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| source::mutate(s, &resume_entry, Operation::Resume, tx))
                .build(&kit(p))
                .key("auto-failure-resume"),
        );
    }

    row()
        .key("auto-failure-card")
        .role("alert")
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(16.0)
        .items_start()
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .child(left)
        .child(btns)
}

fn action_section(p: &Pal, s: &App, entry: &Entry) -> El {
    let (desc, body, style, ltr) = match &entry.row.action {
        AutomationAction::Prompt { prompt, to } => {
            let desc = match to {
                AutomationTarget::Session(id) => {
                    let link = session_link(p, "auto-recipient-link", entry.server.clone(), id, unknown_session(entry.recipient.clone()), BODY_MED);
                    sentence(t!("automations.do.prompt", session = SLOT), link, p.muted)
                }
                AutomationTarget::Subagent(agent) => text(t!("automations.do.subagent", agent = agent)).font(BODY).color(p.muted).wrap(),
            };
            (desc, prompt.as_str(), BODY, false)
        }
        AutomationAction::Code { code, .. } => {
            let desc = sentence(t!("automations.do.code", token = SLOT), inline_token(p, "send"), p.muted);
            (desc, code.as_str(), CODE, true)
        }
        AutomationAction::Shell { command } => {
            let desc = text(t!("automations.do.shell")).font(BODY).color(p.muted).wrap();
            (desc, command.as_str(), SHELL_CODE, true)
        }
    };
    subject_section("auto-section-action", p, t!("automations.action"), Some(desc), body_card(s, p, &entry.key, DO_BODY, body, style, ltr))
}

fn footer_meta(s: &App, p: &Pal, entry: &Entry) -> El {
    let info = &entry.row;
    let mut rows = col().key("auto-detail-meta").w_full().gap(6.0);
    if info.status == AutomationStatus::Active
        && let Some(at) = info.next_due_at
    {
        let next_val = row()
            .flex_wrap()
            .gap(4.0)
            .center_y()
            .child(text(relative_time(at, s.now_minute_ms())).font(META).color(p.muted))
            .child(text("·").font(META).color(p.faint))
            .child(instant_with_zone(p, format_date(at), at, &info.tz, META));
        rows = rows.child(field(p, t!("automations.nextRunLabel"), META, next_val));
    }
    let shown = s.tilde(&entry.server, &info.directory);
    rows = rows.child(field(
        p,
        t!("automations.folder"),
        META,
        row().child(copy_path_button(s, p, &entry.key, shown, info.directory.clone())),
    ));
    if let (Some(id), Some(name)) = (&info.session_id, &entry.creator) {
        rows = rows.child(field(
            p,
            t!("automations.creator"),
            META,
            row().child(session_link(p, "auto-creator-link", entry.server.clone(), id, name.clone(), META_MED)),
        ));
    }
    if info.status != AutomationStatus::Done
        && let Some(at) = info.expires
    {
        rows = rows.child(field(p, t!("automations.expires"), META, instant_with_zone(p, format_date(at), at, &info.tz, META)));
    }
    col()
        .w_full()
        .gap(20.0)
        .child(el().w_full().h(0.5).fill(p.border).a11y_hidden())
        .child(rows)
}

fn subject_section(key: &'static str, p: &Pal, title: &'static str, desc: Option<El>, content: El) -> El {
    col()
        .key(key)
        .w_full()
        .gap(10.0)
        .child(col().w_full().child(text(title).font(BODY_MED).color(p.text)).children(desc))
        .child(content)
}

fn status_pill(dot_color: rune::Color, show_dot: bool, label: El) -> El {
    row()
        .gap(6.0)
        .center_y()
        .children(show_dot.then(|| el().size(6.0, 6.0).radius(3.0).fill(dot_color).a11y_hidden()))
        .child(label)
}

fn time_with_zone(p: &Pal, words: String, tz: &str, font: rune::TextStyle) -> El {
    text(words).font(font).color(p.text).help(tz.to_owned()).help_above()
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
