//! Lightweight Shell Kernel for Rune apps (`opencode-desktop` and other embedder hosts).
//!
//! Unites four orthogonal decoupling registries so features never add fields to the host `App`
//! struct or edit central switchboards:
//! - [`StateSlots`]: tracked per-window feature state storage indexed by static [`Slot`] handles.
//! - [`OverlayStack`]: explicit state machine for modal/popover/sheet/menu/toast dismissal.
//! - [`LifecycleScheduler`]: 4-phase tick scheduler plus `setup`, `rest`, `visibility`, and `close` hooks.
//! - [`CommandRegistry`]: unified palette and `/slash` command registration.

#![forbid(unsafe_code)]

pub mod commands;
pub mod feature;
pub mod host;
pub mod overlay;
pub mod scheduler;
pub mod slots;

use std::fmt;

/// Writes a formatted diagnostic line to stderr, ignoring I/O errors so a detached or broken
/// standard error handle (such as on Windows GUI launches) never panics.
#[doc(hidden)]
#[inline]
pub fn __diag_eprintln(args: fmt::Arguments<'_>) {
    let mut out = std::io::stderr().lock();
    if std::io::Write::write_fmt(&mut out, args).is_ok() {
        std::io::Write::write_all(&mut out, b"\n").ok();
    }
}

/// Writes a diagnostic line to stderr without panicking on broken or detached standard handles.
#[macro_export]
macro_rules! diag_eprintln {
    () => {{
        ::std::io::Write::write_all(&mut ::std::io::stderr(), b"\n").ok();
    }};
    ($($arg:tt)*) => {
        $crate::__diag_eprintln(::std::format_args!($($arg)*))
    };
}

pub use commands::{CommandEntry, CommandRegistry, CommandTitle, SlashComplete};
pub use feature::Feature;
pub use host::{AppEnv, AppFeedback, AppOverlays};
pub use overlay::{
    EscapeActionFn, EscapeBand, EscapeLayer, EscapePredicateFn, KeyBand, OverlayDismissFn,
    OverlayDispatcher, OverlayEffect, OverlayEntry, OverlayEvent, OverlayKeyFn, OverlayKind,
    OverlayLayer, OverlayRegistration, OverlayRenderFn, OverlayStack, OverlayState,
};
pub use scheduler::{
    CloseFn, LifecycleScheduler, Phase, RestFn, Scheduled, SetupFn, Stage, System, SystemFn,
    VisibilityFn,
};
pub use slots::{Slot, StateSlots};

/// Shell kernel uniting every decoupling registry for host state `S`.
pub struct Kernel<S> {
    pub slots: StateSlots,
    pub overlays: OverlayStack,
    pub overlay_dispatcher: OverlayDispatcher<S>,
    pub scheduler: LifecycleScheduler<S>,
    pub commands: CommandRegistry<S>,
    features: Vec<&'static str>,
}

impl<S> Default for Kernel<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> Kernel<S> {
    /// Creates an empty kernel with no features registered.
    pub fn new() -> Self {
        Self {
            slots: StateSlots::new(),
            overlays: OverlayStack::new(),
            overlay_dispatcher: OverlayDispatcher::new(),
            scheduler: LifecycleScheduler::new(),
            commands: CommandRegistry::new(),
            features: Vec::new(),
        }
    }

    /// Starts a [`KernelBuilder`] for assembling features into a [`Kernel`].
    pub fn builder() -> KernelBuilder<S> {
        KernelBuilder::new()
    }

    /// Identifiers of all features registered into this kernel, in registration order.
    pub fn features(&self) -> &[&'static str] {
        &self.features
    }

    /// Advances the overlay stack state machine and returns effects for the shell to apply.
    pub fn step_overlay(&mut self, event: OverlayEvent) -> Vec<OverlayEffect> {
        overlay::step(&mut self.overlays, event)
    }

    /// Registers a dismiss callback invoked when overlay `id` is dismissed through the kernel.
    pub fn register_overlay_dismiss(&mut self, id: &'static str, on_dismiss: OverlayDismissFn<S>) {
        self.overlay_dispatcher.register(id, on_dismiss);
    }

    /// Approximate heap bytes owned by the kernel's own tables and registries (disjoint from
    /// per-feature state values stored inside `slots`), deduplicating shared `Arc` tables against
    /// `seen`.
    pub fn estimated_bytes(&self, seen: &mut std::collections::HashSet<usize>) -> usize {
        self.features
            .capacity()
            .saturating_mul(size_of::<&'static str>())
            .saturating_add(self.slots.estimated_bytes())
            .saturating_add(self.overlays.estimated_bytes())
            .saturating_add(self.overlay_dispatcher.estimated_bytes(seen))
            .saturating_add(self.scheduler.estimated_bytes(seen))
            .saturating_add(self.commands.estimated_bytes())
    }
}

impl<S> fmt::Debug for Kernel<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kernel")
            .field("features", &self.features)
            .field("slots", &self.slots)
            .field("overlays", &self.overlays)
            .field("overlay_dispatcher", &self.overlay_dispatcher)
            .field("scheduler", &self.scheduler)
            .field("commands", &self.commands)
            .finish()
    }
}

