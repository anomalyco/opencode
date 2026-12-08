//! OpenCode (Rune) as a library, for a packaged Windows build: `opencode-desktop.exe` there is
//! the thin exe of `apps/desktop-thin`, which loads this library from beside itself and calls
//! [`opencode_desktop_run`]. Why, with the numbers: `apps/desktop-thin/src/main.rs`.
//!
//! It is `apps/desktop/src/main.rs` with an export in place of `main`: the same allocator over
//! the same app (`opencode_desktop`), built with the same profile, so the code a launch runs is
//! the code of the one-file exe that `cargo run` and the other platforms build.
#![cfg(windows)]

/// Counts each thread's allocations for the frame diagnostics and the benchmarks, over the
/// Windows system heap (`SegmentHeap` via `<heapType>SegmentHeap</heapType>` in
/// `apps/desktop/assets/windows/app.manifest`, merged in #2685 and embedded by
/// `apps/desktop-thin/build.rs` into the host `opencode-desktop.exe` that loads this DLL, so the
/// process heap is `SegmentHeap`, `sig=0xddeeddee` — matching `apps/desktop/src/main.rs`).
///
/// Escape hatch: re-add `mimalloc` in `apps/desktop-library/Cargo.toml` (and `apps/desktop/Cargo.toml`)
/// and swap `std::alloc::System` back to `mimalloc::MiMalloc` here and in `apps/desktop/src/main.rs`.
#[global_allocator]
static ALLOC: procwatch::alloc::Counting<opencode_desktop::OomGuard<std::alloc::System>> =
    procwatch::alloc::Counting::new(opencode_desktop::OomGuard(std::alloc::System));

/// Runs the app on the calling thread, which must be the process's first; returns when the app
/// does (most exits end the process from inside).
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn opencode_desktop_run() -> i32 {
    opencode_desktop::run_native();
    0
}
