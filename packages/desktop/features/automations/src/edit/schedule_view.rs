//! The schedule part of the edit dialog: how it runs, the fields for that, and what they mean.

use std::marker::PhantomData;

use opencode_i18n::date::{self, Width};
use opencode_i18n::t;
use opencode_kit::model::AutomationTrigger;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Direction, El, Tx, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, DateTimeField, DateTimeFieldState, Kit, NumberField,
    SegmentedControl, TextInput, TimeField, TimeFieldState,
};

#[cfg(not(target_arch = "wasm32"))]
use super::super::format::pending_trigger_label;
use super::super::{AutomationsHost, State};
use super::dialog::{LABEL, group, hint, label, problem_line, when_line};
use super::schedule::{Fields, Kind, Unit};
#[cfg(target_arch = "wasm32")]
use super::split_bridge::pending_trigger_label;
use super::{Form, Schedule};

/// Cron weekdays in the order the toggles show them, Monday first.
const WEEK: [usize; 7] = [1, 2, 3, 4, 5, 6, 0];
const KIND_KEYS: [&str; 4] = ["auto-edit-kind-once", "auto-edit-kind-interval", "auto-edit-kind-daily", "auto-edit-kind-cron"];
const DAY_KEYS: [&str; 7] = ["auto-edit-day-0", "auto-edit-day-1", "auto-edit-day-2", "auto-edit-day-3", "auto-edit-day-4", "auto-edit-day-5", "auto-edit-day-6"];

/// Which [`DateTimeFieldState`] slot on [`Fields`] a built [`DateTimeField`] edits.
#[derive(Clone, Copy)]
pub(super) enum DateTimeSlot {
    Once,
    Ends,
}

/// Plain-data descriptor shared by the `Once` and `Ends` date-time picker call sites.
#[derive(Clone, Copy)]
pub(super) struct DateTimeFieldSpec {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) saving: bool,
    pub(super) slot: DateTimeSlot,
}

/// `automations_edit`-supplied field and dirty-notification pointers passed into `automations_once`
/// so the picker chunk never links `Fields::default` or `edit::step`.
#[derive(Clone, Copy)]
pub(super) struct EditPickerAccess {
    pub(super) fields: fn(&mut State) -> &mut Fields,
    pub(super) touched: fn(&mut dyn AutomationsHost),
}

/// Host state and callback adapter passed into [`build_date_time_field`] and [`build_time_field`].
pub(super) struct PickerBind<H: 'static> {
    pub(super) state: fn(&mut H) -> &mut State,
    pub(super) access: EditPickerAccess,
    pub(super) with_host: fn(&mut H, fn(&mut dyn AutomationsHost)),
}

#[inline]
pub(super) fn edit_picker_access() -> EditPickerAccess {
    EditPickerAccess { fields: super::fields_mut_in, touched: super::touched }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn native_bind<H: AutomationsHost + 'static>() -> PickerBind<H> {
    PickerBind {
        state: AutomationsHost::automations_mut,
        access: edit_picker_access(),
        with_host: |s, f| f(s),
    }
}

fn once_spec(saving: bool) -> DateTimeFieldSpec {
    DateTimeFieldSpec {
        key: "auto-edit-once",
        label: t!("rune.automations.edit.once"),
        saving,
        slot: DateTimeSlot::Once,
    }
}