/// Builder for assembling features and registries into a [`Kernel`].
pub struct KernelBuilder<S> {
    kernel: Kernel<S>,
}

impl<S> Default for KernelBuilder<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> KernelBuilder<S> {
    /// Creates an empty builder.
    pub fn new() -> Self {
        Self { kernel: Kernel::new() }
    }

    /// Registers a [`Feature`] once (duplicate feature IDs are ignored).
    pub fn with_feature(&mut self, feature: &dyn Feature<S>) -> &mut Self {
        let id = feature.id();
        if self.kernel.features.contains(&id) {
            return self;
        }
        self.kernel.features.push(id);
        feature.register(self);
        self
    }

    /// Declares a named execution stage inside `stage.phase`.
    pub fn add_stage(&mut self, stage: Stage) -> &mut Self {
        self.kernel.scheduler.add_stage(stage);
        self
    }

    /// Declares multiple execution stages in order.
    pub fn add_stages(&mut self, stages: &[Stage]) -> &mut Self {
        self.kernel.scheduler.add_stages(stages);
        self
    }

    /// Registers a per-tick system targeting a declared [`Stage`], returning a [`Scheduled`]
    /// handle for chaining explicit `after` edges.
    pub fn schedule(&mut self, stage: Stage, name: &'static str, run: SystemFn<S>) -> Scheduled<'_, S> {
        self.kernel.scheduler.schedule(stage, name, run)
    }

    /// Registers a pre-built [`System`] targeting a declared [`Stage`].
    pub fn schedule_system(&mut self, system: System<S>) -> &mut Self {
        self.kernel.scheduler.schedule_system(system);
        self
    }

    /// Registers a one-time window setup hook.
    pub fn add_setup(&mut self, name: &'static str, f: SetupFn<S>) -> &mut Self {
        self.kernel.scheduler.add_setup(name, f);
        self
    }

    /// Registers an idle/rest eviction hook.
    pub fn add_rest(&mut self, name: &'static str, f: RestFn<S>) -> &mut Self {
        self.kernel.scheduler.add_rest(name, f);
        self
    }

    /// Registers a window visibility hook.
    pub fn add_visibility(&mut self, name: &'static str, f: VisibilityFn<S>) -> &mut Self {
        self.kernel.scheduler.add_visibility(name, f);
        self
    }

    /// Registers a window close hook.
    pub fn add_close(&mut self, name: &'static str, f: CloseFn<S>) -> &mut Self {
        self.kernel.scheduler.add_close(name, f);
        self
    }

    /// Registers a palette or slash command.
    pub fn add_command(&mut self, entry: CommandEntry<S>) -> &mut Self {
        self.kernel.commands.push_deferred(entry);
        self
    }

    /// Declares visual stacking layers rendered by the host in bottom-to-top order.
    pub fn add_overlay_layers(&mut self, layers: &[OverlayLayer]) -> &mut Self {
        self.kernel.overlay_dispatcher.add_layers(layers);
        self
    }

    /// Declares key-dispatch bands in execution order (first band runs first).
    pub fn add_overlay_key_bands(&mut self, bands: &[KeyBand]) -> &mut Self {
        self.kernel.overlay_dispatcher.add_key_bands(bands);
        self
    }

    /// Declares page-Escape dismissal bands in dismissal order (first band dismisses first).
    pub fn add_escape_bands(&mut self, bands: &[EscapeBand]) -> &mut Self {
        self.kernel.overlay_dispatcher.add_escape_bands(bands);
        self
    }

    /// Registers a full overlay descriptor (render, key dispatch, Escape dismiss, layer).
    pub fn register_overlay(&mut self, reg: OverlayRegistration<S>) -> &mut Self {
        self.kernel.overlay_dispatcher.register_overlay(reg);
        self
    }

    /// Registers a dismissible page Escape layer targeting a declared [`EscapeBand`].
    pub fn register_escape_layer(&mut self, layer: EscapeLayer<S>) -> &mut Self {
        self.kernel.overlay_dispatcher.register_escape_layer(layer);
        self
    }

    /// Registers a dismiss callback invoked when overlay `id` is dismissed through the kernel.
    pub fn register_overlay_dismiss(&mut self, id: &'static str, on_dismiss: OverlayDismissFn<S>) -> &mut Self {
        self.kernel.register_overlay_dismiss(id, on_dismiss);
        self
    }

    /// Registers a tracked state slot seeded with `T::default()` before the window starts.
    pub fn register_slot<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &mut Self {
        self.kernel.slots.insert(slot, T::default());
        self
    }

    /// Finalizes and validates the tick schedule, overlay dispatcher, and command registry and
    /// returns the assembled [`Kernel`].
    pub fn build(mut self) -> Kernel<S> {
        self.kernel.scheduler.resolve();
        self.kernel.overlay_dispatcher.resolve();
        self.kernel.commands.resolve();
        self.kernel
    }
}
