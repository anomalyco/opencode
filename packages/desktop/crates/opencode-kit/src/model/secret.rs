//! Experimental write-only environment secret metadata and name helpers
//! (`packages/schema/src/env-secret.ts`, `packages/app/src/secrets/name.ts`, `opencode#68325`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Storage scope of an environment secret (`EnvSecret.Scope`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvSecretScope {
    #[default]
    Global,
    Project,
}

impl EnvSecretScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "global" => Some(Self::Global),
            "project" => Some(Self::Project),
            _ => None,
        }
    }
}

/// Write-only metadata view of a stored environment secret (`EnvSecret.Summary`).
/// Never includes the secret value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvSecretSummary {
    pub id: String,
    pub name: String,
    pub scope: EnvSecretScope,
    pub project_id: Option<String>,
    pub time_created: u64,
    pub time_updated: u64,
}

/// Write-only reference to a secret attached to a composer draft or sent user message
/// (`AttachedSecret`, `metadata.secrets`). Never includes the secret value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedSecret {
    pub name: String,
    pub scope: EnvSecretScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// Metadata carried by a `request_secret` form (`metadata.kind == "env-secret"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRequestMeta {
    pub name: String,
    pub reason: Option<String>,
    pub project_id: Option<String>,
    pub default_scope: EnvSecretScope,
    pub call_id: Option<String>,
}

/// Normalizes a typed or pasted environment variable name (`normalizeSecretName`).
pub fn normalize_secret_name(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

/// POSIX uppercase identifier validation (`isValidSecretName`, `/^[A-Z_][A-Z0-9_]*$/`, 1..=128).
pub fn is_valid_secret_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_uppercase() || first == b'_') {
        return false;
    }
    bytes[1..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// Extracts only the first token from `/secret <NAME>` arguments and discards trailing tokens,
/// so an accidentally typed secret value after the name is never echoed (`parseSecretCommandName`).
pub fn parse_secret_command_name(input: &str) -> String {
    normalize_secret_name(input.split_whitespace().next().unwrap_or(""))
}

/// Parses one `EnvSecret.Summary` object (either direct or wrapped in `{ "data": ... }`).
pub fn parse_secret_summary(v: &Value) -> Option<EnvSecretSummary> {
    let v = if v.get("data").is_some_and(Value::is_object) { &v["data"] } else { v };
    let id = v.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let name = v.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let scope = v.get("scope").and_then(Value::as_str).and_then(EnvSecretScope::parse)?;
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let project_id = v
        .get("projectID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let time_created = v.get("timeCreated").and_then(Value::as_u64).unwrap_or(0);
    let time_updated = v.get("timeUpdated").and_then(Value::as_u64).unwrap_or(time_created);
    Some(EnvSecretSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        scope,
        project_id,
        time_created,
        time_updated,
    })
}

/// Parses `{ "data": EnvSecret.Summary[] }` (or a direct array) from `GET /api/experimental/secret`.
pub fn parse_secret_summaries(v: &Value) -> Vec<EnvSecretSummary> {
    let list = v.get("data").and_then(Value::as_array).or_else(|| v.as_array());
    list.into_iter().flatten().filter_map(parse_secret_summary).collect()
}

/// Parses `metadata.secrets` (`[{ name, scope }]`) from a user message or inbox payload.
pub fn parse_attached_secrets(metadata: &Value) -> Vec<AttachedSecret> {
    metadata
        .get("secrets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.trim();
            let scope = item.get("scope").and_then(Value::as_str).and_then(EnvSecretScope::parse)?;
            if name.is_empty() {
                return None;
            }
            Some(AttachedSecret {
                name: name.to_owned(),
                scope,
                project_id: None,
            })
        })
        .collect()
}

static USER_SECRETS_STORE: OnceLock<Mutex<HashMap<String, Arc<[AttachedSecret]>>>> = OnceLock::new();

fn user_secrets_store() -> &'static Mutex<HashMap<String, Arc<[AttachedSecret]>>> {
    USER_SECRETS_STORE.get_or_init(Default::default)
}

pub(crate) fn has_entries() -> bool {
    USER_SECRETS_STORE.get().is_some_and(|l| !l.lock().unwrap_or_else(PoisonError::into_inner).is_empty())
}

pub(crate) fn store_bytes() -> usize {
    let Some(lock) = USER_SECRETS_STORE.get() else { return 0 };
    let map = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut total = map
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<Arc<[AttachedSecret]>>() + 1);
    for (id, items) in map.iter() {
        total = total
            .saturating_add(id.capacity())
            .saturating_add(items.len().saturating_mul(size_of::<AttachedSecret>()));
        for item in items.iter() {
            total = total
                .saturating_add(item.name.capacity())
                .saturating_add(item.project_id.as_ref().map_or(0, String::capacity));
        }
    }
    total
}

/// Attached secrets recorded in `metadata.secrets` for user message `id`.
pub fn user_secrets(id: &str) -> Arc<[AttachedSecret]> {
    user_secrets_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned()
        .unwrap_or_else(|| Arc::from([]))
}

/// Records attached secrets for user message `id` (removing any entry when empty).
pub fn set_user_secrets(id: &str, secrets: Vec<AttachedSecret>) {
    let mut store = user_secrets_store().lock().unwrap_or_else(PoisonError::into_inner);
    if secrets.is_empty() {
        store.remove(id);
    } else {
        store.insert(id.to_owned(), Arc::from(secrets));
    }
}

pub(crate) fn retain_user_secrets(keep: &dyn Fn(&str) -> bool) {
    let mut store = user_secrets_store().lock().unwrap_or_else(PoisonError::into_inner);
    store.retain(|id, _| keep(id));
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
}
