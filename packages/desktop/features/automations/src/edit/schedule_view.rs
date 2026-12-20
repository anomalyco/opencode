//! The schedule part of the edit dialog: how it runs, the fields for that, and what they mean.

use std::marker::PhantomData;

use opencode_i18n::date::{self, Width};
use opencode_i18n::t;
use opencode_kit::model::AutomationTrigger;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Direction, El, Tx, row, text};
use rune_kit::{ButtonVariant, ControlSize, DateTimeField, Kit, NumberField, SegmentedControl, TextInput, TimeField};

use super::super::AutomationsHost;
use super::super::format::pending_trigger_label;
use super::dialog::{LABEL, group, hint, label, problem_line, when_line};
use super::schedule::{Fields, Kind, Unit};
use super::{Form, Schedule};

/// Cron weekdays in the order the toggles show them, Monday first.
const WEEK: [usize; 7] = [1, 2, 3, 4, 5, 6, 0];
const KIND_KEYS: [&str; 4] = ["auto-edit-kind-once", "auto-edit-kind-interval", "auto-edit-kind-daily", "auto-edit-kind-cron"];
const DAY_KEYS: [&str; 7] = ["auto-edit-day-0", "auto-edit-day-1", "auto-edit-day-2", "auto-edit-day-3", "auto-edit-day-4", "auto-edit-day-5", "auto-edit-day-6"];

trait ScheduleViewOps {
    fn wire_picker(&self, picker: SegmentedControl) -> SegmentedControl;
    fn wire_once(&self, field: DateTimeField) -> DateTimeField;
    fn interval(&self, p: &Pal, k: &Kit, f: &Fields, units: &[Unit], saving: bool) -> El;
    fn daily(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El;
    fn wire_cron(&self, input: TextInput) -> TextInput;
}

const _: Option<&dyn ScheduleViewOps> = None;

impl<H: AutomationsHost + 'static> ScheduleViewOps for PhantomData<H> {
    fn wire_picker(&self, picker: SegmentedControl) -> SegmentedControl {
        picker.on_pick(|s: &mut H, i: usize, tx: &mut Tx| super::pick(s, i, tx))
    }

    fn wire_once(&self, field: DateTimeField) -> DateTimeField {
        field
            .on_edit(|s: &mut H| &mut s.automations_mut().edit_fields.once)
            .on_change(|s: &mut H, _| super::touched(s))
    }

    fn interval(&self, p: &Pal, k: &Kit, f: &Fields, units: &[Unit], saving: bool) -> El {
        interval::<H>(p, k, f, units, saving)
    }

