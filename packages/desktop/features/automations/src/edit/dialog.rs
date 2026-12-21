//! Edit automation dialog: its name, schedule, what it runs and when it ends.

use opencode_i18n::t;
use opencode_kit::model::AutomationAction;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, Direction, El, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, DateTimeField, Kit, TextArea, TextAreaMetrics, TextInput};

use super::super::AutomationsHost;
use super::super::format::{local_tz_name, relative_time};
use super::schedule::{Fields, Problem};
use super::{Edit, Form, Phase, Schedule};

pub(super) const LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
pub(super) const HINT: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0);
const MONO: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).mono();

struct EditSectionArgs<'a> {
    form: &'a Form,
    f: &'a Fields,
    now: i64,
    saving: bool,
}

#[derive(Clone, Copy)]
enum DialogAction {
    AddEnd,
    RemoveEnd,
    KeepEditing,
    Close,
    Submit,
}

fn run_dialog_action(s: &mut dyn AutomationsHost, action: DialogAction, tx: &mut Tx) {
    match action {
        DialogAction::AddEnd => super::set_ends(s, true, tx),
        DialogAction::RemoveEnd => super::set_ends(s, false, tx),
        DialogAction::KeepEditing => super::keep_editing(s, tx),
        DialogAction::Close => {
            super::close(s, tx);
        }
        DialogAction::Submit => super::submit(s, tx),
    }
}

trait EditDialogOps {
    fn wire_name(&self, input: TextInput) -> TextInput;
    fn wire_body(&self, area: TextArea) -> TextArea;
    fn wire_ends_field(&self, field: DateTimeField) -> DateTimeField;
    fn wire_action(&self, btn: Button, action: DialogAction) -> Button;
    fn schedule(&self, p: &Pal, args: &EditSectionArgs<'_>, layer: &mut Vec<El>) -> El;
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El;
    fn wire_modal(&self, card: El) -> El;
    fn window(&self, zoom: f32) -> [f32; 2];
}

const _: Option<&dyn EditDialogOps> = None;

struct HostEditDialog<'a, H>(&'a Cx<H>);

impl<H: AutomationsHost + 'static> EditDialogOps for HostEditDialog<'_, H> {
    fn wire_name(&self, input: TextInput) -> TextInput {
        input
            .on_edit(|s: &mut H| &mut super::fields_mut_in(s.automations_mut()).name)
            .on_change(|s: &mut H, tx: &mut Tx| super::changed(s, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| super::submit(s, tx))
    }

    fn wire_body(&self, area: TextArea) -> TextArea {
        area.on_edit(|s: &mut H| &mut super::fields_mut_in(s.automations_mut()).body)
            .on_change(|s: &mut H, tx: &mut Tx| super::changed(s, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| super::submit(s, tx))
    }

    fn wire_ends_field(&self, field: DateTimeField) -> DateTimeField {
        field
            .on_edit(|s: &mut H| &mut super::fields_mut_in(s.automations_mut()).ends)
            .on_change(|s: &mut H, _| super::touched(s))
    }

    fn wire_action(&self, btn: Button, action: DialogAction) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_dialog_action(s, action, tx))
    }

    fn schedule(&self, p: &Pal, args: &EditSectionArgs<'_>, layer: &mut Vec<El>) -> El {
        super::schedule_view::view::<H>(p, args.form, args.f, args.now, args.saving, layer)
    }

    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("auto-edit-scroll").build::<H>(p, viewport, content)
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| super::dismiss(s, tx))
    }

    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }
}

pub fn view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    view_inner(s, p, &HostEditDialog(cx))
}

