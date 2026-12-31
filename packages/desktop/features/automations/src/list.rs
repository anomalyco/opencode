//! Headerless, rule-free grouped automation list with Whisper run-sequence strips.

pub(super) mod strip;

use std::any::TypeId;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTrigger};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::BODY;
use rune::{Align, Color, Direction, El, Icon, Spring, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt as _;

use super::format::{relative_time, status_label};
use super::parts::{SUB, SUB_TNUM};
use super::source::{self, Entry, MutatePhase, Operation, RowGroup};
use super::{AutomationsHost, RunTick};

const OUTER_PX: f32 = 10.0;
const ROW_PX: f32 = 10.0;
const ACTIONS_W: f32 = 44.0;

const GROUP_LABEL: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).tracking(-0.04);
const GROUP_COUNT: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).features("\"tnum\"");
const ROW_NAME: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const ROW_NAME_SEL: TextStyle = TextStyle::new(13.0, 520.0).lh(16.0).tracking(-0.04);
const ROW_SUB_NARROW: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0).tracking(-0.02);

static ICON_PLAY: Icon = Icon {
    name: "auto-play",
    view: 16.0,
    body: r#"<path d="M5.25 3.75L12.25 8L5.25 12.25V3.75Z" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static ICON_PAUSE: Icon = Icon {
    name: "auto-pause",
    view: 16.0,
    body: r#"<path d="M5.75 3.75V12.25M10.25 3.75V12.25" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/>"#,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FoldGroup {
    Paused,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Pause,
    Resume,
    Delete,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum WidthBucket {
    Narrow,
    Compact,
    Regular,
    Wide,
}

impl WidthBucket {
    fn from_width(w: f32) -> Self {
        if w < 520.0 {
            Self::Narrow
        } else if w < 580.0 {
            Self::Compact
        } else if w < 920.0 {
            Self::Regular
        } else {
            Self::Wide
        }
    }

    fn strip_slots(self) -> usize {
        match self {
            Self::Narrow => strip::NARROW_STRIP_LEN,
            Self::Compact => strip::COMPACT_STRIP_LEN,
            Self::Regular | Self::Wide => strip::ROW_STRIP_LEN,
        }
    }

    fn time_width(self) -> f32 {
        match self {
            Self::Narrow => 94.0,
            Self::Compact => 96.0,
            Self::Regular => 98.0,
            Self::Wide => 102.0,
        }
    }

    fn gap(self) -> f32 {
        match self {
            Self::Narrow => 8.0,
            Self::Compact => 10.0,
            Self::Regular => 12.0,
            Self::Wide => 16.0,
        }
    }

    fn inline_trigger(self) -> bool {
        !matches!(self, Self::Narrow)
    }
}

fn select_entry(s: &mut dyn AutomationsHost, target_key: &str, selected: bool, tx: &mut Tx) {
    tx.instant();
    let st = s.automations_mut();
    if !selected {
        tx.scroll_to_instant("automations-detail-scroll", 0.0, 0.0);
        st.selected_run = None;
    }
    st.selected = Some(target_key.to_owned());
    st.pending_reveal = None;
}

fn select_run(s: &mut dyn AutomationsHost, target_key: &str, idx: usize, tx: &mut Tx) {
    tx.instant();
    let st = s.automations_mut();
    if st.selected.as_deref() != Some(target_key) {
        tx.scroll_to_instant("automations-detail-scroll", 0.0, 0.0);
        st.selected = Some(target_key.to_owned());
    }
    st.selected_run = Some(idx);
    st.pending_reveal = None;
}

fn run_row_action(s: &mut dyn AutomationsHost, entry: &Entry, action: RowAction, tx: &mut Tx) {
    match action {
        RowAction::Pause => source::mutate(s, entry, Operation::Pause, tx),
        RowAction::Resume => source::mutate(s, entry, Operation::Resume, tx),
        RowAction::Delete => {
            tx.instant();
            super::ask_delete(
                s,
                entry.key.clone(),
                entry.server.clone(),
                entry.row.id.clone(),
                entry.row.name.clone(),
            );
        }
    }
}

trait ListOps {
    fn host_type_id(&self) -> TypeId;
    fn group_toggle(&self, p: &Pal, group: FoldGroup, open: bool, count: usize) -> El;
    fn wire_row(&self, row: El, target_key: String, selected: bool) -> El;
    fn wire_bar(&self, bar: El, target_key: String, idx: usize) -> El;
    fn wire_action(&self, btn: El, entry: &Rc<Entry>, action: RowAction) -> El;
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El;
}

const _: Option<&dyn ListOps> = None;

impl<H: AutomationsHost + 'static> ListOps for H {
    fn host_type_id(&self) -> TypeId {
        TypeId::of::<H>()
    }

    fn group_toggle(&self, p: &Pal, group: FoldGroup, open: bool, count: usize) -> El {
        group_toggle::<H>(p, group, open, count)
    }

    fn wire_row(&self, row: El, target_key: String, selected: bool) -> El {
        row.on_press(move |s: &mut H, tx: &mut Tx| select_entry(s, &target_key, selected, tx))
    }

    fn wire_bar(&self, bar: El, target_key: String, idx: usize) -> El {
        bar.on_press(move |s: &mut H, tx: &mut Tx| select_run(s, &target_key, idx, tx))
    }

    fn wire_action(&self, btn: El, entry: &Rc<Entry>, action: RowAction) -> El {
        let entry = Rc::clone(entry);
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_row_action(s, &entry, action, tx))
    }

    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("automations-list-scroll")
            .bar(session_view::scroller::Bar::ScrollView)
            .build::<H>(p, viewport, content)
    }
}

