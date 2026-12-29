//! Settings › Appearance › Text rendering: every way Rune can rasterise text, picked live, so the
//! team can compare them on the same screen. Each choice names a [`FontSmoothing`]; one this
//! machine can't draw shows disabled with its reason. Which mode the windows draw is a state
//! machine ([`Rendering`]): the saved choice, applied as is or fallen back with a reason, and
//! moved again when the renderer reports what it can do (a GPU that can't build the outline
//! shader, say). Each pick says which it is in a toast, so a screenshot names its renderer, and
//! the palette's Cycle text rendering steps through every choice that draws.

#![forbid(unsafe_code)]

use rune::machine::Effects;
use rune::{FontSmoothing, SmoothingSupport, Tx};

pub use opencode_feature_settings::{HardwareGpu, TextRenderer};

pub(crate) use super::adapter::text_rendering_note_renderer as note_renderer;
pub use super::adapter::text_rendering_poll as poll;
use super::host::{self, AppearanceHost};

/// Which mode the windows draw for the saved choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rendering {
    /// Nothing applied yet: the first poll applies the saved choice.
    #[default]
    Unapplied,
    /// A GPU-only choice is waiting for the window's renderer tier to settle (for example during
    /// CPU-first boot); draws [`TextRenderer::default_mode`] without logging a fallback or
    /// overwriting the saved choice.
    PendingGpu { choice: TextRenderer },
    /// The choice draws as named.
    Applied { choice: TextRenderer, mode: FontSmoothing },
    /// It draws `mode` instead, for `reason`: what the choice falls back to here.
    FellBack { choice: TextRenderer, mode: FontSmoothing, reason: &'static str },
}

#[derive(Clone, Copy, Debug)]
pub enum RenderingEvent {
    /// The user picked a choice (Settings, the palette).
    Pick { choice: TextRenderer, hardware_gpu: HardwareGpu },
    /// A frame, with the saved choice and current GPU readiness: what this window can draw may
    /// have changed.
    Poll { choice: TextRenderer, hardware_gpu: HardwareGpu },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenderingEffect {
    /// Toast "Text rendering: …".
    Announce(String),
    /// Log that the choice fell back, and why.
    Log(String),
}

impl Rendering {
    pub fn mode(self) -> FontSmoothing {
        match self {
            Rendering::Unapplied | Rendering::PendingGpu { .. } => TextRenderer::default_mode(),
            Rendering::Applied { mode, .. } | Rendering::FellBack { mode, .. } => mode,
        }
    }

    pub fn step(&mut self, event: RenderingEvent) -> Effects<RenderingEffect> {
        let (choice, hardware_gpu, picked) = match event {
            RenderingEvent::Pick { choice, hardware_gpu } => (choice, hardware_gpu, true),
            RenderingEvent::Poll { choice, hardware_gpu } => (choice, hardware_gpu, false),
        };
        let next = resolve(choice, hardware_gpu);
        let changed = next != *self;
        *self = next;
        let mut effects = Effects::none();
        if picked {
            let text = match next {
                Rendering::FellBack { reason, .. } => [choice.label(), " (", reason, ")"].concat(),
                _ => choice.label().to_owned(),
            };
            effects.push(RenderingEffect::Announce(text));
        }
        if changed && let Rendering::FellBack { mode, reason, .. } = next {
            effects.push(RenderingEffect::Log(format!("text rendering: {} draws as {mode:?}: {reason}", choice.name())));
        }
        effects
    }
}

fn resolve(choice: TextRenderer, hardware_gpu: HardwareGpu) -> Rendering {
    if choice == TextRenderer::Slug && hardware_gpu == HardwareGpu::Pending {
        return Rendering::PendingGpu { choice };
    }
    match (choice.mode(), choice.support(hardware_gpu)) {
        (Some(mode), SmoothingSupport::Yes) => Rendering::Applied { choice, mode },
        (Some(mode), SmoothingSupport::Fallback(reason)) => Rendering::FellBack { choice, mode, reason },
        (_, SmoothingSupport::No(reason) | SmoothingSupport::Fallback(reason)) => Rendering::FellBack { choice, mode: TextRenderer::default_mode(), reason },
        (_, _) => Rendering::FellBack { choice, mode: TextRenderer::default_mode(), reason: "" },
    }
}

/// Effective [`FontSmoothing`] for `choice` and `hardware_gpu`, honoring the `--font-smoothing`
/// override when set and keeping GPU-only modes gated until `hardware_gpu` is ready.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn effective_mode(choice: TextRenderer, hardware_gpu: HardwareGpu) -> FontSmoothing {
    match measured() {
        Some((mode, _)) => mode,
        None => resolve(choice, hardware_gpu).mode(),
    }
}

/// Draws this window's text as Appearance › Text rendering says; Rune redraws only when the
/// mode changes. Returns `true` when the resolved [`Rendering`] state changed.
pub(super) fn poll_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    // Every poll comes here: the state is written only when the choice resolves differently.
    let choice = host.settings().text_renderer;
    let hardware_gpu = host.hardware_gpu();
    let changed = resolve(choice, hardware_gpu) != host.text_rendering();
    if changed {
        let effects = host.text_rendering_mut().step(RenderingEvent::Poll { choice, hardware_gpu });
        apply_rendering(host, effects);
    }
    let (mode, name) = match measured() {
        Some(forced) => forced,
        None => (host.text_rendering().mode(), host.settings().text_renderer.name()),
    };
    host.trace_text_renderer(name);
    tx.set_font_smoothing(mode);
    changed
}

/// `--font-smoothing <mode>`, for the launch bench only: the run draws with that mode whatever
/// Text rendering says, including `original`, the CPU outline rasteriser Windows drew with before
/// DirectWrite (`FontSmoothing::Off`), which the picker doesn't offer.
fn measured() -> Option<(FontSmoothing, &'static str)> {
    static FORCED: std::sync::OnceLock<Option<(FontSmoothing, &'static str)>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        Some(match super::cli_arg("--font-smoothing")?.as_str() {
            "original" => (FontSmoothing::Off, "original"),
            "classic" => (FontSmoothing::DirectWrite, "classic"),
            "windfoil-chromium" => (FontSmoothing::WindfoilChromium, "windfoil-chromium"),
            "windfoil" => (FontSmoothing::Windfoil, "windfoil"),
            _ => return None,
        })
    })
}

/// Saves Text rendering and says which it is in a toast; [`poll`] redraws with it.
/// Rejects choices this window cannot draw (such as Slug without a settled hardware GPU) without
/// persisting them, while leaving any previously saved choice intact across startup.
pub(super) fn set_text_renderer_host(host: &mut dyn AppearanceHost, r: TextRenderer) {
    let hardware_gpu = host.hardware_gpu();
    if let SmoothingSupport::No(reason) = r.support(hardware_gpu) {
        let text = if reason.is_empty() {
            r.label().to_owned()
        } else {
            [r.label(), " (", reason, ")"].concat()
        };
        host.announce_text_renderer(opencode_i18n::t!("rune.textRendering.toast", name = text));
        return;
    }
    host::change_settings(host, |s| s.text_renderer = r);
    let effects = host.text_rendering_mut().step(RenderingEvent::Pick { choice: r, hardware_gpu });
    apply_rendering(host, effects);
}

fn apply_rendering(host: &mut dyn AppearanceHost, effects: Effects<RenderingEffect>) {
    for e in effects {
        match e {
            RenderingEffect::Announce(name) => {
                host.announce_text_renderer(opencode_i18n::t!("rune.textRendering.toast", name = name));
            }
            RenderingEffect::Log(line) => eprintln!("{line}"),
        }
    }
}
