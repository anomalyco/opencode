//! Builds or locates `libghostty-vt.a` (`ReleaseSmall`) for the standalone `terminal.wasm`
//! guest, delegating to `crates/terminal/build.rs` so cache keys, directories, and
//! `GHOSTTY_VT_LIB` / `GHOSTTY_SOURCE_DIR` overrides stay identical across local and CI builds.

#![forbid(unsafe_code)]

#[allow(dead_code, unused_imports)]
#[path = "../../crates/terminal/build.rs"]
mod terminal_build;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(terminal_wasm_guest)");
    println!("cargo:rustc-cfg=terminal_wasm_guest");
    println!("cargo:rerun-if-changed=build.rs");
    terminal_build::run(true, "../../crates/terminal/");
}