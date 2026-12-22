//! Selected automation: controls above independently scrolling definition and run details.

#[cfg(target_arch = "wasm32")]
use std::any::Any;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTrigger};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Direction, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use super::AutomationsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::format::{at_trigger_instant, format_date, instant_zone_tooltip, relative_time};
use super::format::{status_label, trigger_time_span};
#[cfg(target_arch = "wasm32")]
use super::inspector_bridge::{
    at_trigger_instant, format_date, instant_zone_tooltip, relative_time, rule, selectable_text,
};
use super::parts::{BODY, BODY_MED, CODE, META, META_MED, TITLE, Body, Section, field, inline_token};
#[cfg(not(target_arch = "wasm32"))]
use super::parts::{copy_path_button, rule, selectable_text, session_link};
#[cfg(not(target_arch = "wasm32"))]
use super::source;
use super::source::{Entry, MutatePhase, Operation};

/// The section that holds what a run does: its prompt, code or command.
pub const DO_BODY: &str = "auto-do-body";

#[derive(Clone, Copy)]
pub(crate) enum EntryAction {
    Run,
    Pause,
    Resume,
    Edit,
    Delete,
    Fix,
}

fn run_mutate(s: &mut dyn AutomationsHost, target: &Entry, op: Operation, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    super::inspector_bridge::run_mutate(s, target, op, tx);
    #[cfg(not(target_arch = "wasm32"))]
    source::mutate(s, target, op, tx);
}

fn run_entry_action(s: &mut dyn AutomationsHost, target: &Entry, action: EntryAction, tx: &mut Tx) {
    match action {
        EntryAction::Run => run_mutate(s, target, Operation::Run, tx),
        EntryAction::Pause => run_mutate(s, target, Operation::Pause, tx),
        EntryAction::Resume => run_mutate(s, target, Operation::Resume, tx),
        EntryAction::Edit => {
            tx.instant();
            #[cfg(target_arch = "wasm32")]
            super::inspector_bridge::edit_open(s, target);
            #[cfg(not(target_arch = "wasm32"))]
            super::edit::open(s, target);
        }
        EntryAction::Delete => {
            tx.instant();
            let (key, server, id, name) = (
                target.key.clone(),
                target.server.clone(),
                target.row.id.clone(),
                target.row.name.clone(),
            );
            #[cfg(target_arch = "wasm32")]
            super::inspector_bridge::ask_delete(s, key, server, id, name);
            #[cfg(not(target_arch = "wasm32"))]
            super::ask_delete(s, key, server, id, name);
        }
        EntryAction::Fix => super::fix_in_session(s, target, tx),
    }
}

struct HeaderSpec {
    multi_project: bool,
    failed: bool,
    busy: bool,
    running: bool,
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
    fn render_section(&self, section: Section, p: &Pal, id: &str) -> El;
    fn scroll_pane(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El;
    fn scroll_failure(&self, p: &Pal, viewport: El, content: El) -> El;
    fn wire_entry_button(&self, btn: Button, target: &Rc<Entry>, action: EntryAction) -> Button;
}

const _: Option<&dyn DetailOps> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<H: AutomationsHost + 'static> DetailOps for H {
    fn session_link(&self, p: &Pal, args: SessionLinkArgs<'_>) -> El {
        session_link::<H>(p, args.key, args.server, args.id, args.title, args.font)
    }

    fn copy_path_button(&self, p: &Pal, id: &str, shown: String, full_path: String) -> El {
        copy_path_button(self, p, id, shown, full_path)
    }

    fn render_section(&self, section: Section, p: &Pal, id: &str) -> El {
        section.render(self, p, id)
    }

    fn scroll_pane(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller(key)
            .bar(session_view::scroller::Bar::ScrollView)
            .build::<H>(p, viewport, content)
    }

    fn scroll_failure(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("auto-failure-output").build::<H>(p, viewport, content)
    }

    fn wire_entry_button(&self, btn: Button, target: &Rc<Entry>, action: EntryAction) -> Button {
        let target = Rc::clone(target);
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_entry_action(s, &target, action, tx))
    }
}

#[cfg(target_arch = "wasm32")]
struct HostDetail<'a, H>(&'a dyn Any, PhantomData<fn() -> H>);

