//! Explicit state machine and binary/ABI validation for lazy browser `terminal.wasm` loading.

#![forbid(unsafe_code)]

/// Default relative filename staged beside `app.js` by `scripts/web.ps1`.
pub(crate) const TERMINAL_WASM_FILE: &str = "terminal.wasm";
/// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
pub(crate) const MIN_WASM_BYTES: usize = 8;
/// Defensive upper bound for fetched `terminal.wasm` (8 MiB).
pub(crate) const MAX_WASM_BYTES: usize = 8 * 1024 * 1024;
/// WebAssembly binary magic header (`\0asm`).
pub(crate) const WASM_MAGIC: [u8; 4] = *b"\0asm";

/// Bitmask covering all 29 required exported functions plus exported `"memory"` (30 bits total).
pub(crate) const ALL_EXPORTS_MASK: u32 = (1 << 30) - 1;

/// Validates the WebAssembly binary magic prefix (`\0asm`) and size bounds before compiling.
pub(crate) fn is_valid_wasm_header(bytes: &[u8]) -> bool {
    bytes.len() >= MIN_WASM_BYTES
        && bytes.len() <= MAX_WASM_BYTES
        && bytes.starts_with(&WASM_MAGIC)
}

/// Returns the bit for one required export of `terminal.wasm`, or `0` if unrelated.
pub(crate) fn required_export_bit(name: &str, kind: &str) -> u32 {
    match (name, kind) {
        ("memory", "memory") => 1 << 0,
        ("alloc", "function") => 1 << 1,
        ("dealloc", "function") => 1 << 2,
        ("out_ptr", "function") => 1 << 3,
        ("term_new", "function") => 1 << 4,
        ("term_free", "function") => 1 << 5,
        ("term_set_theme", "function") => 1 << 6,
        ("term_color_scheme_report", "function") => 1 << 7,
        ("term_vt_write", "function") => 1 << 8,
        ("term_take_pty_writes", "function") => 1 << 9,
        ("term_take_events", "function") => 1 << 10,
        ("term_render_held", "function") => 1 << 11,
        ("term_clear_render_hold", "function") => 1 << 12,
        ("term_resize", "function") => 1 << 13,
        ("term_reset_mouse", "function") => 1 << 14,
        ("term_clear_scrollback", "function") => 1 << 15,
        ("term_trim_cache", "function") => 1 << 16,
        ("term_scroll", "function") => 1 << 17,
        ("term_select", "function") => 1 << 18,
        ("term_selected_text", "function") => 1 << 19,
        ("term_selected_html", "function") => 1 << 20,
        ("term_hyperlink_at", "function") => 1 << 21,
        ("term_mode_enabled", "function") => 1 << 22,
        ("term_find", "function") => 1 << 23,
        ("term_find_step", "function") => 1 << 24,
        ("term_encode_key", "function") => 1 << 25,
        ("term_encode_mouse", "function") => 1 << 26,
        ("term_encode_paste", "function") => 1 << 27,
        ("term_serialize_vt", "function") => 1 << 28,
        ("term_snapshot", "function") => 1 << 29,
        _ => 0,
    }
}

/// Pre-worker inbound WebSocket frame cap while waiting for lazy `terminal.wasm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameCap {
    Bounded { bytes: usize },
    Overflowed,
    Unbounded,
}

impl Default for FrameCap {
    fn default() -> Self {
        Self::Bounded { bytes: 0 }
    }
}

/// Coarse status observed by terminal attach tasks without triggering a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadStatus {
    Loading,
    Ready,
    Failed,
}

/// Explicit lifecycle state for browser `terminal.wasm` fetching and compilation.
#[derive(Debug, Default)]
pub(crate) enum ModuleState<M> {
    #[default]
    Unloaded,
    Loading {
        attempt: u64,
    },
    Ready(M),
    Failed,
}

/// Inputs to [`ModuleMachine::step`].
pub(crate) enum ModuleEvent<M> {
    /// Explicit session-open or user-retry request (`Unloaded | Failed -> Loading`).
    Request,
    Loaded { attempt: u64, module: M },
    LoadFailed { attempt: u64 },
}

/// Side effect returned by [`ModuleMachine::step`] to execute outside any `RefCell` borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEffect {
    StartFetch { attempt: u64 },
    NotifyWaiters,
}

/// Pure explicit state machine owning `terminal.wasm` load state and monotonic attempt IDs.
#[derive(Debug)]
pub(crate) struct ModuleMachine<M> {
    state: ModuleState<M>,
    next_attempt: u64,
}

impl<M> Default for ModuleMachine<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> ModuleMachine<M> {
    pub(crate) const fn new() -> Self {
        Self { state: ModuleState::Unloaded, next_attempt: 0 }
    }

    pub(crate) fn ready_module(&self) -> Option<&M> {
        match &self.state {
            ModuleState::Ready(module) => Some(module),
            ModuleState::Unloaded | ModuleState::Loading { .. } | ModuleState::Failed => None,
        }
    }

    pub(crate) fn status(&self) -> LoadStatus {
        match self.state {
            ModuleState::Ready(_) => LoadStatus::Ready,
            ModuleState::Failed => LoadStatus::Failed,
            ModuleState::Unloaded | ModuleState::Loading { .. } => LoadStatus::Loading,
        }
    }

    fn alloc_attempt(&mut self) -> u64 {
        self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
        self.next_attempt
    }

    pub(crate) fn step(&mut self, event: ModuleEvent<M>) -> Option<ModuleEffect> {
        match event {
            ModuleEvent::Request => match self.state {
                ModuleState::Unloaded | ModuleState::Failed => {
                    let attempt = self.alloc_attempt();
                    self.state = ModuleState::Loading { attempt };
                    Some(ModuleEffect::StartFetch { attempt })
                }
                ModuleState::Loading { .. } | ModuleState::Ready(_) => None,
            },
            ModuleEvent::Loaded { attempt, module } => match self.state {
                ModuleState::Loading { attempt: cur } if cur == attempt => {
                    self.state = ModuleState::Ready(module);
                    Some(ModuleEffect::NotifyWaiters)
                }
                ModuleState::Unloaded
                | ModuleState::Loading { .. }
                | ModuleState::Ready(_)
                | ModuleState::Failed => None,
            },
            ModuleEvent::LoadFailed { attempt } => match self.state {
                ModuleState::Loading { attempt: cur } if cur == attempt => {
                    self.state = ModuleState::Failed;
                    Some(ModuleEffect::NotifyWaiters)
                }
                ModuleState::Unloaded
                | ModuleState::Loading { .. }
                | ModuleState::Ready(_)
                | ModuleState::Failed => None,
            },
        }
    }
}