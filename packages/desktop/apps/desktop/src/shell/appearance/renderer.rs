//! Launch renderer resolution (`--renderer`, `RUNE_CPU_FIRST`, saved `settings.renderer`),
//! `wasm32` `globalThis.RUNE_CPU_FIRST` parity, and crash-safe GPU startup recovery.

use std::sync::OnceLock;

use opencode_feature_settings::{Renderer, RendererOverride};

/// Explicit `--renderer auto|gpu|cpu` (or `--renderer=...`) CLI override, last flag wins.
pub fn explicit_renderer_arg() -> Option<Renderer> {
    let args = rune::extra_args();
    args.iter().enumerate().rev().find_map(|(i, arg)| {
        let raw = if arg == "--renderer" {
            args.get(i + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--renderer=")
        }?;
        Renderer::parse_flag(raw)
    })
}

/// Recognized `RUNE_CPU_FIRST` override active for this session, cached once at launch
/// (matching Rune's `CpuFirst::parse_env`: process env on desktop, `globalThis.RUNE_CPU_FIRST`
/// on web).
fn env_renderer_override() -> Option<Renderer> {
    static OVERRIDE: OnceLock<Option<Renderer>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        let raw = std::env::var_os("RUNE_CPU_FIRST").and_then(|v| v.into_string().ok());
        #[cfg(target_arch = "wasm32")]
        let raw = js_sys::Reflect::get(&js_sys::global(), &"RUNE_CPU_FIRST".into())
            .ok()
            .and_then(|v| v.as_string());
        raw.as_deref().and_then(Renderer::from_cpu_first_env)
    })
}

/// Active session override from `RUNE_CPU_FIRST` or `--renderer` (`RUNE_CPU_FIRST` takes
/// precedence, matching Rune's `CpuFirst::resolve`).
pub fn renderer_override() -> Option<RendererOverride> {
    env_renderer_override()
        .map(RendererOverride::Env)
        .or_else(|| explicit_renderer_arg().map(RendererOverride::Flag))
}

/// The renderer preference resolved once at launch: `--renderer auto|gpu|cpu` when passed,
/// otherwise the saved setting (defaulting to [`Renderer::Auto`] in fixture, demo, and non-live
/// headless runs). Cached in a [`OnceLock`] so Settings can compare against what this session
/// launched with and offer an inline restart action.
///
/// When a real attended launch resolves to a saved [`Renderer::Gpu`] (`CpuFirst::Off`), an
/// explicit startup probe guard (`gpu_probe`) protects against machines with no usable Metal or
/// Vulkan GPU: if the previous saved-GPU launch exited before drawing frame 1, this launch
/// automatically recovers to [`Renderer::Auto`] and persists the reset before clearing the guard.
pub fn launch_renderer() -> Renderer {
    static LAUNCH: OnceLock<Renderer> = OnceLock::new();
    *LAUNCH.get_or_init(|| {
        crate::init_features();
        if let Some(renderer) = explicit_renderer_arg() {
            return renderer;
        }
        if crate::arg("--fixture").is_some()
            || crate::demo::requested()
            || (crate::headless() && !crate::flag("--live") && !crate::launch::deferred())
        {
            return Renderer::default();
        }
        let saved = crate::settings::load().renderer;
        #[cfg(not(target_arch = "wasm32"))]
        if saved == Renderer::Gpu && env_renderer_override().is_none() && crate::attended() {
            return gpu_probe::on_launch_saved_gpu();
        }
        saved
    })
}

/// Effective renderer driving this launch after applying `RUNE_CPU_FIRST` over [`launch_renderer`].
#[cfg(any(target_os = "macos", target_arch = "wasm32"))]
pub fn effective_launch_renderer() -> Renderer {
    env_renderer_override().unwrap_or_else(launch_renderer)
}

/// Rune's [`rune::CpuFirst`] startup policy for this launch, derived from [`launch_renderer`].
pub fn launch_cpu_first() -> rune::CpuFirst {
    launch_renderer().cpu_first()
}

