//! Dragging one local folder onto Home to open it as a project (`home_folder_drop` flag).
//!
//! Only a single local absolute folder on Home is accepted, on a local server with write
//! permission, and only once that server reports the `home_folder_drop` UI flag. The path shape
//! is checked without touching the disk; the directory check runs on the foreground worker, and
//! a valid folder goes through the existing folder confirmation dialog and project-open flow
//! in `deep_links` (`FolderOrigin::Drop`). Attachment drops and `.runecap` drops keep their own
//! routes in `composer/dropzone.rs`.

use std::path::PathBuf;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use session_view::palette::{Elevate, Pal};
use rune::machine::Effects;
use rune::{El, TextStyle, Tx, col, el, icon, text};
use rune_theme_opencode::icons as ic;

use crate::{App, Route};
#[cfg(not(target_arch = "wasm32"))]
use crate::Source;

/// Window-scoped drop state.
pub(crate) static FOLDER_DROP: opencode_kernel::Slot<FolderDrop> = opencode_kernel::Slot::new();

const LABEL: TextStyle = TextStyle::new(15.0, 530.0).lh(24.0);

/// The Home folder-drop state (`Idle -> Hovering -> Validating -> Idle`).
#[derive(Default)]
pub(crate) struct FolderDrop {
    state: State,
    attempts: u64,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Hovering,
    Validating { attempt: u64, dir: String, server: ServerKey },
}

enum Event {
    Hover(bool),
    Drop { dir: String, server: ServerKey },
    Validated { attempt: u64, directory: std::io::Result<bool> },
}

enum Effect {
    Validate { attempt: u64, dir: String },
    Ask { server: ServerKey, dir: String },
    Invalid,
    Redraw,
}

fn step(state: &mut State, attempts: &mut u64, event: Event) -> Effects<Effect> {
    let mut fx = Effects::none();
    match event {
        Event::Hover(true) => {
            if matches!(state, State::Idle) {
                *state = State::Hovering;
                fx.push(Effect::Redraw);
            }
        }
        Event::Hover(false) => {
            if matches!(state, State::Hovering) {
                *state = State::Idle;
                fx.push(Effect::Redraw);
            }
        }
        Event::Drop { dir, server } => {
            *attempts = attempts.saturating_add(1);
            let attempt = *attempts;
            *state = State::Validating { attempt, dir: dir.clone(), server };
            fx.push(Effect::Redraw);
            fx.push(Effect::Validate { attempt, dir });
        }
        Event::Validated { attempt, directory } => {
            let current = std::mem::take(state);
            match current {
                State::Validating { attempt: cur, dir, server } if cur == attempt => {
                    match directory {
                        Ok(true) => fx.push(Effect::Ask { server, dir }),
                        Ok(false) => fx.push(Effect::Redraw),
                        Err(_) => fx.push(Effect::Invalid),
                    }
                }
                other => *state = other,
            }
        }
    }
    fx
}

fn run(s: &mut App, fx: Effects<Effect>, tx: &mut Tx) {
    for effect in fx {
        match effect {
            Effect::Redraw => tx.instant(),
            Effect::Validate { attempt, dir } => {
                let deliver = s.deliverer();
                crate::plugin_host::tasks::run_foreground(move || {
                    // Directory metadata off the UI thread: drops never block a frame.
                    let directory = std::fs::metadata(&dir).map(|meta| meta.is_dir());
                    deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                        let fx = {
                            let slot = s.kernel.slots.get_mut(&FOLDER_DROP);
                            step(&mut slot.state, &mut slot.attempts, Event::Validated { attempt, directory })
                        };
                        run(s, fx, tx);
                    }) as crate::jobs::Apply);
                });
            }
            Effect::Ask { server, dir } => crate::deep_links::receive_dropped_folder(s, &server, dir, tx),
            Effect::Invalid => {
                crate::status_toast::fail(s, t!("rune.status.openFolderFailed"), "");
                tx.instant();
            }
        }
    }
}