pub(super) fn pane<H: AutomationsHost + 'static>(
    s: &H,
    p: &Pal,
    viewport: El,
    filtered: &[&Rc<Entry>],
    selected: Option<&Rc<Entry>>,
    list_width: f32,
    multi_server: bool,
) -> El {
    pane_inner(s, s, p, viewport, filtered, selected, list_width, multi_server)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn pane_inner(
    s: &dyn AutomationsHost,
    ops: &dyn ListOps,
    p: &Pal,
    viewport: El,
    filtered: &[&Rc<Entry>],
    selected: Option<&Rc<Entry>>,
    list_width: f32,
    multi_server: bool,
) -> El {
    let st = s.automations();
    let has_query = !st.query.text.trim().is_empty();
    let busy = !matches!(st.mutate, MutatePhase::Idle);
    let now_ms = s.now_minute_ms();
    let bucket = WidthBucket::from_width(list_width);

    let mut env_hasher = DefaultHasher::new();
    (
        ops.host_type_id(),
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        opencode_i18n::I18N.locale(),
        opencode_i18n::I18N.locale_revision(),
        opencode_i18n::direction() as u8,
    )
        .hash(&mut env_hasher);
    (now_ms, bucket, busy, multi_server).hash(&mut env_hasher);

    let mut content = col()
        .key("automations-list")
        .role("list")
        .label_static(t!("automations.title"))
        .focus_group()
        .w_full()
        .px(OUTER_PX)
        .py(10.0)
        .gap(12.0);

    if filtered.is_empty() {
        content = content.child(
            row()
                .w_full()
                .px(16.0)
                .py(32.0)
                .justify_center()
                .child(text(t!("automations.empty.filtered")).font(BODY).color(p.faint).wrap()),
        );
        return ops.scroll(p, viewport, content);
    }

    let mut grouped: [Vec<(&Rc<Entry>, bool)>; 5] = Default::default();
    for &entry in filtered {
        let running = source::is_running(s, entry);
        let group = RowGroup::of(entry.row.status, entry.row.last_outcome, running);
        grouped[group as usize].push((entry, running));
    }

    for group in RowGroup::ALL {
        let rows = &grouped[group as usize];
        if rows.is_empty() {
            continue;
        }
        let (group_key, heading_key, label, fold) = match group {
            RowGroup::Failed => ("auto-group-failed", "auto-group-failed-heading", t!("automations.note.failed"), None),
            RowGroup::Running => ("auto-group-running", "auto-group-running-heading", t!("automations.status.running"), None),
            RowGroup::Active => ("auto-group-active", "auto-group-active-heading", t!("automations.status.active"), None),
            RowGroup::Paused => ("auto-group-paused", "", t!("automations.status.paused"), Some(FoldGroup::Paused)),
            RowGroup::Done => ("auto-group-done", "", t!("automations.status.done"), Some(FoldGroup::Done)),
        };
        let (head, open) = match fold {
            None => (group_heading(p, heading_key, label, rows.len()), true),
            Some(FoldGroup::Paused) => {
                let open = st.show_paused || has_query;
                (ops.group_toggle(p, FoldGroup::Paused, open, rows.len()), open)
            }
            Some(FoldGroup::Done) => {
                let open = st.show_done || has_query;
                (ops.group_toggle(p, FoldGroup::Done, open, rows.len()), open)
            }
        };
        let mut section = col().key(group_key).w_full().gap(1.0).child(head);
        if open {
            for &(entry, running) in rows {
                let is_selected = selected.is_some_and(|cur| cur.key == entry.key);
                let mut fallback = None;
                let runs = strip::effective_runs(st, entry, &mut fallback);
                let active_run = is_selected
                    .then(|| strip::active_run_index(st.selected_run, runs.len()))
                    .flatten();
                let server_label = multi_server
                    .then(|| s.server_label(&entry.server))
                    .filter(|lbl| !lbl.trim().is_empty());
                let spec = RowSpec {
                    entry,
                    runs,
                    active_run,
                    running,
                    selected: is_selected,
                    busy,
                    now_ms,
                    bucket,
                    server_label: server_label.as_deref(),
                };
                let version = row_memo_version(&env_hasher, &spec);
                let build = || list_row(p, &spec, ops);
                let row_el = if multi_server {
                    with_prefixed_key("auto-row-", &entry.key, |memo_key| rune::memo(memo_key, version, build))
                } else {
                    rune::memo(&entry.row_key, version, build)
                };
                section = section.child(row_el);
            }
        }
        content = content.child(section);
    }

    ops.scroll(p, viewport, content)
}

/// Quiet section heading ink: `p.faint` in dark and forced-contrast themes, darkened toward
/// `p.muted` in light mode when it falls below WCAG AA (4.5:1) on `bg_base`.
fn heading_ink(p: &Pal) -> Color {
    if p.dark || p.forced {
        return p.faint;
    }
    let target = (p.bg_base.luminance() + 0.05) / 4.55 - 0.05;
    let l_faint = p.faint.luminance();
    let l_muted = p.muted.luminance();
    if l_faint <= target || l_muted >= l_faint {
        return p.faint;
    }
    let mix = ((l_faint - target) / (l_faint - l_muted)).clamp(0.0, 1.0);
    Color {
        r: p.faint.r + (p.muted.r - p.faint.r) * mix,
        g: p.faint.g + (p.muted.g - p.faint.g) * mix,
        b: p.faint.b + (p.muted.b - p.faint.b) * mix,
        a: p.faint.a,
    }
}

fn group_heading(p: &Pal, key: &'static str, label: &str, count: usize) -> El {
    let count_text = opencode_i18n::integer(count as i64);
    let full_label = [label, ", ", count_text.as_str()].concat();
    let ink = heading_ink(p);
    row()
        .key(key)
        .w_full()
        .h(24.0)
        .px(ROW_PX)
        .gap(6.0)
        .center_y()
        .role("heading")
        .level(2)
        .label(full_label.clone())
        // Expose one single-line text run for UIA Document TextPattern without splitting the two
        // styled labels across lines (avoid `opacity(0.0)`, which drops the node from a11y).
        .child(
            el().absolute(0.0, 0.0)
                .w(1.0)
                .h(1.0)
                .clip_soft(0.0)
                .child(text(full_label).color(Color::TRANSPARENT).nowrap()),
        )
        .child(text(label.to_owned()).font(GROUP_LABEL).color(ink).nowrap().dir(Direction::Auto).a11y_hidden())
        .child(text(count_text).font(GROUP_COUNT).color(ink).nowrap().a11y_hidden())
}

fn group_toggle<H: AutomationsHost + 'static>(p: &Pal, group: FoldGroup, open: bool, count: usize) -> El {
    let (key, label) = match group {
        FoldGroup::Paused => ("auto-group-paused-toggle", t!("automations.status.paused")),
        FoldGroup::Done => ("auto-group-done-toggle", t!("automations.status.done")),
    };
    let count_text = opencode_i18n::integer(count as i64);
    let ink = heading_ink(p);
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
        .color(p.icon_muted)
        .group_color(p.icon)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 })
        .motion(Spring::NONE)
        .mirror_in_rtl()
        .a11y_hidden();
    row()
        .key(key)
        .role("button")
        .label([label, ", ", count_text.as_str()].concat())
        .expanded(open)
        .w_full()
        .h(24.0)
        .px(ROW_PX)
        .gap(6.0)
        .radius(6.0)
        .center_y()
        .hover(p.hover)
        .focus_inset(p)
        .hover_group()
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            let st = s.automations_mut();
            match group {
                FoldGroup::Paused => st.show_paused = !st.show_paused,
                FoldGroup::Done => st.show_done = !st.show_done,
            }
        })
        .child(triangle)
        .child(text(label).font(GROUP_LABEL).color(ink).group_color(p.text).nowrap().dir(Direction::Auto).a11y_hidden())
        .child(text(count_text).font(GROUP_COUNT).color(ink).nowrap().a11y_hidden())
}

