#![forbid(unsafe_code)]

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(use_rune_sha)");
    println!("cargo::rustc-cfg=use_rune_sha");
}
