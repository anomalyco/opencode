//! Debug-only crash drill helpers for verifying `last_exit` hooks on a scratch root.
#![forbid(unsafe_code)]

#[cfg(debug_assertions)]
use std::path::PathBuf;
#[cfg(debug_assertions)]
use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(debug_assertions)]
static MAIN_DRILL_PENDING: AtomicU8 = AtomicU8::new(0);

/// Triggers a pending debug crash-drill main-thread panic on the UI thread when armed.
pub fn poll_debug_drill() {
    #[cfg(debug_assertions)]
    if MAIN_DRILL_PENDING.swap(0, Ordering::AcqRel) == 1 {
        panic!("crash-drill main panic");
    }
}

/// Proof-only crash drill on a scratch root: triple-gated by `#[cfg(debug_assertions)]`,
/// `build_channel() == "local"`, and `dirs::rooted()`.
#[cfg(debug_assertions)]
pub(super) fn maybe_start_drill() {
    if crate::updater::build_channel() != "local" || !crate::dirs::rooted() {
        return;
    }
    #[allow(clippy::disallowed_methods)]
    let Some(kind) = std::env::var("OPENCODE_RUNE_CRASH_DRILL").ok() else { return };
    let Some(root) = std::env::var_os("RUNE_DIRS_ROOT").map(PathBuf::from) else { return };
    let stack_bytes = if kind == "stack-commit" { 8 << 20 } else { 1 << 20 };
    let go = root.join("drill.go");
    std::thread::Builder::new()
        .name("crash-drill".into())
        .stack_size(stack_bytes)
        .spawn(move || {
            super::os::wait_drill_go(&go);
            match kind.as_str() {
                "heap" => {
                    let mut v = Vec::<u8>::new();
                    v.reserve_exact(16 << 20);
                    std::hint::black_box(&mut v);
                }
                "stack-commit" | "stack-overflow" => {
                    #[inline(never)]
                    fn grow(depth: usize) -> u8 {
                        let mut page = [depth as u8; 4096];
                        let inner = if depth == 0 { 0 } else { grow(depth - 1) };
                        page[depth & 4095] = page[depth & 4095].wrapping_add(inner);
                        std::hint::black_box(&mut page)[0]
                    }
                    std::hint::black_box(grow(4096));
                }
                "panic-main" => MAIN_DRILL_PENDING.store(1, Ordering::Release),
                "access-violation" => super::os::raise_access_violation(),
                "panic-caught" => {
                    std::panic::catch_unwind(|| panic!("caught background drill panic")).ok();
                    std::fs::write(root.join("drill.caught"), "ok").ok();
                }
                _ => {}
            }
        })
        .ok();
}