/// Builds a [`DateTimeField`] with its calendar popover (shared by `Once` and `Ends`; called
/// directly on native and exclusively through `split_bridge::install_picker_for` on `wasm32`).
#[inline(never)]
pub(super) fn build_date_time_field<H: 'static>(
    k: &Kit,
    state: &DateTimeFieldState,
    spec: DateTimeFieldSpec,
    bind: PickerBind<H>,
    layer: &mut Vec<El>,
) -> El {
    let get_state = bind.state;
    let get_fields = bind.access.fields;
    let on_touched = bind.access.touched;
    let with_host = bind.with_host;
    let field = DateTimeField::new(state)
        .key(spec.key)
        .locale(opencode_i18n::locale().tag())
        .hour_cycle(k.hour_cycle())
        .large()
        .label(spec.label)
        .disabled(spec.saving);
    let field = match spec.slot {
        DateTimeSlot::Once => field.on_edit(move |s: &mut H| &mut get_fields(get_state(s)).once),
        DateTimeSlot::Ends => field.on_edit(move |s: &mut H| &mut get_fields(get_state(s)).ends),
    };
    field
        .on_change(move |s: &mut H, _| with_host(s, on_touched))
        .build_with_picker(k, layer)
}

/// Builds the `Daily` [`TimeField`] (called directly on native and exclusively through
/// `split_bridge::install_picker_for` on `wasm32` so shared segmented-field chrome stays isolated).
#[inline(never)]
pub(super) fn build_time_field<H: 'static>(
    k: &Kit,
    state: &TimeFieldState,
    saving: bool,
    bind: PickerBind<H>,
) -> El {
    let get_state = bind.state;
    let get_fields = bind.access.fields;
    let on_touched = bind.access.touched;
    let with_host = bind.with_host;
    TimeField::new(state)
        .hour_cycle(k.hour_cycle())
        .large()
        .label(t!("rune.automations.edit.time"))
        .disabled(saving)
        .on_edit(move |s: &mut H| &mut get_fields(get_state(s)).at)
        .on_change(move |s: &mut H, _| with_host(s, on_touched))
        .build(k)
        .key("auto-edit-at")
}

trait ScheduleViewOps {
    fn wire_picker(&self, picker: SegmentedControl) -> SegmentedControl;
    fn once_field(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool, layer: &mut Vec<El>) -> El;
    fn wire_every(&self, field: NumberField) -> NumberField;
    fn wire_unit(&self, picker: SegmentedControl) -> SegmentedControl;
    fn wire_day(&self, btn: Button, day: usize) -> Button;
    fn at_field(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El;
    fn wire_cron(&self, input: TextInput) -> TextInput;
}

const _: Option<&dyn ScheduleViewOps> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<H: AutomationsHost + 'static> ScheduleViewOps for PhantomData<H> {
    fn wire_picker(&self, picker: SegmentedControl) -> SegmentedControl {
        picker.on_pick(|s: &mut H, i: usize, tx: &mut Tx| super::pick(s, i, tx))
    }

    fn once_field(&self, _p: &Pal, k: &Kit, f: &Fields, saving: bool, layer: &mut Vec<El>) -> El {
        build_date_time_field::<H>(k, &f.once, once_spec(saving), native_bind::<H>(), layer)
    }

    fn wire_every(&self, field: NumberField) -> NumberField {
        field
            .on_edit(|s: &mut H| &mut super::fields_mut_in(s.automations_mut()).every)
            .on_change(|s: &mut H, _| super::touched(s))
    }

    fn wire_unit(&self, picker: SegmentedControl) -> SegmentedControl {
        picker.on_pick(|s: &mut H, i: usize, tx: &mut Tx| super::pick_unit(s, i, tx))
    }

