//! How the sidebar looks: `view:<list>/<setting>`, such as `view:recent/group`. The settings are
//! the same on every server: the newest copy counts, and [`crate::pass_on`] brings an older one up
//! to date. An app ignores a setting it has no use for.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::sections::{newer, newest};
use crate::{Copies, ServerChange};

pub(crate) const VIEW: &str = "view:";

/// Every shared setting's value, by name, such as `recent/group`.
pub fn settings(copies: &Copies) -> BTreeMap<String, Value> {
    let mut found = BTreeMap::new();
    for (key, value) in newest(copies, VIEW) {
        if let (Some(name), Some(value)) = (key.strip_prefix(VIEW), value.get("value")) {
            found.insert(name.to_owned(), value.clone());
        }
    }
    found
}

/// Sets `name` on every server.
pub fn set_setting(copies: &Copies, name: &str, value: &Value, now: i64) -> Vec<ServerChange> {
    let change = newer(copies, format!("{VIEW}{name}"), value.clone(), now);
    copies.keys().map(|server| (server.clone(), change.clone())).collect()
}
