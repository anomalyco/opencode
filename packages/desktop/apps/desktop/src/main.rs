//! Thin native binary entrypoint for OpenCode (Rune) Desktop.
//!
//! All shared application logic lives in [`opencode_desktop`] (`src/lib.rs`) so both the native
//! desktop binary and `apps/web` (`wasm32`) compile the same library target without manifest
//! duplication.

/// Counts each thread's allocations for the frame diagnostics and the benchmarks, over the OS
/// system heap:
/// - Windows: `SegmentHeap` via `<heapType>SegmentHeap</heapType>` in
///   `apps/desktop/assets/windows/app.manifest` (#2685). Both `apps/desktop/build.rs` (standalone
///   `opencode-desktop.exe`) and `apps/desktop-thin/build.rs` (packaged `opencode-desktop.exe`
///   hosting `opencode-desktop.dll`) embed that manifest, so every Windows desktop entrypoint gets
///   `SegmentHeap` (`sig=0xddeeddee`) and decommits individual 4 KiB pages.
/// - macOS: `libmalloc` / `xzone_malloc`, unifying Rust with AppKit/CoreText/Metal on one heap
///   with 16 KiB `MADV_FREE_REUSABLE` scavenging instead of pinning whole 64 KiB / 512 KiB / 4 MiB
///   mimalloc slices. Multi-library `code_layers` bundles mirror this in `apps/desktop/layers/base.rs`.
///
/// Escape hatch: re-add `mimalloc` for the target in `apps/desktop/Cargo.toml` (and
/// `apps/desktop-library/Cargo.toml` on Windows, or `apps/desktop/layers/{base.rs,layers.txt}` and
/// `apps/desktop/scripts/layers.py` on macOS) and swap `std::alloc::System` back to
/// `mimalloc::MiMalloc`.
#[cfg(all(any(target_os = "windows", target_os = "macos"), not(code_layers)))]
#[global_allocator]
static ALLOC: procwatch::alloc::Counting<opencode_desktop::OomGuard<std::alloc::System>> =
    procwatch::alloc::Counting::new(opencode_desktop::OomGuard(std::alloc::System));

/// Counts each thread's allocations for the frame diagnostics and the benchmarks, over mimalloc
/// on Linux (Windows uses `SegmentHeap` and macOS uses `libmalloc` / `xzone_malloc`).
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos")),
    not(code_layers),
))]
#[global_allocator]
static ALLOC: procwatch::alloc::Counting<opencode_desktop::OomGuard<mimalloc::MiMalloc>> =
    procwatch::alloc::Counting::new(opencode_desktop::OomGuard(mimalloc::MiMalloc));

// A macOS build with its code as several libraries (`apps/desktop/layers/layers.txt`): naming them
// makes the exe link them, and the allocator above is the lowest library's (`layers/base.rs`).
#[cfg(code_layers)]
include!("../layers/gen/all.rs");

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    #[cfg(code_layers)]
    opencode_layer_base::on_alloc_failure(opencode_desktop::alloc_failed);
    opencode_desktop::run_native();
}

#[cfg(target_arch = "wasm32")]
fn main() {}
