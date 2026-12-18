//! Settings › Network: the proxy the app reaches the internet through, with its own switch for
//! the app's own API requests and for the processes it spawns, so provider traffic can go through
//! a proxy while child processes go direct, or the other way round.
//!
//! One address serves both routes. Off is not "direct": it leaves whatever the environment already
//! says (`HTTPS_PROXY`, `NO_PROXY`, …) in place, which is what both routes did before this page.

use serde_json::{Value, json};

/// Rune's own setting, so it is persisted under `rune.settings` rather than Desktop's
/// `settings.v3` ([`crate::stored`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxySettings {
    /// `host:port`, optionally with `http://` or `https://` and `user:password@`. Empty for none.
    pub address: String,
    /// The hosts that keep going direct, comma-separated (`example.com`, `.example.com`), as
    /// `NO_PROXY` has them. This computer is always direct, proxy or not.
    pub bypass: String,
    /// The app's own HTTP and HTTPS requests go through it.
    pub api: bool,
    /// The processes the app spawns go through it, the local server among them.
    pub subprocess: bool,
}

impl ProxySettings {
    /// What the app's network layer reads, so one saved page drives both routes.
    pub fn config(&self) -> net_trust::proxy::Config {
        net_trust::proxy::Config {
            address: self.address.trim().to_owned(),
            bypass: self.bypass.clone(),
            api: self.api,
            subprocess: self.subprocess,
        }
    }

    /// Why the address won't be used, once something is typed: an empty address is no proxy at
    /// all rather than a mistake.
    pub fn problem(&self) -> Option<net_trust::proxy::Problem> {
        let address = self.address.trim();
        if address.is_empty() {
            return None;
        }
        net_trust::proxy::check(address).err()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "address": self.address,
            "bypass": self.bypass,
            "api": self.api,
            "subprocess": self.subprocess,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        Self {
            address: v["address"].as_str().unwrap_or(&d.address).to_owned(),
            bypass: v["bypass"].as_str().unwrap_or(&d.bypass).to_owned(),
            api: v["api"].as_bool().unwrap_or(d.api),
            subprocess: v["subprocess"].as_bool().unwrap_or(d.subprocess),
        }
    }
}
