//! `flagEnabled` (`packages/tui/src/config/flag.ts`): whether a feature flag is on in this client, from its own
//! settings. The server resolves the same key from its own config, so the two can differ.

use indexmap::IndexMap;

use crate::generated::flags::{FLAGS, LOCAL_ONLY, OPT_IN_ONLY};

/// The `OPENCODE_FLAGS` entry that turns on every flag but the opt-in-only ones.
const WILDCARD: &str = "all";

/// `OPENCODE_FLAGS` (`key` or `-key`, then `all`), then `experimental.<key>`, then `experimental.all_flags`, then on in
/// `local` and `dev` builds. An opt-in-only flag skips `all`, `all_flags` and the build default, so only its own name
/// turns it on, and a local-only flag is off outside local and dev builds whatever sets it.
pub fn enabled(
    key: &str,
    experimental: Option<&IndexMap<String, bool>>,
    channel: &str,
    overrides: Option<&str>,
) -> bool {
    debug_assert!(FLAGS.contains(&key), "{key} is not a feature flag");
    let local = on_by_default(channel);
    if LOCAL_ONLY.contains(&key) && !local {
        return false;
    }
    let opt_in = OPT_IN_ONLY.contains(&key);
    let env = parse(overrides.unwrap_or_default());
    let all = env.get(WILDCARD) == Some(&true) && !opt_in;
    if let Some(value) = env.get(key).copied().or(all.then_some(true)) {
        return value;
    }
    let setting = |name: &str| experimental.and_then(|flags| flags.get(name)).copied();
    setting(key).unwrap_or(!opt_in && (setting("all_flags") == Some(true) || local))
}

/// `ConfigFlag.onByDefault`: a release or a branch preview keeps flags off, so none turns on by accident.
pub fn on_by_default(channel: &str) -> bool {
    matches!(channel, "local" | "dev")
}

/// `ConfigFlag.overrides`: a comma-separated list such as `schedules,-media_blob`, as each key's setting; a leading `-`
/// turns a key off, and a later entry for the same key wins.
fn parse(list: &str) -> IndexMap<&str, bool> {
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.strip_prefix('-').map_or((item, true), |key| (key, false)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_resolve_from_the_environment_then_the_config_then_the_channel() {
        let config = |pairs: &[(&str, bool)]| pairs.iter().map(|(key, on)| ((*key).to_owned(), *on)).collect();
        let none = IndexMap::new();
        let off: IndexMap<String, bool> = config(&[("rich_media", false), ("todo", false)]);
        let all: IndexMap<String, bool> = config(&[("all_flags", true)]);
        type Case<'a> = (&'a str, &'a IndexMap<String, bool>, &'a str, Option<&'a str>, bool);
        let cases: &[Case<'_>] = &[
            ("rich_media", &none, "local", None, true),
            ("rich_media", &none, "dev", None, true),
            ("rich_media", &none, "latest", None, false),
            ("rich_media", &off, "local", None, false),
            ("rich_media", &all, "latest", None, true),
            ("rich_media", &off, "latest", Some("all"), true),
            ("rich_media", &none, "local", Some(" all , -rich_media "), false),
            ("rich_media", &none, "latest", Some("-rich_media,rich_media"), true),
            ("todo", &none, "local", Some("all"), false),
            ("todo", &all, "local", None, false),
            ("todo", &none, "latest", Some("todo"), true),
            ("opencode_api", &none, "local", None, true),
            ("opencode_api", &none, "latest", Some("opencode_api"), false),
        ];
        for (key, experimental, channel, overrides, expected) in cases {
            let actual = enabled(key, Some(experimental), channel, *overrides);
            assert_eq!(actual, *expected, "{key} {experimental:?} {channel} {overrides:?}");
        }
    }
}
