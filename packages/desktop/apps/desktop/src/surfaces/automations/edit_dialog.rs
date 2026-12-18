//! Edit automation dialog: its name, schedule, what it runs and when it ends.

use opencode_i18n::t;
use opencode_kit::model::AutomationAction;
use opencode_kit::model::AutomationTrigger;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, Direction, El, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, SegmentedControl, TextArea, TextAreaMetrics, TextInput};

use crate::App;

use super::AUTOMATIONS;
use super::edit::{self, Edit, Form, Kind, Phase, Schedule};
use super::format::pending_trigger_label;

const LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
const HINT: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);
const ERROR: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const MONO: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).mono();

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Edit::Open(form) = &s.kernel.slots.get(&AUTOMATIONS).edit else {
        return Vec::new();
    };
    let k = &kit(p);
    let saving = matches!(form.phase, Phase::Saving(_));
    let title = t!("rune.automations.edit.title");

    let name = TextInput::new(&form.name)
        .large()
        .width(None)
        .label(t!("rune.automations.edit.name"))
        .selection_style(p.field_selection)
        .disabled(saving)
        .on_edit_opt(|s: &mut App| edit::form_mut(s).map(|f| &mut f.name))
        .on_change(edit::changed)
        .on_submit(edit::submit)
        .build(k)
        .key("auto-edit-name");

    let (body_label, mono) = match form.action() {
        AutomationAction::Prompt { .. } => (t!("rune.automations.edit.prompt"), false),
        AutomationAction::Code { .. } => (t!("rune.automations.edit.code"), true),
        AutomationAction::Shell { .. } => (t!("rune.automations.edit.command"), true),
    };
    let event = matches!(form.schedule, Schedule::Event { .. });
    // Code and commands keep their monospace face from the inspector.
    let code_kit = mono.then(|| {
        let mut code = (**k).clone();
        code.metrics.text_area = Some(TextAreaMetrics { style: MONO, ..TextAreaMetrics::kit(k) });
        code
    });
    let body = TextArea::new(&form.body)
        .width(None)
        .auto_grow(4, 10)
        .return_inserts_newline(true)
        .label(body_label)
        .spellcheck(!mono)
        .read_only(event)
        .disabled(saving)
        .on_edit_opt(|s: &mut App| edit::form_mut(s).map(|f| &mut f.body))
        .on_change(edit::changed)
        .on_submit(edit::submit)
        .build(code_kit.as_ref().unwrap_or(k))
        .key("auto-edit-body")
        .dir(if mono { Direction::Ltr } else { Direction::Auto });

    let ends = TextInput::new(&form.ends)
        .large()
        .width(None)
        .placeholder(t!("rune.automations.edit.never"))
        .label(t!("rune.automations.edit.ends"))
        .spellcheck(false)
        .selection_style(p.field_selection)
        .disabled(saving)
        .on_edit_opt(|s: &mut App| edit::form_mut(s).map(|f| &mut f.ends))
        .on_change(edit::changed)
        .on_submit(edit::submit)
        .build(k)
        .key("auto-edit-ends");

    let label = |words: &str| text(words.to_owned()).font(LABEL).color(p.text);
    let hint = |words: String| text(words).font(HINT).color(p.muted).wrap().w_full();
    let group = |key: &'static str, children: Vec<El>| col().key(key).w_full().min_w(0.0).gap(8.0).children(children);
    let fields = col()
        .key("auto-edit-form")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(16.0)
        .gap(20.0)
        .child(group("auto-edit-name-group", vec![label(t!("rune.automations.edit.name")), name]))
        .child(schedule(p, form, saving))
        .child(group("auto-edit-body-group", vec![label(body_label), body]))
        .child(group(
            "auto-edit-ends-group",
            vec![label(t!("rune.automations.edit.ends")), ends, hint(t!("rune.automations.edit.endsHint").to_owned())],
        ));
    // Its content's height until the card reaches its most, then it scrolls.
    let viewport = col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(16.0));
    let scroll = session_view::scroller::scroller("auto-edit-scroll").build::<App>(p, viewport, fields);

    let error = match &form.phase {
        Phase::Rejected(message) => Some(
            text(message.clone())
                .key("auto-edit-error")
                .role("alert")
                .font(ERROR)
                .color(p.danger)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        ),
        Phase::Editing | Phase::Saving(_) => None,
    };
    let can_save = !saving && form.update().is_some_and(|update| !update.is_empty());
    let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| {
            edit::close(s, tx);
            tx.animated();
        })
        .build(k)
        .key("auto-edit-cancel");
    let save = button(if saving { t!("rune.automations.edit.saving") } else { t!("common.save") }, ButtonVariant::Contrast)
        .disabled(!can_save)
        .on_press(edit::submit)
        .build(k)
        .key("auto-edit-save");
    let footer = row()
        .key("auto-edit-footer")
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .children(error)
        .child(spacer())
        .child(cancel)
        .child(save);

    let card = dialog_card(p, DialogKind::Form)
        .key("auto-edit-card")
        .role("dialog")
        .label_static(title)
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| {
            edit::close(s, tx);
            tx.animated();
        })
        .child(row().key("auto-edit-header").w_full().padding(16.0).child(text(title).font(TITLE).color(p.text)))
        .child(rune::hairline(p.border).w_full())
        .child(scroll)
        .child(rune::hairline(p.border).w_full())
        .child(footer);
    sized_modal("auto-edit-dialog", p, DialogSize::Large, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

/// A timer's kind and value with what it means, or an event watch's fixed trigger.
fn schedule(p: &Pal, form: &Form, saving: bool) -> El {
    let k = &kit(p);
    let heading = text(t!("rune.automations.edit.schedule")).font(LABEL).color(p.text);
    let hint = |words: String| text(words).key("auto-edit-when-hint").font(HINT).color(p.muted).wrap().w_full();
    let group = col().key("auto-edit-schedule-group").w_full().min_w(0.0).gap(8.0).child(heading);
    let (kind, zone) = match &form.schedule {
        Schedule::Timer { kind, zone, .. } => (*kind, zone.as_str()),
        Schedule::Event { label } => {
            let fixed = row()
                .key("auto-edit-event")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .border(0.5, p.border)
                .fill(p.layer2)
                .child(text(&**label).font(LABEL).color(p.muted).dir(Direction::Auto).wrap().w_full());
            return group.child(fixed).child(hint(t!("rune.automations.edit.eventHint").to_owned()));
        }
    };
    let labels = [t!("rune.automations.edit.once"), t!("rune.automations.edit.every"), t!("rune.automations.edit.cron")];
    let picker = SegmentedControl::new(&labels, Some(kind.index()))
        .label(t!("rune.automations.edit.schedule"))
        .aria_disabled(saving)
        .on_pick(edit::pick)
        .build(k)
        .key("auto-edit-kind");
    let i = kind.index();
    // Examples of the server's own syntax, so they stay untranslated.
    let placeholder = ["in 2 hours", "30 minutes", "0 9 * * 1-5"][i];
    let field = TextInput::new(&form.when[i])
        .large()
        .width(None)
        .placeholder(placeholder)
        .label(t!("rune.automations.edit.schedule"))
        .spellcheck(false)
        .selection_style(p.field_selection)
        .disabled(saving)
        .on_edit_opt(move |s: &mut App| edit::form_mut(s).map(|f| &mut f.when[i]))
        .on_change(edit::changed)
        .on_submit(edit::submit)
        .build(k)
        .key(["auto-edit-when-once", "auto-edit-when-every", "auto-edit-when-cron"][i]);
    let value = form.when[i].text.trim();
    let meaning = match kind {
        Kind::Once => t!("rune.automations.edit.onceHint", zone = zone),
        Kind::Every => t!("rune.automations.edit.everyHint").to_owned(),
        Kind::Cron => {
            let label = pending_trigger_label(&AutomationTrigger::Cron { cron: value.to_owned(), tz: None });
            if value.is_empty() || label == value {
                t!("rune.automations.edit.cronHint", zone = zone)
            } else {
                [label.as_str(), " · ", zone].concat()
            }
        }
    };
    group.child(picker).child(field).child(hint(meaning))
}
