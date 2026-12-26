//! Only clients connected to a local server upload their terminal environment for shells and tools.

use indexmap::IndexMap;
use opencode_api::client::Client;
use opencode_api::generated::{SessionEnvironmentInput, SessionID};

/// Variables that never leave the client: the server password, under both names.
const PRIVATE: [&str; 2] = ["OPENCODE_PASSWORD", "OPENCODE_SERVER_PASSWORD"];
/// Lists asset-path variables set by the standalone Node launcher for its own process.
const LAUNCHER_ENV: &str = "OPENCODE_LAUNCHER_ENV";

fn same_name(left: &str, right: &str) -> bool {
    if cfg!(windows) { left.eq_ignore_ascii_case(right) } else { left == right }
}

/// `Env.session()`: the process environment without the password or launcher asset variables.
/// Variables whose name or value is not UTF-8 are skipped, as Node's `process.env` cannot hold them either.
pub fn session_environment() -> IndexMap<String, String> {
    filter(std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?))))
}

/// The password and launcher-asset filter of [`session_environment`] over any variables.
pub fn filter(variables: impl IntoIterator<Item = (String, String)>) -> IndexMap<String, String> {
    let entries: Vec<(String, String)> = variables.into_iter().collect();
    let launcher: Vec<String> = entries
        .iter()
        .filter(|(name, _)| same_name(name, LAUNCHER_ENV))
        .flat_map(|(_, value)| value.split(',').filter(|item| !item.is_empty()).map(str::to_owned))
        .collect();
    entries
        .into_iter()
        .filter(|(name, _)| {
            !PRIVATE.contains(&name.as_str())
                && !same_name(name, LAUNCHER_ENV)
                && !launcher.iter().any(|item| same_name(name, item))
        })
        .collect()
}

/// Replaces the session's client environment (`session.environment`).
pub async fn upload(
    client: &Client,
    session: &SessionID,
    variables: IndexMap<String, String>,
) -> Result<(), opencode_api::error::Error> {
    client.session_environment(&SessionEnvironmentInput { session_id: session.clone(), variables }).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn drops_the_password_variables() {
        let variables = super::filter([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("OPENCODE_PASSWORD".to_owned(), "secret".to_owned()),
            ("OPENCODE_SERVER_PASSWORD".to_owned(), "legacy".to_owned()),
            ("OPENCODE_PASSWORD_HINT".to_owned(), "kept".to_owned()),
        ]);
        assert_eq!(variables.keys().collect::<Vec<_>>(), ["PATH", "OPENCODE_PASSWORD_HINT"]);
    }

    #[test]
    fn drops_launcher_asset_variables() {
        let variables = super::filter([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("OPENCODE_LAUNCHER_ENV".to_owned(), "OPENCODE_PTY_BIN,,OPENCODE_RIPGREP_PATH".to_owned()),
            ("OPENCODE_PTY_BIN".to_owned(), "/launcher/pty".to_owned()),
            ("OPENCODE_RIPGREP_PATH".to_owned(), "/launcher/rg".to_owned()),
            ("OPENCODE_PTY_BIN_CUSTOM".to_owned(), "kept".to_owned()),
        ]);
        assert_eq!(variables.keys().collect::<Vec<_>>(), ["PATH", "OPENCODE_PTY_BIN_CUSTOM"]);
    }
}
