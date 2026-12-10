//! `cfg(script)`: the `script` feature. Code that runs the script carrier is behind this cfg.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(script)");
    if std::env::var_os("CARGO_FEATURE_SCRIPT").is_some() {
        println!("cargo::rustc-cfg=script");
    }
}