#[cfg(target_arch = "wasm32")]
impl<H: 'static> DetailOps for HostDetail<'_, H> {
    fn session_link(&self, p: &Pal, args: SessionLinkArgs<'_>) -> El {
        super::inspector_bridge::session_link(p, args.key, args.server, args.id, args.title, args.font)
    }

    fn copy_path_button(&self, p: &Pal, id: &str, shown: String, full_path: String) -> El {
        super::inspector_bridge::copy_path_button(self.0, p, id, shown, full_path)
    }

    fn render_section(&self, section: Section, p: &Pal, id: &str) -> El {
        super::inspector_bridge::render_section(section, self.0, p, id)
    }

    fn scroll_pane(&self, key: &'static str, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller(key)
            .bar(session_view::scroller::Bar::ScrollView)
            .build::<H>(p, viewport, content)
    }

    fn scroll_failure(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("auto-failure-output").build::<H>(p, viewport, content)
    }

    fn wire_entry_button(&self, btn: Button, target: &Rc<Entry>, action: EntryAction) -> Button {
        super::inspector_bridge::wire_entry_button(btn, target, action, run_entry_action)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn inspector<H: AutomationsHost + 'static>(s: &H, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    inspector_inner(s, s, p, entry, multi_project, width)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn inspector_any<H: 'static>(host: &dyn Any, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    let Some(s) = super::inspector_bridge::as_host(host) else {
        return el();
    };
    inspector_inner(s, &HostDetail(host, PhantomData::<fn() -> H>), p, entry, multi_project, width)
}

#[inline(never)]
fn inspector_inner(s: &dyn AutomationsHost, ops: &dyn DetailOps, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    let info = &entry.row;
    let failed = info.last_outcome == Some(AutomationOutcome::Failed) && info.status != AutomationStatus::Done;
    let busy = !matches!(s.automations().mutate, MutatePhase::Idle);
    #[cfg(target_arch = "wasm32")]
    let running = super::inspector_bridge::is_running(s, entry);
    #[cfg(not(target_arch = "wasm32"))]
    let running = source::is_running(s, entry);
    let mut definition = col().w_full().child(action_section(p, ops, entry));
    if let Some(body) = entry.pretty_args() {
        let args = Section {
            slot: "auto-do-args",
            glyph: &ic::CODE_SLASH,
            title: t!("automations.args"),
            description: Some(text(t!("automations.argsHint")).font(META).color(p.muted).wrap()),
            body,
            kind: Body::Arguments,
        };
        definition = definition.child(rule(p)).child(ops.render_section(args, p, &entry.key));
    }

    let output = if failed {
        Some(failure_card(s, p, entry, busy, ops))
    } else {
        entry.last_output_body().map(|out| {
            let section = Section {
                slot: "auto-last-output",
                glyph: &ic::TERMINAL,
                title: t!("automations.lastOutput"),
                description: info.last_run_at.map(|at| {
                    row().w_full().flex_wrap().gap(6.0).center_y()
                        .child(text(relative_time(at, s.now_minute_ms())).font(META).color(p.muted))
                        .child(text("·").font(META).color(p.faint))
                        .child(instant_with_zone(p, format_date(at), at, &info.tz, META))
                }),
                body: out,
                kind: Body::Output,
            };
            ops.render_section(section, p, &entry.key)
        })
    };
    let result = col().w_full()
        .children(output.map(|out| col().w_full().child(out).child(rule(p))))
        .child(details(s, ops, p, entry));
    let scroll = |key: &'static str, content: El, weight: f32| {
        let viewport = col().min_w(0.0).min_h(0.0).grow(weight).shrink().scroll_fade(rune::ScrollFade::strength(16.0));
        ops.scroll_pane(key, p, viewport, content)
    };
    let header = header(p, entry, HeaderSpec { multi_project, failed, busy, running, width }, ops);
    let article = col().key("auto-detail-article").role("article").grow(1.0).shrink().min_w(0.0).min_h(0.0);
    if width < 720.0 {
        // Keep actions reachable without pinning a multi-line header in a short stacked pane.
        let content = col().w_full().child(header).child(definition).child(rule(p)).child(result);
        return article.child(scroll("automations-detail-scroll", content, 1.0));
    }
    article.child(header).child(
        row().w_full().grow(1.0).shrink().min_h(0.0)
            .child(scroll("automations-detail-scroll", definition, if width >= 1200.0 { 1.55 } else { 1.32 }))
            .child(el().w(0.5).h_full().fill(p.border).a11y_hidden())
            .child(scroll("automations-result-scroll", result, 1.0).fill(p.bg_base.mix(p.bg_deep, 0.25))),
    )
}

#[inline(never)]
fn header(p: &Pal, entry: &Rc<Entry>, spec: HeaderSpec, ops: &dyn DetailOps) -> El {
    let HeaderSpec { multi_project, failed, busy, running, width } = spec;
    let info = &entry.row;
    let is_event = matches!(info.trigger, AutomationTrigger::Event { .. });
    let live = info.status == AutomationStatus::Active && is_event;
    let expired = info.status == AutomationStatus::Done && info.last_outcome == Some(AutomationOutcome::Expired);

    let status_el = if running {
        row()
            .gap(6.0)
            .center_y()
            .child(rune_kit::Loader::new().size(12.0).build(&kit(p)).a11y_hidden())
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
            Some(tip) => text(&entry.trigger)
                .key("auto-when-trigger")
                .font(BODY)
                .color(p.text)
                .help(tip)
                .help_above()
                .dir(Direction::Auto),
            None => text(&entry.trigger).key("auto-when-trigger").font(BODY).color(p.muted).dir(Direction::Auto),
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
        text(&entry.trigger).key("auto-when-trigger").font(BODY).color(p.muted).dir(Direction::Auto)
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
    if multi_project && !entry.project_name.trim().is_empty() {
        sub = sub
            .child(text("·").font(BODY).color(p.faint))
            .child(text(&entry.project_name).font(BODY).color(p.muted).dir(Direction::Auto));
    }

    let mut actions = row().key("auto-detail-actions").gap(8.0).center_y();
    // Event watches run only when their event arrives (`packages/app/src/automations/view.tsx`).
    if info.status == AutomationStatus::Active && !matches!(info.trigger, AutomationTrigger::Event { .. }) {
        if running {
            actions = actions.child(
                button(t!("automations.action.running"), ButtonVariant::Loading)
                    .control_size(ControlSize::Small)
                    .leading(rune_kit::Loader::new().size(14.0).build(&kit(p)).a11y_hidden())
                    .build(&kit(p))
                    .key("auto-run-now"),
            );
        } else {
            let btn = button(t!("automations.action.runNow"), ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(busy);
            actions = actions.child(ops.wire_entry_button(btn, entry, EntryAction::Run).build(&kit(p)).key("auto-run-now"));
        }
    }
    if info.status != AutomationStatus::Done {
        let paused = info.status == AutomationStatus::Paused;
        let label = if paused { t!("automations.action.resume") } else { t!("automations.action.pause") };
        let action = if paused { EntryAction::Resume } else { EntryAction::Pause };
        let btn = button(label, ButtonVariant::Neutral).control_size(ControlSize::Small).disabled(busy);
        actions = actions.child(ops.wire_entry_button(btn, entry, action).build(&kit(p)).key("auto-pause-resume"));
    }
    let edit_btn = button(t!("common.edit"), ButtonVariant::Neutral).control_size(ControlSize::Small).disabled(busy);
    actions = actions.child(ops.wire_entry_button(edit_btn, entry, EntryAction::Edit).build(&kit(p)).key("auto-edit"));
    let delete_btn = button(t!("automations.delete.button"), ButtonVariant::Danger).control_size(ControlSize::Small).disabled(busy);
    actions = actions.child(ops.wire_entry_button(delete_btn, entry, EntryAction::Delete).build(&kit(p)).key("auto-delete"));

    let heading = col()
        .min_w(0.0)
        .child(text(&entry.name).key("auto-detail-name").role("heading").level(2).font(TITLE).color(p.text).truncate().dir(Direction::Auto))
        .child(sub);
    let controls = if width < 490.0 {
        col().gap(10.0).child(heading.w_full()).child(actions.flex_wrap())
    } else {
        row().gap(12.0).center_y().child(heading.grow(1.0).shrink()).child(actions)
    };
    col()
        .key("auto-detail-header")
        .w_full()
        .child(controls.w_full().px(18.0).py(10.0).min_h(64.0))
        .child(rule(p))
}

#[inline(never)]
fn failure_card(s: &dyn AutomationsHost, p: &Pal, entry: &Rc<Entry>, busy: bool, ops: &dyn DetailOps) -> El {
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
    let mut left = col().w_full().gap(6.0).child(title_line);
    if let Some(out) = entry.last_output_body() {
        let vp = col().w_full().max_h(128.0);
        let excerpt = selectable_text(out, CODE, p.muted, Direction::Ltr);
        left = left.child(ops.scroll_failure(p, vp, excerpt));
    }

    let fix_btn = button(t!("automations.action.fixInSession"), ButtonVariant::Neutral).control_size(ControlSize::Small);
    let mut btns = row().w_full().flex_wrap().gap(8.0).center_y().child(
        ops.wire_entry_button(fix_btn, entry, EntryAction::Fix).build(&kit(p)).key("auto-fix-in-session"),
    );
    if info.status == AutomationStatus::Paused {
        let resume_btn = button(t!("automations.action.resume"), ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .disabled(busy);
        btns = btns.child(
            ops.wire_entry_button(resume_btn, entry, EntryAction::Resume)
                .build(&kit(p))
                .key("auto-failure-resume"),
        );
    }

    col()
        .key("auto-failure-card")
        .role("alert")
        .w_full()
        .px(18.0)
        .py(16.0)
        .gap(12.0)
        .child(left)
        .child(btns)
}

#[inline(never)]
fn action_section(p: &Pal, ops: &dyn DetailOps, entry: &Entry) -> El {
    let (desc, kind) = match &entry.row.action {
        AutomationAction::Prompt { to, .. } => {
            let desc = match to {
                AutomationTarget::Session(id) => {
                    let link = ops.session_link(
                        p,
                        SessionLinkArgs { key: "auto-recipient-link", server: entry.server.clone(), id, title: unknown_session(entry.recipient.clone()), font: BODY_MED },
                    );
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
    };
    #[cfg(target_arch = "wasm32")]
    let glyph = super::inspector_bridge::action_icon(&entry.row.action);
    #[cfg(not(target_arch = "wasm32"))]
    let glyph = super::list::action_icon(&entry.row.action);
    #[cfg(target_arch = "wasm32")]
    let body = super::inspector_bridge::entry_action_body(entry);
    #[cfg(not(target_arch = "wasm32"))]
    let body = entry.action_body();
    ops.render_section(
        Section {
            slot: DO_BODY,
            glyph,
            title: t!("automations.action"),
            description: Some(desc),
            body,
            kind,
        },
        p,
        &entry.key,
    )
}

#[inline(never)]
fn details(s: &dyn AutomationsHost, ops: &dyn DetailOps, p: &Pal, entry: &Entry) -> El {
    let info = &entry.row;
    let mut rows = col().key("auto-detail-meta").w_full().padding(18.0).gap(12.0)
        .child(text(t!("plugin.browser.review.details")).font(BODY_MED).color(p.text));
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
        rows = rows.child(field(p, t!("automations.nextRunLabel"), next_val));
    }
    let shown = s.tilde(&entry.server, &info.directory);
    rows = rows.child(field(
        p,
        t!("automations.folder"),
        row().child(ops.copy_path_button(p, &entry.key, shown, info.directory.clone())),
    ));
    if let (Some(id), Some(name)) = (&info.session_id, &entry.creator) {
        rows = rows.child(field(
            p,
            t!("automations.creator"),
            row().child(ops.session_link(
                p,
                SessionLinkArgs { key: "auto-creator-link", server: entry.server.clone(), id, title: name.clone(), font: META_MED },
            )),
        ));
    }
    if info.status != AutomationStatus::Done
        && let Some(at) = info.expires
    {
        rows = rows.child(field(p, t!("automations.expires"), instant_with_zone(p, format_date(at), at, &info.tz, META)));
    }
    rows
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