struct RowSpec<'a> {
    entry: &'a Rc<Entry>,
    runs: &'a [RunTick],
    active_run: Option<usize>,
    running: bool,
    selected: bool,
    busy: bool,
    now_ms: i64,
    bucket: WidthBucket,
    server_label: Option<&'a str>,
}

fn row_memo_version(env: &DefaultHasher, spec: &RowSpec<'_>) -> u64 {
    let info = &spec.entry.row;
    let is_event = matches!(info.trigger, AutomationTrigger::Event { .. });
    let mut h = env.clone();
    (
        spec.entry.key.as_str(),
        &*spec.entry.name,
        info.name.as_str(),
        &*spec.entry.trigger,
        info.status,
        info.last_outcome,
        info.last_run_at,
        info.next_due_at,
        is_event,
    )
        .hash(&mut h);
    (spec.running, spec.selected, spec.active_run, spec.server_label, spec.runs.len()).hash(&mut h);
    for tick in spec.runs {
        (tick.at_ms, tick.outcome, tick.quiet).hash(&mut h);
    }
    h.finish()
}

/// Returns `(slot_el, optional_a11y_note)`. Healthy rows keep a whisper-quiet neutral dot.
fn status_slot(p: &Pal, info: &AutomationInfo, running: bool) -> (El, Option<&'static str>) {
    let slot = el().size(14.0, 14.0).center();
    if running {
        let spinner = opencode_ui::widgets::loader().size(12.0).build(&kit(p));
        return (slot.child(spinner), Some(t!("automations.status.running")));
    }
    let dot = |size: f32, fill: Color| el().size(size, size).radius(size * 0.5).fill(fill);
    if info.status != AutomationStatus::Done && info.last_outcome == Some(AutomationOutcome::Failed) {
        let tip = if info.status == AutomationStatus::Paused {
            status_label(info)
        } else {
            t!("automations.note.failed")
        };
        return (slot.child(dot(6.0, p.danger)).help(tip).help_above(), Some(tip));
    }
    if info.status == AutomationStatus::Active {
        match info.last_outcome {
            Some(AutomationOutcome::Late) => {
                let tip = t!("rune.automations.outcome.late");
                return (slot.child(dot(6.0, p.warning)).help(tip).help_above(), Some(tip));
            }
            Some(AutomationOutcome::Disabled) => {
                let tip = t!("rune.automations.outcome.disabled");
                return (slot.child(dot(6.0, p.warning)).help(tip).help_above(), Some(tip));
            }
            Some(AutomationOutcome::Skipped) => {
                let tip = t!("rune.automations.outcome.skipped");
                return (slot.child(dot(5.0, p.icon_faint)).help(tip).help_above(), Some(tip));
            }
            Some(AutomationOutcome::Fired | AutomationOutcome::Failed | AutomationOutcome::Expired)
            | None => {}
        }
    }
    let idle_mix = if p.dark { 0.55 } else { 0.42 };
    (slot.child(dot(4.0, p.icon_faint.mix(p.bg_base, idle_mix))), None)
}

