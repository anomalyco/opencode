//! On-demand registration of optional bundled fonts (`CommitMono`).
//!
//! Default UI (`Inter`) and code/terminal (`OpenMono`) faces load at launch, while Nerd Fonts
//! icons (`OpenMono-Icons.ttf`) defer via `App::lazy_pua_fonts` (native) or `TERMINAL_FONTS`
//! (`wasm32`). `CommitMono` (~1.05 MiB across four raw static OTF cuts; ~196 KiB Brotli on web)
//! stays completely unloaded (unmapped under `cfg(bundle_assets)` and unfetched on `wasm32`)
//! until saved settings, CLI/query flags, Settings › Appearance, or the Terminal font knob selects
//! it. On first selection native registers once via zero-copy `Tx::add_static_font` /
//! `rune::text::add_static_font`, and `wasm32` fetches the four cuts on demand via
//! `rune::web::font_url_now` while preserving `FACE_WEIGHTS` overrides across every window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use rune::Tx;

use crate::settings::Settings;

use super::{CODE_FONTS, FACE_WEIGHTS, UI_FONTS};

/// Explicit lifecycle state for on-demand registration/fetching of bundled `CommitMono` faces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CommitMonoState {
    #[default]
    Unloaded,
    Loading,
    Loaded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitMonoEvent {
    Request,
    Finished { registered_any: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitMonoEffect {
    None,
    Register,
    PublishLoaded,
}

fn step(state: &mut CommitMonoState, event: CommitMonoEvent) -> CommitMonoEffect {
    match (*state, event) {
        (CommitMonoState::Unloaded, CommitMonoEvent::Request) => {
            *state = CommitMonoState::Loading;
            CommitMonoEffect::Register
        }
        (CommitMonoState::Loading, CommitMonoEvent::Finished { registered_any: true }) => {
            *state = CommitMonoState::Loaded;
            CommitMonoEffect::PublishLoaded
        }
        (CommitMonoState::Loading, CommitMonoEvent::Finished { registered_any: false }) => {
            *state = CommitMonoState::Unloaded;
            CommitMonoEffect::None
        }
        _ => CommitMonoEffect::None,
    }
}

static STATE: Mutex<CommitMonoState> = Mutex::new(CommitMonoState::Unloaded);
/// Lock-free mirror of `STATE == CommitMonoState::Loaded`, published with `Release` only after
/// at least one face was registered (native) or requested (wasm32).
static LOADED: AtomicBool = AtomicBool::new(false);

/// Whether a `LATE_FONTS` URL names an optional `CommitMono` cut fetched on demand on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn is_commit_mono_url(url: &str) -> bool {
    url.contains("CommitMono")
}

/// Returns `true` when `name` matches Commit Mono (`"CommitMono"` or `"Commit Mono"`,
/// ASCII case-insensitive, ignoring surrounding whitespace and CSS quotes).
fn is_commit_mono_name(name: &str) -> bool {
    let name = name.trim().trim_matches(['"', '\'']).trim();
    name.eq_ignore_ascii_case("commitmono") || name.eq_ignore_ascii_case("commit mono")
}

/// Returns `true` when a built-in preset's primary CSS family is Commit Mono.
fn preset_is_commit_mono(family: &str) -> bool {
    family.split(',').next().is_some_and(is_commit_mono_name)
}

/// Returns `true` when `settings` selects Commit Mono for UI, code, or terminal text,
/// matching `settings::families` and `opencode_ui::terminal_font::resolve_custom`
/// single-family and preset semantics.
fn uses_commit_mono(settings: &Settings) -> bool {
    let ui_uses = if settings.ui_font_name.is_empty() {
        preset_is_commit_mono(UI_FONTS[settings.ui_font.min(UI_FONTS.len() - 1)].family)
    } else {
        is_commit_mono_name(&settings.ui_font_name)
    };
    let code_uses = if settings.code_font_name.is_empty() {
        preset_is_commit_mono(CODE_FONTS[settings.code_font.min(CODE_FONTS.len() - 1)].family)
    } else {
        is_commit_mono_name(&settings.code_font_name)
    };
    let term_uses = if settings.terminal_font_name.trim().is_empty() {
        settings.terminal_font == 0
    } else {
        is_commit_mono_name(&settings.terminal_font_name)
    };
    ui_uses || code_uses || term_uses
}

/// Returns `true` when the `Terminal font` knob resolves to Commit Mono (`0`), matching
/// `terminal_font_style` (including clamping and builds without the `knobs` feature).
fn knobs_use_commit_mono(knobs: &rune_knobs::Knobs) -> bool {
    knobs.get(&crate::terminal::TERM_FONT).round() as u8 == 0
}

#[cfg(not(target_arch = "wasm32"))]
fn load_commit_mono_faces(mut tx: Option<&mut Tx>) -> bool {
    let mut registered_any = false;
    for &bytes in crate::commit_mono_fonts() {
        let families = if let Some(tx) = tx.as_deref_mut() {
            tx.add_static_font(bytes)
        } else {
            rune::text::add_static_font(bytes)
        };
        registered_any |= !families.is_empty();
    }
    registered_any
}

#[cfg(target_arch = "wasm32")]
fn load_commit_mono_faces(_tx: Option<&mut Tx>) -> bool {
    let mut fetched_any = false;
    for &url in crate::LATE_FONTS {
        if is_commit_mono_url(url) {
            rune::web::font_url_now(url);
            fetched_any = true;
        }
    }
    fetched_any
}

/// Registers (native) or fetches on demand (`wasm32`) all bundled `CommitMono` cuts once.
fn register_commit_mono(tx: Option<&mut Tx>) {
    if LOADED.load(Ordering::Acquire) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if step(&mut state, CommitMonoEvent::Request) != CommitMonoEffect::Register {
        return;
    }
    rune::text::set_face_weights(FACE_WEIGHTS);
    let registered_any = load_commit_mono_faces(tx);
    if step(&mut state, CommitMonoEvent::Finished { registered_any })
        == CommitMonoEffect::PublishLoaded
    {
        LOADED.store(true, Ordering::Release);
    }
}

/// Ensures `CommitMono` is registered/fetched if `settings` selects it for UI, code, or terminal text.
pub(crate) fn ensure_for_settings(settings: &Settings, tx: Option<&mut Tx>) {
    if LOADED.load(Ordering::Acquire) || !uses_commit_mono(settings) {
        return;
    }
    register_commit_mono(tx);
}

/// Ensures `CommitMono` is registered/fetched if the `Terminal font` knob resolves to Commit Mono (`0`).
pub(crate) fn ensure_for_knobs(knobs: &rune_knobs::Knobs, tx: Option<&mut Tx>) {
    if LOADED.load(Ordering::Acquire) || !knobs_use_commit_mono(knobs) {
        return;
    }
    register_commit_mono(tx);
}