/// Whether `paths` is one local folder candidate that Home may accept. Checks the path's shape
/// only (never the filesystem), the `home_folder_drop` flag, local-server ownership and write
/// permission.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn accepts(s: &App, paths: &[PathBuf]) -> bool {
    let [path] = paths else { return false };
    if *s.route != Route::Home || s.settings_open() || crate::plugin_host::services::ui::any_dialog_open(s) {
        return false;
    }
    if !can_open(s) {
        return false;
    }
    if crate::diag_viewer::is_single_external_runecap_for(s, paths) || session_view::images::drag::is_own(path) {
        return false;
    }
    if s.kernel.slots.untracked(&crate::open_in::OPEN_IN).is_dragged_path(path) {
        return false;
    }
    let server = crate::servers::runtime::active(s);
    if !opencode_feature_projects::remote_picker::is_local_server(s, server) {
        return false;
    }
    if crate::session::meta::flags::server_flag_state(s, server, "home_folder_drop") != Some(true) {
        return false;
    }
    let Some(raw) = path.to_str() else { return false };
    let dir = opencode_feature_projects::clean_dir(raw);
    crate::deep_links::is_local_directory(&dir)
}

#[cfg(not(target_arch = "wasm32"))]
fn can_open(s: &App) -> bool {
    match &*s.source {
        Source::Fixture => true,
        Source::Live { allow_send, writes, .. } => *allow_send && writes.is_some(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn hover(s: &mut App, over: bool, tx: &mut Tx) {
    let fx = {
        let slot = s.kernel.slots.get_mut(&FOLDER_DROP);
        step(&mut slot.state, &mut slot.attempts, Event::Hover(over))
    };
    run(s, fx, tx);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn drop(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    let Some(raw) = paths.first().and_then(|path| path.to_str()) else { return };
    let dir = opencode_feature_projects::clean_dir(raw);
    let server = crate::servers::runtime::active(s).clone();
    let fx = {
        let slot = s.kernel.slots.get_mut(&FOLDER_DROP);
        step(&mut slot.state, &mut slot.attempts, Event::Drop { dir, server })
    };
    run(s, fx, tx);
}

fn hovering(s: &App) -> bool {
    matches!(s.kernel.slots.get(&FOLDER_DROP).state, State::Hovering)
}

/// The Home drop affordance over the panel while a folder drag is over Home.
pub(crate) fn overlay(s: &App, p: &Pal, (w, h): (f32, f32)) -> El {
    let shown = hovering(s) && *s.route == Route::Home;
    let layer = el()
        .key("home-folder-drop-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert()
        .opacity(if shown { 1.0 } else { 0.0 });
    if !shown || w <= 0.0 || h <= 0.0 {
        return layer;
    }
    let wash = if p.dark { 0.72 } else { 0.6 };
    let card = if p.dark { p.layer1 } else { p.bg_base };
    let badge = el()
        .key("home-folder-drop-badge")
        .size(40.0, 40.0)
        .radius(20.0)
        .fill(if p.dark { p.layer2 } else { p.layer1 })
        .center()
        .child(icon(&ic::FOLDER_ADD_LEFT, 20.0).color(p.icon_muted));
    let label = t!("rune.home.folderDrop.hover");
    let words = col()
        .key("home-folder-drop-card")
        .gap(12.0)
        .center()
        .px(24.0)
        .py(20.0)
        .radius(12.0)
        .fill(card)
        .box_shadow(Pal::ring_in(p.border))
        .elevate(p.floating)
        .child(badge)
        .child(text(label).font(LABEL).color(p.text));
    let content = el()
        .key("home-folder-drop-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.bg_base.alpha(wash))
        .center()
        .child(words);
    layer.child(content)
}

#[cfg(not(target_arch = "wasm32"))]
mod scenes {
    use crate::App;

    fn home_folder_drop(s: &mut App) {
        *s.route = crate::Route::Home;
        crate::session::meta::flags::set_fixture(s, None, "home_folder_drop", true);
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("home-folder-drop", home_folder_drop),
    ]);
}