/// Marks that the first window frame drew cleanly, clearing an armed GPU startup probe guard
/// (and finalizing a recovered `Auto` reset once storage is ready).
pub fn confirm_renderer_frame() {
    #[cfg(not(target_arch = "wasm32"))]
    gpu_probe::confirm_first_frame();
}

/// Finalizes a recovered `Auto` reset once backing storage finishes joining, flushing the reset
/// durably before removing the stale GPU startup probe marker.
pub fn poll_renderer_recovery() {
    #[cfg(not(target_arch = "wasm32"))]
    gpu_probe::poll_recovered();
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_probe {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU8, Ordering};

    use opencode_feature_settings::Renderer;

    /// Tiny marker file in `dirs::data()` armed before opening a saved `Renderer::Gpu` window and
    /// removed as soon as frame 1 draws cleanly (or after a recovered `Auto` reset is confirmed
    /// flushed on disk).
    const MARKER: &str = "renderer-gpu-probe";

    /// Explicit startup-probe state machine guarding saved `Renderer::Gpu` (`CpuFirst::Off`)
    /// launches against unrecoverable GPU initialization failures on GPU-less machines.
    #[repr(u8)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum State {
        /// Not launched from a saved `Renderer::Gpu` preference (or arming fell back to `Auto`).
        #[default]
        Inactive = 0,
        /// Marker written to disk; cleared once frame 1 draws cleanly.
        Armed = 1,
        /// Previous saved `Renderer::Gpu` launch died before frame 1; fell back to `Auto` and
        /// keeping the marker on disk until the reset flushes durably to storage.
        Recovered = 2,
        /// Synchronously flushing the recovered `Auto` reset to on-disk storage.
        FlushingRecovery = 3,
        /// Flush of the recovered `Auto` reset timed out or reported write trouble; marker stays
        /// on disk so the next launch still recovers cleanly without spinning on the UI thread.
        RecoveryUnconfirmed = 4,
        /// Frame 1 drew cleanly (or recovered reset flushed durably) and the marker was removed.
        Cleared = 5,
    }

    impl State {
        const fn from_u8(v: u8) -> Self {
            match v {
                1 => Self::Armed,
                2 => Self::Recovered,
                3 => Self::FlushingRecovery,
                4 => Self::RecoveryUnconfirmed,
                5 => Self::Cleared,
                _ => Self::Inactive,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        LaunchSavedGpu { previous_marker_present: bool },
        ArmFailed,
        FirstFrameDrawn,
        BeginRecoveryFlush,
        RecoveryFlushSucceeded,
        RecoveryFlushFailed,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Effect {
        None,
        ArmMarker,
        RecoverToAuto,
        FlushRecovery,
        ClearMarker,
    }

    fn step(state: &mut State, event: Event) -> Effect {
        match (*state, event) {
            (
                State::Inactive,
                Event::LaunchSavedGpu {
                    previous_marker_present: false,
                },
            ) => {
                *state = State::Armed;
                Effect::ArmMarker
            }
            (
                State::Inactive,
                Event::LaunchSavedGpu {
                    previous_marker_present: true,
                },
            ) => {
                *state = State::Recovered;
                Effect::RecoverToAuto
            }
            (State::Armed, Event::ArmFailed) => {
                *state = State::Inactive;
                Effect::None
            }
            (State::Armed, Event::FirstFrameDrawn) => {
                *state = State::Cleared;
                Effect::ClearMarker
            }
            (State::Recovered, Event::BeginRecoveryFlush) => {
                *state = State::FlushingRecovery;
                Effect::FlushRecovery
            }
            (State::FlushingRecovery, Event::RecoveryFlushSucceeded) => {
                *state = State::Cleared;
                Effect::ClearMarker
            }
            (State::FlushingRecovery, Event::RecoveryFlushFailed) => {
                *state = State::RecoveryUnconfirmed;
                Effect::None
            }
            _ => Effect::None,
        }
    }

    static PROBE: AtomicU8 = AtomicU8::new(State::Inactive as u8);

    fn marker_path() -> Option<PathBuf> {
        crate::dirs::data().map(|d| d.join(MARKER))
    }

    fn marker_exists() -> bool {
        marker_path().is_some_and(|p| std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()))
    }

    fn write_marker() -> bool {
        let Some(path) = marker_path() else {
            return false;
        };
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return false;
        }
        // `create_new(true)` uses O_CREAT|O_EXCL so an existing symlink is never followed.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .is_ok()
    }

    fn remove_marker() {
        if let Some(path) = marker_path() {
            drop(std::fs::remove_file(&path));
        }
    }

    pub(super) fn on_launch_saved_gpu() -> Renderer {
        let previous_marker_present = marker_exists();
        let mut state = State::from_u8(PROBE.load(Ordering::Acquire));
        let effect = step(
            &mut state,
            Event::LaunchSavedGpu {
                previous_marker_present,
            },
        );
        PROBE.store(state as u8, Ordering::Release);
        match effect {
            Effect::ArmMarker => {
                if write_marker() {
                    Renderer::Gpu
                } else {
                    let mut failed = state;
                    let _arm_effect = step(&mut failed, Event::ArmFailed);
                    debug_assert_eq!(_arm_effect, Effect::None);
                    PROBE.store(failed as u8, Ordering::Release);
                    eprintln!(
                        "renderer: could not arm GPU startup guard; falling back to Automatic"
                    );
                    Renderer::Auto
                }
            }
            Effect::RecoverToAuto => {
                // Keep the marker on disk until the `Auto` reset is confirmed flushed to on-disk
                // storage (`poll_recovered`), so an early exit or failed flush cannot leave `GPU`
                // saved with no guard.
                let mut saved = crate::settings::load();
                saved.renderer = Renderer::Auto;
                crate::settings::save(&saved);
                eprintln!(
                    "renderer: previous GPU launch did not reach frame 1; fell back to Automatic"
                );
                Renderer::Auto
            }
            Effect::None | Effect::FlushRecovery | Effect::ClearMarker => Renderer::Gpu,
        }
    }

    pub(super) fn confirm_first_frame() {
        match State::from_u8(PROBE.load(Ordering::Acquire)) {
            State::Armed => {
                let mut next = State::Armed;
                let effect = step(&mut next, Event::FirstFrameDrawn);
                if PROBE
                    .compare_exchange(
                        State::Armed as u8,
                        next as u8,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                    && effect == Effect::ClearMarker
                {
                    remove_marker();
                }
            }
            State::Recovered => poll_recovered(),
            State::Inactive
            | State::FlushingRecovery
            | State::RecoveryUnconfirmed
            | State::Cleared => {}
        }
    }

    pub(super) fn poll_recovered() {
        if State::from_u8(PROBE.load(Ordering::Acquire)) != State::Recovered {
            return;
        }
        if !crate::storage::on_disk() || !crate::storage::boot_writes_drained() {
            return;
        }
        let mut flushing = State::Recovered;
        if step(&mut flushing, Event::BeginRecoveryFlush) != Effect::FlushRecovery {
            return;
        }
        if PROBE
            .compare_exchange(
                State::Recovered as u8,
                flushing as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let confirmed = crate::storage::flush_confirmed(opencode_storage::FlushReason::Close);
        let mut next = flushing;
        let finish_effect = step(
            &mut next,
            if confirmed {
                Event::RecoveryFlushSucceeded
            } else {
                Event::RecoveryFlushFailed
            },
        );
        PROBE.store(next as u8, Ordering::Release);
        if finish_effect == Effect::ClearMarker {
            remove_marker();
        } else {
            eprintln!(
                "renderer: could not confirm Automatic reset on disk; keeping GPU startup guard"
            );
        }
    }
}