#[inline(never)]
fn view_inner(s: &dyn AutomationsHost, p: &Pal, ops: &dyn EditDialogOps) -> Vec<El> {
    let st = s.automations();
    let Edit::Open(form) = &st.edit else {
        return Vec::new();
    };
    let Some(f) = super::fields_ref(st) else {
        return Vec::new();
    };
    let (k, now) = (&kit(p), s.now_minute_ms());
    let saving = matches!(form.phase, Phase::Saving(_));
    let title = t!("rune.automations.edit.title");
    // The calendar popovers, drawn over the dialog.
    let mut layer = Vec::new();

    let args = EditSectionArgs { form, f, now, saving };
    let name = ops
        .wire_name(
            TextInput::new(&f.name)
                .large()
                .width(None)
                .label(t!("rune.automations.edit.name"))
                .selection_style(p.field_selection)
                .disabled(saving),
        )
        .build(k)
        .key("auto-edit-name");
    let name_problem = f.name.text.trim().is_empty().then_some(Problem::NoName);
    let schedule = ops.schedule(p, &args, &mut layer);
    let ends = ends(p, k, &args, &mut layer, ops);

    let fields = col()
        .key("auto-edit-form")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(16.0)
        .gap(20.0)
        .child(group("auto-edit-name-group", vec![label(p, t!("rune.automations.edit.name")), name]).children(problem_line(p, name_problem)))
        .child(schedule)
        .child(body(p, k, &args, ops))
        .child(ends);
    // Its content's height until the card reaches its most, then it scrolls.
    let viewport = col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(16.0));
    let scroll = ops.scroll(p, viewport, fields);

    let card = ops
        .wire_modal(
            dialog_card(p, DialogKind::Form)
                .key("auto-edit-card")
                .role("dialog")
                .label_static(title)
                .clip_soft(0.0),
        )
        .child(row().key("auto-edit-header").w_full().padding(16.0).child(text(title).font(TITLE).color(p.text)))
        .child(rune::hairline(p.border).w_full())
        .child(scroll)
        .child(rune::hairline(p.border).w_full())
        .child(footer(p, k, &args, ops));
    let mut out = sized_modal("auto-edit-dialog", p, DialogSize::Large, Fit::Content, ops.window(s.zoom()), card);
    out.extend(layer);
    out
}

/// The prompt, script or command: editable on a timer, as it is on an event watch.
#[inline(never)]
fn body(p: &Pal, k: &Kit, args: &EditSectionArgs<'_>, ops: &dyn EditDialogOps) -> El {
    let (form, f, saving) = (args.form, args.f, args.saving);
    let (heading, mono) = match form.action() {
        AutomationAction::Prompt { .. } => (t!("rune.automations.edit.prompt"), false),
        AutomationAction::Code { .. } => (t!("rune.automations.edit.code"), true),
        AutomationAction::Shell { .. } => (t!("rune.automations.edit.command"), true),
    };
    let dir = if mono { Direction::Ltr } else { Direction::Auto };
    if matches!(form.schedule, Schedule::Event { .. }) {
        let fixed = col()
            .key("auto-edit-body")
            .w_full()
            .px(12.0)
            .py(8.0)
            .radius(6.0)
            .border(0.5, p.border)
            .fill(p.layer2)
            .child(text(f.body.text.clone()).font(if mono { MONO } else { BODY }).color(p.muted).dir(dir).wrap().w_full());
        return group("auto-edit-body-group", vec![label(p, heading), fixed]);
    }
    // Code and commands keep their monospace face from the inspector.
    let code_kit = mono.then(|| {
        let mut code = k.clone();
        code.metrics.text_area = Some(TextAreaMetrics { style: MONO, ..TextAreaMetrics::kit(k) });
        code
    });
    let area = ops
        .wire_body(
            TextArea::new(&f.body)
                .width(None)
                .auto_grow(4, 10)
                .return_inserts_newline(true)
                .label(heading)
                .spellcheck(!mono)
                .disabled(saving),
        )
        .build(code_kit.as_ref().unwrap_or(k))
        .key("auto-edit-body")
        .dir(dir);
    let line = match f.body.text.trim().is_empty() {
        true => problem_line(p, Some(Problem::NoBody)),
        false => (form.needs_approval() && form.body_changed(f)).then(|| hint(p, t!("rune.automations.edit.approval").to_owned())),
    };
    group("auto-edit-body-group", vec![label(p, heading), area]).children(line)
}

