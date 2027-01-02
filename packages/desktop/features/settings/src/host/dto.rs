//! Lightweight DTOs the `SettingsHost` boundary passes to Settings pages.

use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::health::Health;
use opencode_servers::settings::Availability;
use opencode_ui::keymap::Section as KeymapSection;
use rune::{Chord, Keybind};

use super::build_version;
use crate::pages;

/// One connected or available provider row in Settings › Providers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub integration: Option<String>,
}

/// One host command entry listed in Settings › Shortcuts.
#[derive(Clone, Debug)]
pub struct CommandItem {
    pub id: &'static str,
    pub title: String,
    pub section: Option<KeymapSection>,
    pub chord: Option<Chord>,
    pub keybind: Option<Keybind>,
    pub has_keys: bool,
    /// The command whose keybind it shares (a plugin's `follows`).
    pub follows: Option<&'static str>,
    /// Statically hidden, requires `/slash` arguments, and has no default binding.
    pub slash_only: bool,
}

/// One plugin-contributed search row indexed by Settings search.
#[derive(Clone, Debug)]
pub struct PluginSearchItem {
    pub owner: String,
    pub page: String,
    pub id: String,
    pub title: String,
    pub description: String,
    pub keywords: String,
}

/// Metadata for a plugin-contributed page shown in the Settings rail.
#[derive(Clone, Debug)]
pub struct PluginPageMeta {
    pub id: String,
    pub title: String,
    pub icon: rune::IconSource,
    /// Placed in the final group before Experimental and About.
    pub in_about_group: bool,
    /// Placed at the end of the server group (e.g. Pairing).
    pub in_server_group: bool,
}

/// An HTTP server added by address (`servers.json` / global `server.list`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpServer {
    pub url: String,
    pub password: Option<String>,
    pub name: Option<String>,
}

impl HttpServer {
    /// `serverName`: its name, else its address without the scheme.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            if let Some(hex) = self.url.strip_prefix("p2p://") {
                let short = hex.get(..8).unwrap_or(hex);
                return format!("p2p · {short}");
            }
            self.url
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .trim_end_matches('/')
                .to_owned()
        })
    }
}

/// Descriptor for a plugin-contributed server in Settings › Servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginServerInfo {
    pub key: String,
    pub name: String,
    pub label: String,
    pub listed: bool,
    pub state_name: &'static str,
}

/// Where a server in Settings' inventory comes from.
#[derive(Clone, Debug)]
pub enum ServerKind {
    /// The app's own server (`"sidecar"`).
    Own { address: String },
    /// Added by address.
    Http(HttpServer),
    /// Listed by a plugin's server source (`<plugin>:<id>`).
    Plugin(PluginServerInfo),
}

/// One server as Settings shows it (`SettingsServer`).
#[derive(Clone, Debug)]
pub struct ServerEntry {
    pub key: ServerKey,
    pub name: String,
    pub kind: ServerKind,
    /// Its listed connection; a plugin's has one only while its plugin reports it ready.
    pub connection: Option<ServerConn>,
    pub health: Option<Health>,
    pub availability: Availability,
}

impl ServerEntry {
    /// The address its row shows: the connection's, or what the app's own server answers on.
    pub fn address(&self) -> String {
        match (&self.kind, &self.connection) {
            (ServerKind::Own { address }, _) => address.clone(),
            (_, Some(c)) => c.http().map(|h| h.url.clone()).unwrap_or_default(),
            (ServerKind::Http(s), None) => s.url.clone(),
            (ServerKind::Plugin(_), None) => String::new(),
        }
    }
}

/// Version and contributor count shown on Settings › About.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AboutInfo {
    pub version: String,
    pub other_contributors: u32,
}

impl Default for AboutInfo {
    fn default() -> Self {
        Self {
            version: build_version().to_owned(),
            other_contributors: pages::about::FALLBACK_OTHERS,
        }
    }
}
