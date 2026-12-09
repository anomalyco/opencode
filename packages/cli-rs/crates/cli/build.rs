fn main() {
    println!("cargo::rustc-check-cfg=cfg(script)");
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_SCRIPT").is_some() {
        println!("cargo::rustc-cfg=script");
    }
    // A deeply nested plugin tree can exceed the Windows main thread's default 1 MiB stack in a debug build.
    let stack = 8 << 20;
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => println!("cargo:rustc-link-arg-bin=opencode-native=/STACK:{stack}"),
        Ok("gnu") if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") => {
            println!("cargo:rustc-link-arg-bin=opencode-native=-Wl,--stack,{stack}");
        }
        _ => {}
    }
}