    fn daily(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El {
        daily::<H>(p, k, f, saving)
    }

    fn wire_cron(&self, input: TextInput) -> TextInput {
        input
            .on_edit(|s: &mut H| &mut s.automations_mut().edit_fields.cron)
            .on_change(|s: &mut H, tx: &mut Tx| super::changed(s, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| super::submit(s, tx))
    }
}

pub(super) fn view<H: AutomationsHost + 'static>(p: &Pal, form: &Form, f: &Fields, now: i64, saving: bool, layer: &mut Vec<El>) -> El {
    view_inner(p, form, f, (now, saving), layer, &PhantomData::<H>)
}

#[inline(never)]
fn view_inner(p: &Pal, form: &Form, f: &Fields, (now, saving): (i64, bool), layer: &mut Vec<El>, ops: &dyn ScheduleViewOps) -> El {
    let k = &kit(p);
    let heading = label(p, t!("rune.automations.edit.schedule"));
    let (units, zone) = match &form.schedule {
        Schedule::Timer { units, zone, .. } => (*units, zone.as_str()),
        Schedule::Event { label: event } => {
            let fixed = row()
                .key("auto-edit-event")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .border(0.5, p.border)
                .fill(p.layer2)
                .child(text(&**event).font(LABEL).color(p.muted).dir(Direction::Auto).wrap().w_full());
            let note = hint(p, t!("rune.automations.edit.eventHint").to_owned());
            return group("auto-edit-schedule-group", vec![heading, fixed, note]);
        }
    };
    let kinds = [t!("rune.automations.edit.once"), t!("rune.automations.edit.interval"), t!("rune.automations.edit.daily"), t!("rune.automations.edit.cron")];
    let picker = KIND_KEYS
        .iter()
        .enumerate()
        .fold(SegmentedControl::new(&kinds, Some(f.kind.index())), |control, (i, key)| control.segment_key(i, *key))
        .label(t!("rune.automations.edit.schedule"))
        .fit()
        .aria_disabled(saving);
    let picker = ops.wire_picker(picker).build(k).key("auto-edit-kind");
    let input = match f.kind {
        // The calendar popover anchors to the field by this key, so the built field keeps it.
        Kind::Once => ops
            .wire_once(
                DateTimeField::new(&f.once)
                    .key("auto-edit-once")
                    .locale(opencode_i18n::locale().tag())
                    .hour_cycle(k.hour_cycle())
                    .large()
                    .label(t!("rune.automations.edit.once"))
                    .disabled(saving),
            )
            .build_with_picker(k, layer),
        Kind::Interval => ops.interval(p, k, f, units, saving),
        Kind::Daily => ops.daily(p, k, f, saving),
        Kind::Cron => ops
            .wire_cron(
                TextInput::new(&f.cron)
                    .large()
                    .width(None)
                    .placeholder("0 9 * * 1-5")
                    .label(t!("rune.automations.edit.cron"))
                    .spellcheck(false)
                    .selection_style(p.field_selection)
                    .disabled(saving),
            )
            .build(k)
            .key("auto-edit-cron"),
    };
    let line = match form.trigger_change(f, now) {
        Err(problem) => problem_line(p, Some(problem)),
        Ok(_) => meaning(p, f, zone, now),
    };
    group("auto-edit-schedule-group", vec![heading, picker, input]).children(line)
}

/// "Every [30] [minutes]".
fn interval<H: AutomationsHost + 'static>(p: &Pal, k: &Kit, f: &Fields, units: &[Unit], saving: bool) -> El {
    let labels: Vec<&str> = units.iter().map(|unit| unit.label()).collect();
    let count = NumberField::new(&f.every)
        .integer()
        .min(1.0)
        .stepper(true)
        .large()
        .width(Some(112.0))
        .label(t!("rune.automations.edit.interval"))
        .read_only(saving)
        .on_edit(|s: &mut H| &mut s.automations_mut().edit_fields.every)
        .on_change(|s: &mut H, _| super::touched(s))
        .build(k)
        .key("auto-edit-every");
    let unit = SegmentedControl::new(&labels, units.iter().position(|unit| *unit == f.unit))
        .label(t!("rune.automations.edit.interval"))
        .fit()
        .aria_disabled(saving)
        .on_pick(|s: &mut H, i: usize, tx: &mut Tx| super::pick_unit(s, i, tx))
        .build(k)
        .key("auto-edit-unit");
    row()
        .key("auto-edit-interval")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(t!("rune.automations.edit.every")).font(LABEL).color(p.text))
        .child(count)
        .child(unit)
}

/// A toggle for each weekday and the time on them.
fn daily<H: AutomationsHost + 'static>(p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El {
    let days = WEEK.map(|day| {
        let on = f.days[day];
        button(date::weekday_name(day as u32, Width::Short), if on { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
            .control_size(ControlSize::Small)
            .pressed(on)
            .disabled(saving)
            .on_press(move |s: &mut H, tx: &mut Tx| super::toggle_day(s, day, tx))
            .build(k)
            .key(DAY_KEYS[day])
    });
    let at = TimeField::new(&f.at)
        .hour_cycle(k.hour_cycle())
        .large()
        .label(t!("rune.automations.edit.time"))
        .disabled(saving)
        .on_edit(|s: &mut H| &mut s.automations_mut().edit_fields.at)
        .on_change(|s: &mut H, _| super::touched(s))
        .build(k)
        .key("auto-edit-at");
    row()
        .key("auto-edit-daily")
        .w_full()
        .gap(6.0)
        .center_y()
        .children(days)
        .child(text(t!("rune.automations.edit.at")).font(LABEL).color(p.text).px(4.0))
        .child(at)
}

/// What a timer means: when a one-time run is from now, or a cron's schedule in words.
fn meaning(p: &Pal, f: &Fields, zone: &str, now: i64) -> Option<El> {
    let cron = match f.kind {
        Kind::Once => return when_line(p, f.once_ms(), now),
        Kind::Interval => return None,
        Kind::Daily => f.daily_cron().ok()?,
        Kind::Cron => f.cron.text.trim().to_owned(),
    };
    let words = pending_trigger_label(&AutomationTrigger::Cron { cron: cron.clone(), tz: None });
    Some(hint(
        p,
        match cron.is_empty() || words == cron {
            true => t!("rune.automations.edit.cronHint", zone = zone),
            false => [words.as_str(), " · ", zone].concat(),
        },
    ))
}