fn smart_time(p: &Pal, info: &AutomationInfo, running: bool, now_ms: i64) -> (String, Color) {
    if running {
        return (t!("automations.status.running").to_owned(), p.text);
    }
    if info.status != AutomationStatus::Done && info.last_outcome == Some(AutomationOutcome::Failed) {
        if info.status == AutomationStatus::Paused {
            return (t!("automations.status.paused").to_owned(), p.danger);
        }
        let label = info
            .last_run_at
            .map(|at| relative_time(at, now_ms))
            .unwrap_or_else(|| t!("automations.note.failed").to_owned());
        return (label, p.danger);
    }
    match info.status {
        AutomationStatus::Active => {
            if let Some(at) = info.next_due_at {
                (relative_time(at, now_ms), p.faint)
            } else if matches!(info.trigger, AutomationTrigger::Event { .. }) {
                (t!("automations.note.live").to_owned(), p.faint)
            } else {
                (t!("automations.status.active").to_owned(), p.faint)
            }
        }
        AutomationStatus::Paused => (t!("automations.status.paused").to_owned(), p.faint),
        AutomationStatus::Done => (
            info.last_run_at
                .map(|at| relative_time(at, now_ms))
                .unwrap_or_else(|| t!("automations.note.ended").to_owned()),
            p.faint,
        ),
    }
}

