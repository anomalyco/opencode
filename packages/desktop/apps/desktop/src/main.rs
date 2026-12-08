//! Thin native binary entrypoint for OpenCode (Rune) Desktop.
//!
//! All shared application logic lives in [`opencode_desktop`] (`src/lib.rs`) so both the native
//! desktop binary and `apps/web` (`wasm32`) compile the same library target without manifest
//! duplication.

/// Counts each thread's allocations for the frame diagnostics and the benchmarks, over the
/// Windows system heap (`SegmentHeap` via `<heapType>SegmentHeap</heapType>` in
/// `apps/desktop/assets/windows/app.manifest`, merged in #2685). Both `apps/desktop/build.rs`
/// (standalone `opencode-desktop.exe`) and `apps/desktop-thin/build.rs` (packaged
/// `opencode-desktop.exe` hosting `opencode-desktop.dll`) embed that manifest, so every Windows
/// desktop entrypoint gets `SegmentHeap` (`sig=0xddeeddee`) and decommits individual 4 KiB pages
/// inside fragmented subsegments instead of pinning whole 64 KiB / 512 KiB / 4 MiB mimalloc slices.
///
/// Escape hatch: re-add `mimalloc` on Windows in `apps/desktop/Cargo.toml` and
/// `apps/desktop-library/Cargo.toml` and swap `std::alloc::System` back to `mimalloc::MiMalloc`
/// here and in `apps/desktop-library/src/lib.rs` (leaving `app.manifest` intact for OS heaps).
#[cfg(all(target_os = "windows", not(code_layers)))]
#[global_allocator]
static ALLOC: procwatch::alloc::Counting<opencode_desktop::OomGuard<std::alloc::System>> =
    procwatch::alloc::Counting::new(opencode_desktop::OomGuard(std::alloc::System));

/// Counts each thread's allocations for the frame diagnostics and the benchmarks, over mimalloc
/// on macOS and Linux (only Windows ships `SegmentHeap`).
#[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows"), not(code_layers)))]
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
