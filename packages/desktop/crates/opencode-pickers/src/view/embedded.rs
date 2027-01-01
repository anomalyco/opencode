//! Picker triggers anchored to a secondary (embedded) composer such as a `/btw` side thread.

use opencode_kit::model::effort_label;
use opencode_ui::palette::Pal;
use opencode_ui::popover as pop;
use rune::{El, Tx};

use super::{is_default_effort, model_trigger, model_trigger_badge, trigger};
use crate::{Kind, PickerHost, Selection, Target, menu};

/// Use the same triggers and overlay as the main composer, anchored to this draft.
pub fn embedded<S: PickerHost>(s: &S, p: &Pal, scope: &str, selection: &Selection, compact: bool) -> Vec<El> {
    let bind = |button: El, kind: Kind| {
        let scope = scope.to_owned();
        let key = format!("{}-{scope}", kind.key());
        let selection = selection.clone();
        button.key(key.clone()).on_press(move |s: &mut S, tx: &mut Tx| {
            if s.pickers().open().is_some() {
                s.close_picker_with(menu::CloseReason::Replaced, tx);
            }
            let pointer = !tx.by_keys() && !tx.focus_visible() && tx.focused() == Some(&key);
            let gesture = if pointer {
                menu::Gesture::Pointer
            } else {
                menu::Gesture::Keyboard(menu::EntryFocus::First)
            };
            s.pickers_mut().target = Some(Box::new(Target { scope: scope.clone(), selection: selection.clone() }));
            s.open_picker_with(kind, gesture, tx);
            if kind == Kind::Model { tx.instant(); } else { pop::motion::opening(s.knobs(), tx); }
        })
    };
    let m = &selection.model;
    if s.picker_model_presets() {
        return vec![bind(crate::presets::view::trigger_for(s, p, m, true), Kind::Model).shrink().min_w(0.0)];
    }
    let pk = s.pickers();
    let provider = (!compact).then(|| pk.provider_label(m)).flatten();
    let badge = model_trigger_badge(s, &m.key());
    let model = model_trigger(s, p, m, provider.as_deref(), &pk.model_name(m), badge.as_ref().map(|(l, d)| (l.as_str(), *d)), true);
    let mut items = vec![bind(model, Kind::Model).shrink().min_w(0.0)];
    if pk.catalog.models.find_key(&m.key()).is_some_and(|item| !item.variants.is_empty()) {
        let label = if is_default_effort(&m.variant) {
            opencode_i18n::t!("common.default").to_owned()
        } else {
            effort_label(&m.variant)
        };
        items.push(bind(trigger(s, p, Kind::Effort, &label, p.muted, true), Kind::Effort));
    }
    items
}