    fn wire_day(&self, btn: Button, day: usize) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| super::toggle_day(s, day, tx))
    }

    fn at_field(&self, _p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El {
        build_time_field::<H>(k, &f.at, saving, native_bind::<H>())
    }

    fn wire_cron(&self, input: TextInput) -> TextInput {
        input
            .on_edit(|s: &mut H| &mut super::fields_mut_in(s.automations_mut()).cron)
            .on_change(|s: &mut H, tx: &mut Tx| super::changed(s, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| super::submit(s, tx))
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ScheduleViewOps for PhantomData<H> {
    fn wire_picker(&self, picker: SegmentedControl) -> SegmentedControl {
        picker.on_pick(|s: &mut H, i: usize, tx: &mut Tx| {
            super::split_bridge::with_host_mut(s, |h| super::pick(h, i, tx));
        })
    }

    fn once_field(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool, layer: &mut Vec<El>) -> El {
        super::split_bridge::date_time_field::<H>(p, k, &f.once, once_spec(saving), edit_picker_access(), layer)
    }

    fn wire_every(&self, field: NumberField) -> NumberField {
        field
            .on_edit_opt(|s: &mut H| {
                Some(&mut super::fields_mut_in(super::split_bridge::state_mut(s)?).every)
            })
            .on_change(|s: &mut H, _| super::split_bridge::with_host_mut(s, super::touched))
    }

    fn wire_unit(&self, picker: SegmentedControl) -> SegmentedControl {
        picker.on_pick(|s: &mut H, i: usize, tx: &mut Tx| {
            super::split_bridge::with_host_mut(s, |h| super::pick_unit(h, i, tx));
        })
    }

    fn wire_day(&self, btn: Button, day: usize) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            super::split_bridge::with_host_mut(s, |h| super::toggle_day(h, day, tx));
        })
    }

    fn at_field(&self, p: &Pal, k: &Kit, f: &Fields, saving: bool) -> El {
        super::split_bridge::time_field::<H>(p, k, &f.at, saving, edit_picker_access())
    }

    fn wire_cron(&self, input: TextInput) -> TextInput {
        input
            .on_edit_opt(|s: &mut H| {
                Some(&mut super::fields_mut_in(super::split_bridge::state_mut(s)?).cron)
            })
            .on_change(|s: &mut H, tx: &mut Tx| {
                super::split_bridge::with_host_mut(s, |h| super::changed(h, tx));
            })
            .on_submit(|s: &mut H, tx: &mut Tx| {
                super::split_bridge::with_host_mut(s, |h| super::submit(h, tx));
            })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn view<H: AutomationsHost + 'static>(p: &Pal, form: &Form, f: &Fields, now: i64, saving: bool, layer: &mut Vec<El>) -> El {
    view_inner(p, form, f, (now, saving), layer, &PhantomData::<H>)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn view_any<H: 'static>(p: &Pal, form: &Form, f: &Fields, now: i64, saving: bool, layer: &mut Vec<El>) -> El {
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
        // The calendar popover anchors to the field by `"auto-edit-once"`, kept once loaded.
        Kind::Once => ops.once_field(p, k, f, saving, layer),
        Kind::Interval => interval(p, k, f, units, saving, ops),
        Kind::Daily => daily(p, k, f, saving, ops),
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
#[inline(never)]
fn interval(p: &Pal, k: &Kit, f: &Fields, units: &[Unit], saving: bool, ops: &dyn ScheduleViewOps) -> El {
    let labels: Vec<&str> = units.iter().map(|unit| unit.label()).collect();
    let count = ops
        .wire_every(
            NumberField::new(&f.every)
                .integer()
                .min(1.0)
                .stepper(true)
                .large()
                .width(Some(112.0))
                .label(t!("rune.automations.edit.interval"))
                .read_only(saving),
        )
        .build(k)
        .key("auto-edit-every");
    let unit = ops
        .wire_unit(
            SegmentedControl::new(&labels, units.iter().position(|unit| *unit == f.unit))
                .label(t!("rune.automations.edit.interval"))
                .fit()
                .aria_disabled(saving),
        )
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
#[inline(never)]
fn daily(p: &Pal, k: &Kit, f: &Fields, saving: bool, ops: &dyn ScheduleViewOps) -> El {
    let days = WEEK.map(|day| {
        let on = f.days[day];
        ops.wire_day(
            button(date::weekday_name(day as u32, Width::Short), if on { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .control_size(ControlSize::Small)
                .pressed(on)
                .disabled(saving),
            day,
        )
        .build(k)
        .key(DAY_KEYS[day])
    });
    let at = ops.at_field(p, k, f, saving);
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