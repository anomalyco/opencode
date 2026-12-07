//! Opt-in feature settings.

use opencode_local::flag::Source;
use opencode_ui::select::select;

use super::settings::{self, set_path};

use crate::prelude::*;

pub struct Experiment {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// The feature flag the entry switches, whose id is its key in the config. A flag is on by default in local and
    /// dev builds, so the entry shows its resolved value rather than only the config's.
    pub flag: Option<&'static str>,
}

/// Experiments available in the settings dialog.
pub const EXPERIMENTS: &[Experiment] = &[
    Experiment {
        id: "client-mcp",
        title: "TUI tools",
        description: "Let the agent open terminals in this TUI (requires server support)",
        flag: None,
    },
    Experiment {
        id: "session-find",
        title: "Find in session",
        description: "Search the open session's messages with /find or <leader>f",
        flag: None,
    },
    Experiment {
        id: "rich_media",
        title: "Rich media",
        description: "Inline video, a fullscreen media viewer and picture-in-picture",
        flag: Some("rich_media"),
    },
    Experiment {
        id: "session-history",
        title: "Session history",
        description: "Recall only the open session's prompts with Up and Down",
        flag: None,
    },
    Experiment {
        id: "model-picker",
        title: "Model picker",
        description: "Try the model picker changes in progress, such as search by model ID and provider/model",
        flag: None,
    },
    Experiment {
        id: "model-picker-collapse",
        title: "Model picker: older versions",
        description: "Collapse older model versions in the model picker; needs Model picker on too",
        flag: None,
    },
    Experiment {
        id: "automations",
        title: "Automations",
        description: "List the server's automations with /automations",
        flag: None,
    },
    Experiment { id: "quiet-chrome", title: "Quiet chrome", description: "Show less around the prompt", flag: None },
    Experiment {
        id: "drawer-slide",
        title: "Sliding drawers",
        description: "Slide floating side panels in from their edge (with Quiet chrome)",
        flag: None,
    },
];

fn enabled(tui: &Tui, experiment: &Experiment) -> bool {
    match experiment.flag {
        Some(flag) => flag_state(tui, flag).0,
        None => tui.settings.experiment(experiment.id),
    }
}

fn flag_state(tui: &Tui, flag: &str) -> (bool, Source) {
    let experimental = tui.settings.config().info.experimental.clone();
    opencode_local::flag::state(flag, experimental.as_ref(), tui.flag_channel(), tui.flag_overrides())
}

fn options(tui: &Tui) -> Vec<SelectOption<&'static str>> {
    EXPERIMENTS
        .iter()
        .map(|experiment| {
            let on = enabled(tui, experiment);
            SelectOption::new(experiment.title, experiment.id).search_text(experiment.description).footer(if on {
                "on"
            } else {
                "off"
            })
        })
        .collect()
}

/// Toggle the experiment unless its previous save is pending.
fn toggle(tui: &Tui, saving: &Rc<Cell<bool>>, id: &'static str) {
    let Some(experiment) = EXPERIMENTS.iter().find(|experiment| experiment.id == id) else { return };
    if saving.get() {
        return;
    }
    // No setting overrides `OPENCODE_FLAGS`, so a write would change nothing the entry shows.
    if experiment.flag.is_some_and(|flag| flag_state(tui, flag).1 == Source::Env) {
        let message = format!("OPENCODE_FLAGS sets {}, so this setting cannot change it", experiment.title);
        tui.toasts.show(ToastOptions::new(Variant::Warning, message));
        return;
    }
    let next = !enabled(tui, experiment);
    saving.set(true);
    let saving = saving.clone();
    settings::write(
        tui,
        move |draft| set_path(draft, &["experimental", id], Value::Bool(next)),
        move |_| saving.set(false),
    );
}

pub fn show(tui: &Tui) {
    let weak = tui.weak();
    // Outside the build: a build in a new theme keeps ignoring changes until the write ends.
    let saving = Rc::new(Cell::new(false));
    tui.dialogs.replace(
        bind!(weak, |tui, cx| {
            let any = !EXPERIMENTS.is_empty();
            let selected = Rc::new(RefCell::new(EXPERIMENTS.first().map(|e| e.id)));
            let mut props = SelectProps::new("Experiments", options(&tui));
            props.render_filter = any;
            props.on_move = Some(Rc::new({
                let selected = selected.clone();
                move |option| *selected.borrow_mut() = Some(option.value)
            }));
            props.on_select = Some(Rc::new({
                let saving = saving.clone();
                bind!(weak, |tui, option| toggle(&tui, &saving, option.value))
            }));
            if any {
                let bind = |key: &str, title: &str| {
                    let (weak, selected, saving) = (weak.clone(), selected.clone(), saving.clone());
                    TuiCommand::inline(key, move |_, _| {
                        let id = *selected.borrow();
                        if let (Some(tui), Some(id)) = (weak.upgrade(), id) {
                            toggle(&tui, &saving, id);
                        }
                    })
                    .title(title)
                    .group("Experiments")
                };
                props.bindings = vec![bind("left", "Previous value"), bind("right", "Next value")];
            }
            let (view, handle) = select(cx, props);
            settings::refresh_on_change(&tui, Rc::downgrade(cx), move |tui| handle.set_options(options(tui)));
            view
        }, else opentui::prelude::View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}
