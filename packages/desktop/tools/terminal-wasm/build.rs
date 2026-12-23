//! Builds or locates `libghostty-vt.a` (`ReleaseSmall`) for the standalone `terminal.wasm`
//! guest, delegating to `crates/terminal/build.rs` so cache keys, directories, and
//! `GHOSTTY_VT_LIB` / `GHOSTTY_SOURCE_DIR` overrides stay identical across local and CI builds.

#![forbid(unsafe_code)]

#[allow(dead_code, unused_imports)]
#[path = "../../crates/terminal/build.rs"]
mod terminal_build;

pub(crate) fn sha256_reader(mut reader: impl std::io::Read) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    Ok(out)
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(terminal_wasm_guest)");
    println!("cargo:rustc-cfg=terminal_wasm_guest");
    println!("cargo:rerun-if-changed=build.rs");
    terminal_build::run(true, "../../crates/terminal/");
}