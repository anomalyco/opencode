//! The proxy the panes reach the internet through, as Chromium's own switches.
//!
//! The browser process strips every proxy switch off its command line before CEF reads it, because
//! on Windows an outside `GetCommandLineW()` passes straight through (`cef_runtime.rs`). The one
//! the app means travels in the environment instead and goes back on afterwards, so a pane is on
//! the same proxy as the rest of the app and never falls back to the operating system's — which on
//! a machine that names none means going direct and resolving every host name there.

/// The `--proxy-server` and `--proxy-bypass-list` the app set, or `None` to leave the panes on
/// whatever proxy the operating system names.
pub fn switches() -> Option<(String, String)> {
    let server = std::env::var("OPENCODE_BROWSER_PROXY").ok().filter(|server| usable(server))?;
    let bypass = std::env::var("OPENCODE_BROWSER_PROXY_BYPASS").unwrap_or_default();
    // Chromium reads this one as a list, so only its own separator and host characters belong in it.
    let bypass = bypass.split(';').map(str::trim).filter(|host| clean(host)).collect::<Vec<_>>();
    Some((server, bypass.join(";")))
}

/// A switch value carries an address and nothing else, in one of the three protocols the app
/// offers. A user name and password cannot go in a Chromium switch, so an address that still has
/// one is treated as not meant for this.
fn usable(server: &str) -> bool {
    let Some((scheme, rest)) = server.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https" | "socks5") && clean(rest) && !rest.contains(['@', '/'])
}

/// No separator, no quoting and no whitespace: a switch value reaches Chromium as it is written.
fn clean(value: &str) -> bool {
    !value.is_empty()
        && !value.contains([';', ',', '"', '\''])
        && !value.contains(char::is_whitespace)
        && !value.contains(char::is_control)
}
