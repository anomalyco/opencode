fn main() {
    println!("cargo:rerun-if-env-changed=OPENCODE_CLIENT_CORE");
    println!("cargo:rustc-check-cfg=cfg(opencode_client_core)");
    if std::env::var_os("OPENCODE_CLIENT_CORE").is_some_and(|value| !value.is_empty() && value != "0") {
        println!("cargo:rustc-cfg=opencode_client_core");
    }
}