fn quick_actions(p: &Pal, spec: &RowSpec<'_>, ops: &dyn ListOps) -> El {
    let info = &spec.entry.row;
    let mut slot = row().w(ACTIONS_W).justify_end().center_y();

    let mk = |glyph: &'static Icon, tip: &'static str, danger: bool, action: RowAction| -> El {
        let hover_bg = if danger { p.danger.alpha(0.16) } else { p.hover };
        let ink = if spec.busy { p.icon_faint } else { p.icon_muted };
        let btn = el()
            .role("button")
            .label(tip)
            .help(tip)
            .help_above()
            .tab_index(-1)
            .size(22.0, 22.0)
            .radius(4.0)
            .center()
            .focus_inset(p)
            .disabled(spec.busy)
            .child(icon(glyph, 12.5).color(ink).a11y_hidden());
        if spec.busy {
            btn.opacity(0.45)
        } else {
            ops.wire_action(btn.hover(hover_bg), spec.entry, action)
        }
    };

    if info.status != AutomationStatus::Done {
        if info.status == AutomationStatus::Paused {
            slot = slot.child(mk(&ICON_PLAY, t!("automations.action.resume"), false, RowAction::Resume));
        } else {
            slot = slot.child(mk(&ICON_PAUSE, t!("automations.action.pause"), false, RowAction::Pause));
        }
    }
    slot = slot.child(mk(&ic::OUTLINE_TRASH, t!("automations.delete.button"), true, RowAction::Delete));

    if spec.selected {
        slot
    } else {
        slot.group_opacity(0.0, 1.0)
    }
}

#[inline(never)]
fn list_row(p: &Pal, spec: &RowSpec<'_>, ops: &dyn ListOps) -> El {
    let entry = spec.entry;
    let info = &entry.row;
    let (dot_el, note) = status_slot(p, info, spec.running);
    let (time_text, time_ink) = smart_time(p, info, spec.running, spec.now_ms);
    let name_font = if spec.selected { ROW_NAME_SEL } else { ROW_NAME };
    let name_ink = if info.status == AutomationStatus::Done { p.muted } else { p.text };

    let mut label = info.name.clone();
    if let Some(note) = note {
        label.push_str(", ");
        label.push_str(note);
    }
    if let Some(srv) = spec.server_label {
        label.push_str(", ");
        label.push_str(srv);
    }

    let name_text = text(&entry.name)
        .font(name_font)
        .color(name_ink)
        .w_full()
        .truncate()
        .dir(Direction::Auto);

    let strip_el = strip::row_strip(
        p,
        spec.runs,
        spec.bucket.strip_slots(),
        spec.active_run,
        |bar, idx| ops.wire_bar(bar, entry.key.clone(), idx),
    );

    let time_el = row()
        .w(spec.bucket.time_width())
        .min_w(0.0)
        .justify_end()
        .center_y()
        .a11y_hidden()
        .child(text(time_text).font(SUB_TNUM).color(time_ink).align(Align::End).nowrap().truncate());

    // Omit `.key(...)`: `rune::memo` assigns the memo id (`entry.row_key` on one server, or
    // `auto-row-{entry.key}` across multiple servers) as the root element's key.
    let mut item = row()
        .role("button")
        .label(label)
        .focus_selected(spec.selected)
        .w_full()
        .px(ROW_PX)
        .gap(spec.bucket.gap())
        .radius(6.0)
        .center_y()
        .focus_inset(p)
        .hover_group()
        .fill(if spec.selected { p.pressed } else { Color::TRANSPARENT })
        .hover(if spec.selected { Color::TRANSPARENT } else { p.hover });
    if !entry.trigger.is_empty() {
        item = item.description(&*entry.trigger);
    }

    if spec.bucket.inline_trigger() {
        let name_cell = row()
            .w(0.0)
            .grow(1.25)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .a11y_hidden()
            .child(dot_el)
            .child(col().grow(1.0).shrink().min_w(0.0).child(name_text));
        let trigger_cell = row()
            .w(0.0)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .center_y()
            .a11y_hidden()
            .child(text(&entry.trigger).font(SUB).color(p.muted).w_full().truncate().dir(Direction::Auto));
        item = item.h(33.0).child(name_cell).child(trigger_cell);
    } else {
        let stacked = row()
            .w(0.0)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .a11y_hidden()
            .child(dot_el)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(name_text)
                    .child(text(&entry.trigger).font(ROW_SUB_NARROW).color(p.muted).w_full().truncate().dir(Direction::Auto)),
            );
        item = item.py(7.0).child(stacked);
    }

    ops.wire_row(item, entry.key.clone(), spec.selected)
        .child(strip_el)
        .child(time_el)
        .child(quick_actions(p, spec, ops))
}