/// No end until one is added; then a date and time with what it means, and a way to remove it.
#[inline(never)]
fn ends(p: &Pal, k: &Kit, args: &EditSectionArgs<'_>, layer: &mut Vec<El>, ops: &dyn EditDialogOps) -> El {
    let (form, f, now, saving) = (args.form, args.f, args.now, args.saving);
    let heading = label(p, t!("rune.automations.edit.ends"));
    if !f.ends_on {
        let add = ops
            .wire_action(button(t!("rune.automations.edit.addEnd"), ButtonVariant::Neutral).control_size(ControlSize::Small).disabled(saving), DialogAction::AddEnd)
            .build(k)
            .key("auto-edit-add-end");
        let note = text(t!("rune.automations.edit.noEnd")).font(HINT).color(p.muted);
        return group("auto-edit-ends-group", vec![heading, row().key("auto-edit-ends-off").gap(12.0).center_y().child(add).child(note)]);
    }
    let picker = ops
        .wire_ends_field(
            DateTimeField::new(&f.ends)
                .key("auto-edit-ends")
                .locale(opencode_i18n::locale().tag())
                .hour_cycle(k.hour_cycle())
                .large()
                .label(t!("rune.automations.edit.ends"))
                .disabled(saving),
        )
        .build_with_picker(k, layer);
    let remove = ops
        .wire_action(button(t!("rune.automations.edit.removeEnd"), ButtonVariant::Ghost).disabled(saving), DialogAction::RemoveEnd)
        .build(k)
        .key("auto-edit-remove-end");
    let line = match form.ends_change(f, now) {
        Err(problem) => problem_line(p, Some(problem)),
        Ok(_) => when_line(p, f.ends_ms(), now),
    };
    group("auto-edit-ends-group", vec![heading, row().key("auto-edit-ends-row").gap(8.0).center_y().child(picker).child(remove)]).children(line)
}

/// Cancel and Save with the server's reason for a refused save, or the question Escape asks.
#[inline(never)]
fn footer(p: &Pal, k: &Kit, args: &EditSectionArgs<'_>, ops: &dyn EditDialogOps) -> El {
    let (form, f, now) = (args.form, args.f, args.now);
    let bar = row().key("auto-edit-footer").w_full().padding(16.0).gap(8.0).center_y();
    if matches!(form.phase, Phase::Discard) {
        let keep = ops.wire_action(button(t!("rune.automations.edit.keepEditing"), ButtonVariant::Ghost), DialogAction::KeepEditing).build(k).key("auto-edit-keep");
        let discard = ops.wire_action(button(t!("rune.automations.edit.discard"), ButtonVariant::Danger), DialogAction::Close).build(k).key("auto-edit-discard");
        let question = text(t!("rune.automations.edit.discardQuestion")).key("auto-edit-question").font(LABEL).color(p.text).wrap().grow(1.0).shrink().min_w(0.0);
        return bar.child(question).child(keep).child(discard);
    }
    let saving = matches!(form.phase, Phase::Saving(_));
    let error = match &form.phase {
        Phase::Rejected(message) => Some(text(message.clone()).key("auto-edit-error").role("alert").font(HINT).color(p.danger).wrap().grow(1.0).shrink().min_w(0.0)),
        Phase::Editing | Phase::Saving(_) | Phase::Discard => None,
    };
    let can_save = !saving && form.changes(f, now).is_ok_and(|update| !update.is_empty());
    let cancel = ops.wire_action(button(t!("common.cancel"), ButtonVariant::Ghost), DialogAction::Close).build(k).key("auto-edit-cancel");
    let save = ops
        .wire_action(button(if saving { t!("rune.automations.edit.saving") } else { t!("common.save") }, ButtonVariant::Contrast).disabled(!can_save), DialogAction::Submit)
        .build(k)
        .key("auto-edit-save");
    bar.children(error).child(spacer()).child(cancel).child(save)
}

pub(super) fn group(key: &'static str, children: Vec<El>) -> El {
    col().key(key).w_full().min_w(0.0).gap(8.0).children(children)
}

pub(super) fn label(p: &Pal, words: &str) -> El {
    text(words.to_owned()).font(LABEL).color(p.text)
}

pub(super) fn hint(p: &Pal, words: String) -> El {
    text(words).font(HINT).color(p.muted).wrap().w_full()
}

pub(super) fn problem_line(p: &Pal, problem: Option<Problem>) -> Option<El> {
    problem.map(|problem| text(problem.message()).font(HINT).color(p.danger).wrap().w_full())
}

/// A picked time from now, and that the pickers read it in the system's zone.
pub(super) fn when_line(p: &Pal, ms: Option<i64>, now: i64) -> Option<El> {
    let when = relative_time(ms?, now);
    let words = match local_tz_name() {
        Some(zone) => [when.as_str(), " · ", &t!("rune.automations.edit.yourZone", zone = zone)].concat(),
        None => when,
    };
    Some(hint(p, words))
}