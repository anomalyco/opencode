//! Bind native picker faces once, after the owning composer and its element keys are known.

use std::sync::Arc;

use opencode_kit::model::capitalize;
use rune::{El, Key, Tx};

use super::{ModelTriggerParts, agent_icon_face, effort_name, model_trigger_badge, model_trigger_for, trigger_button, wrap};
use opencode_ui::keymap::base::Bind;
use opencode_ui::palette::Pal;
use crate::menu::{EntryFocus, Gesture, Target};
use crate::{Kind, PickerHost, Selection, presets};

/// Returns only the agent, model and available effort controls for an embedded composer.
/// Host `s` supplies the catalog and preferences, and `p` supplies the palette. `scope`
/// must uniquely identify the editor keyed `prompt-{scope}`. `selection` is that editor's
/// current choice. `compact` folds the agent to its icon and omits the provider name.
pub fn embedded<S: PickerHost>(s: &S, p: &Pal, scope: &str, selection: &Selection, compact: bool) -> Vec<El> {
    let pk = s.pickers();
    let target = Target::Embedded { scope: Arc::from(scope), selection: Arc::new(selection.clone()) };
    let mut controls = Vec::with_capacity(3);
    let agent_open = pk.menu.open_for(Kind::Agent, &target);
    if agent_open || (s.picker_agent_enabled() && !pk.catalog.agents.is_empty()) {
        let name = capitalize(&selection.agent);
        controls.push(if compact {
            let face = agent_icon_face(p, &name, agent_open, s.picker_uses_drawer(Kind::Agent));
            bind::<S>(face, &target, Kind::Agent)
        } else {
            let face = trigger_button(p, Kind::Agent, &name, p.muted, true, agent_open);
            wrap(s, p, &target, Kind::Agent, &name, face)
        });
    }

    let m = &selection.model;
    if s.picker_model_presets() {
        // The native preset control includes the effort and speed tuning bar.
        controls.push(presets::view::trigger_for(s, p, &target, m, !compact).shrink().min_w(0.0));
        return controls;
    }
    let provider = (!compact).then(|| pk.provider_label(m)).flatten();
    let key = m.key();
    let badge = model_trigger_badge(s, &key);
    let name = pk.model_name(m);
    let parts = ModelTriggerParts {
        m,
        provider: provider.as_deref(),
        model: &name,
        badge: badge.as_ref().map(|(label, danger)| (label.as_str(), *danger)),
        chevron: !compact,
    };
    controls.push(model_trigger_for(s, p, &target, parts).shrink().min_w(0.0));
    if pk.catalog.models.find_key(&key).is_some_and(|model| !model.variants.is_empty()) {
        let label = effort_name(&m.variant);
        let open = pk.menu.open_for(Kind::Effort, &target);
        let face = trigger_button(p, Kind::Effort, &label, p.muted, !compact, open);
        controls.push(wrap(s, p, &target, Kind::Effort, &label, face));
    }
    controls
}

/// Gives an unbound `button` the press handler for picker `kind` and composer `target`.
/// Scoped keys also need their own arrow handling because the window knows only main keys.
pub(crate) fn bind<S: PickerHost>(button: El, target: &Target, kind: Kind) -> El {
    let button = if target.scope().is_some() {
        let scoped = target.clone();
        button.key(target.anchor(kind).into_owned()).on_key(move |s: &mut S, ev, tx| {
            if s.pickers().open().is_some() {
                return false;
            }
            let (which, entry) = if ev.mods == Default::default() && matches!(ev.key, Key::Down | Key::Up) {
                (kind, if ev.key == Key::Up { EntryFocus::Last } else { EntryFocus::First })
            } else if Bind::Model.matches_tx(ev, tx) {
                (Kind::Model, EntryFocus::First)
            } else if Bind::Agent.matches_tx(ev, tx) || Bind::AgentBack.matches_tx(ev, tx) {
                if !s.picker_agent_enabled() || s.pickers().catalog.agents.is_empty() { return true; }
                (Kind::Agent, if Bind::AgentBack.matches_tx(ev, tx) { EntryFocus::Last } else { EntryFocus::First })
            } else if Bind::Variant.matches_tx(ev, tx) {
                if s.picker_model_presets() {
                    (Kind::Model, EntryFocus::First)
                } else {
                    let Target::Embedded { selection, .. } = &scoped else { return true };
                    if s.pickers().catalog.models.find_key(&selection.model.key()).is_none_or(|m| m.variants.is_empty()) {
                        return true;
                    }
                    (Kind::Effort, EntryFocus::First)
                }
            } else {
                return false;
            };
            open(s, &scoped, which, Gesture::Keyboard(entry), tx);
            true
        })
    } else {
        button
    };
    let target = target.clone();
    let button = button.on_press(move |s: &mut S, tx: &mut Tx| {
        // Mouse focus arrives before the press. Assistive presses open with keyboard
        // modality so the first item receives a visible focus ring.
        let pointer = !tx.by_keys() && !tx.focus_visible() && tx.focused() == Some(target.anchor(kind).as_ref());
        let gesture = if pointer { Gesture::Pointer } else { Gesture::Keyboard(EntryFocus::First) };
        open(s, &target, kind, gesture, tx);
    });
    // Dropdowns open on pointer down; the model dialog opens on click.
    if kind == Kind::Model { button } else { button.press_on_down() }
}

/// Opens `kind` for composer `target` on host `s`. `gesture` determines the initial
/// highlight, and `tx` carries the focus and motion requests for this input event.
fn open<S: PickerHost>(s: &mut S, target: &Target, kind: Kind, gesture: Gesture, tx: &mut Tx) {
    s.open_picker_for(target.clone(), kind, gesture, tx);
    match s.pickers().open() {
        Some(Kind::Model) => tx.instant(),
        Some(_) => opencode_ui::popover::motion::opening(s.knobs(), tx),
        None => {}
    }
}
