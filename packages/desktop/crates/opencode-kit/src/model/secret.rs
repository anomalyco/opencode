//! Experimental write-only environment secret metadata and name helpers
//! (`packages/schema/src/env-secret.ts`, `packages/app/src/secrets/name.ts`, `opencode#68325`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use rustc_hash::FxHashMap;
use serde::de::MapAccess;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientStr, StrictLenientString,
    StrictLenientU64, strict_map,
};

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

impl EnvSecretSummary {
    /// Streams `GET /api/experimental/secret` JSON bytes (`{ "data": [...] }` or `[...]`)
    /// directly into [`EnvSecretSummary`] entries without building a `serde_json::Value` DOM.
    pub fn parse_summaries_bytes(bytes: &[u8]) -> Result<Vec<Self>, String> {
        crate::json::from_slice::<DataList<WireSecret>>(bytes)
            .map(|r| r.0)
            .map_err(|e| e.to_string())
    }
}

#[derive(Default)]
struct WireSecretFields {
    id: Option<String>,
    name: Option<String>,
    scope: Option<EnvSecretScope>,
    project_id: Option<String>,
    time_created: Option<u64>,
    time_updated: Option<u64>,
}

impl WireSecretFields {
    fn into_summary(self) -> Option<EnvSecretSummary> {
        let id = self.id.as_deref().unwrap_or("").trim();
        let name = self.name.as_deref().unwrap_or("").trim();
        let scope = self.scope?;
        if id.is_empty() || name.is_empty() {
            return None;
        }
        let project_id = self
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let time_created = self.time_created.unwrap_or(0);
        let time_updated = self.time_updated.unwrap_or(time_created);
        Some(EnvSecretSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            scope,
            project_id,
            time_created,
            time_updated,
        })
    }
}

fn fill_secret_field<'de, A: MapAccess<'de>>(
    key: &str,
    map: &mut A,
    out: &mut WireSecretFields,
) -> Result<(), A::Error> {
    match key {
        "id" => out.id = map.next_value::<StrictLenientString>()?.0,
        "name" => out.name = map.next_value::<StrictLenientString>()?.0,
        "scope" => {
            out.scope = map
                .next_value::<StrictLenientStr<'de>>()?
                .0
                .as_deref()
                .and_then(EnvSecretScope::parse);
        }
        "projectID" => out.project_id = map.next_value::<StrictLenientString>()?.0,
        "timeCreated" => out.time_created = map.next_value::<StrictLenientU64>()?.0,
        "timeUpdated" => out.time_updated = map.next_value::<StrictLenientU64>()?.0,
        _ => {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(())
}

struct WireSecretObj(Option<WireSecretFields>);

strict_map!('de, WireSecretObj, WireSecretObj(None), |map| {
    let mut out = WireSecretFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        fill_secret_field(&k, &mut map, &mut out)?;
    }
    Ok(WireSecretObj(Some(out)))
});

struct WireSecret(Option<EnvSecretSummary>);

impl SeqItem for WireSecret {
    type Out = EnvSecretSummary;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireSecret, WireSecret(None), |map| {
    let mut data: Option<WireSecretFields> = None;
    let mut flat = WireSecretFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "data" {
            data = map.next_value::<WireSecretObj>()?.0;
        } else {
            fill_secret_field(&k, &mut map, &mut flat)?;
        }
    }
    Ok(WireSecret(data.unwrap_or(flat).into_summary()))
});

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

static USER_SECRETS_STORE: OnceLock<RwLock<FxHashMap<String, Arc<[AttachedSecret]>>>> = OnceLock::new();
static USER_SECRETS_COUNT: AtomicUsize = AtomicUsize::new(0);
static EMPTY_SECRETS: OnceLock<Arc<[AttachedSecret]>> = OnceLock::new();

fn user_secrets_store() -> &'static RwLock<FxHashMap<String, Arc<[AttachedSecret]>>> {
    USER_SECRETS_STORE.get_or_init(Default::default)
}

fn empty_secrets() -> Arc<[AttachedSecret]> {
    Arc::clone(EMPTY_SECRETS.get_or_init(|| Arc::from([])))
}

pub(crate) fn has_entries() -> bool {
    USER_SECRETS_COUNT.load(Ordering::Acquire) > 0
}

pub(crate) fn store_bytes() -> usize {
    let Some(lock) = USER_SECRETS_STORE.get() else { return 0 };
    let map = lock.read().unwrap_or_else(PoisonError::into_inner);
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
    if USER_SECRETS_COUNT.load(Ordering::Acquire) == 0 {
        return empty_secrets();
    }
    user_secrets_store()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned()
        .unwrap_or_else(empty_secrets)
}

/// Records attached secrets for user message `id` (removing any entry when empty).
pub fn set_user_secrets(id: &str, secrets: Vec<AttachedSecret>) {
    if secrets.is_empty() && USER_SECRETS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = user_secrets_store().write().unwrap_or_else(PoisonError::into_inner);
    if secrets.is_empty() {
        store.remove(id);
    } else {
        store.insert(id.to_owned(), Arc::from(secrets));
    }
    USER_SECRETS_COUNT.store(store.len(), Ordering::Release);
}

pub(crate) fn retain_user_secrets(keep: &dyn Fn(&str) -> bool) {
    if USER_SECRETS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = user_secrets_store().write().unwrap_or_else(PoisonError::into_inner);
    store.retain(|id, _| keep(id));
    USER_SECRETS_COUNT.store(store.len(), Ordering::Release);
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
}
