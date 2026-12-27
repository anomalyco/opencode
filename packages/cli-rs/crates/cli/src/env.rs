/// The loopback hosts every client request to the local service must reach without a proxy.
const LOOPBACK: &str = "127.0.0.1,localhost,::1";

/// Sets `NO_PROXY` and `no_proxy` to the same merged list: both inherited lists plus the loopback
/// hosts. reqwest reads `NO_PROXY` and falls back to `no_proxy`; servers this client starts inherit
/// both. Call it before any thread starts.
#[allow(unsafe_code)]
pub fn apply_no_proxy() {
    let value = no_proxy(std::env::var("NO_PROXY").ok().as_deref(), std::env::var("no_proxy").ok().as_deref());
    // SAFETY: `main` calls this first, before any other thread exists.
    unsafe {
        std::env::set_var("NO_PROXY", &value);
        std::env::set_var("no_proxy", &value);
    }
}

/// Takes `OSC7577_TOKEN`, the pane's secret for signing OSC 7577 program resume reports, out of the process
/// environment, so nothing this client starts gets it: the service, servers, delegated commands, editors, plugins
/// and the session environment uploaded to the server. The protocol forbids passing it on. Call it before any thread
/// starts.
#[allow(unsafe_code)]
pub fn take_resume_token() -> Option<String> {
    let token = std::env::var_os("OSC7577_TOKEN")?;
    // SAFETY: `main` calls this right after `apply_no_proxy`, before any other thread exists.
    unsafe { std::env::remove_var("OSC7577_TOKEN") };
    token.into_string().ok()
}

/// The merged list: trimmed, non-empty entries in order, each once.
pub fn no_proxy(upper: Option<&str>, lower: Option<&str>) -> String {
    let mut entries: Vec<&str> = Vec::new();
    for entry in [upper, lower, Some(LOOPBACK)]
        .into_iter()
        .flatten()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries.join(",")
}

/// `OPENCODE_CLIENT` defaults to `opencode-native`. An explicitly empty value is retained.
pub fn client() -> String {
    std::env::var("OPENCODE_CLIENT").unwrap_or_else(|_| "opencode-native".to_owned())
}

/// Whether `OPENCODE_TUI` delegates interactive TUI commands to the TypeScript binary (`ts`, trimmed,
/// ASCII case-insensitive).
pub fn use_ts_tui() -> bool {
    is_ts_tui(std::env::var_os("OPENCODE_TUI").as_deref())
}

pub(crate) fn is_ts_tui(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|value| value.to_str()).is_some_and(|value| value.trim().eq_ignore_ascii_case("ts"))
}

#[cfg(test)]
mod tests {
    use super::{is_ts_tui, no_proxy};

    #[test]
    fn no_proxy_merges_both_spellings_with_the_loopback_hosts() {
        let cases: [(Option<&str>, Option<&str>, &str); 6] = [
            (None, None, "127.0.0.1,localhost,::1"),
            (Some(""), Some(" , "), "127.0.0.1,localhost,::1"),
            (Some("corp.example, .internal"), None, "corp.example,.internal,127.0.0.1,localhost,::1"),
            (None, Some("lower.example"), "lower.example,127.0.0.1,localhost,::1"),
            (Some("a,localhost"), Some("b, a"), "a,localhost,b,127.0.0.1,::1"),
            (Some("*"), Some("*"), "*,127.0.0.1,localhost,::1"),
        ];
        for (upper, lower, expected) in cases {
            assert_eq!(no_proxy(upper, lower), expected, "{upper:?} {lower:?}");
        }
    }

    #[test]
    fn opencode_tui_selects_ts_case_insensitively() {
        for (value, expected) in [
            (Some("ts"), true),
            (Some("TS"), true),
            (Some(" Ts "), true),
            (None, false),
            (Some(""), false),
            (Some("native"), false),
            (Some("rs"), false),
        ] {
            assert_eq!(is_ts_tui(value.map(std::ffi::OsStr::new)), expected, "{value:?}");
        }
    }
}
