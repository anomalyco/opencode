//! Additional directory grants are recorded in session metadata.

use opencode_api::client::Client;
use opencode_api::generated::{PermissionEffect, PermissionRule, SessionInfo, SessionMetadata, SessionUpdateInput};
use serde_json::{Value, json};

use crate::client::check;
use crate::error::Failure;
use crate::paths::{fs_resolve, is_absolute, resolve_lexical, windows_path};
use opencode_util::path::Flavor;

const KEY: &str = "opencode.acp.additionalDirectories";
// The roots each grant expanded to, so a revoke still finds rules for symlinks that moved or vanished since.
const ROOTS_KEY: &str = "opencode.acp.additionalDirectoryRoots";

// Permission resources treat `*` and `?` as wildcards.
pub fn parse(cwd: &str, directories: &[String]) -> Result<Vec<String>, Failure> {
    parse_cwd(cwd)?;
    if let Some(invalid) =
        directories.iter().find(|directory| !is_absolute(directory) || directory.contains(['*', '?']))
    {
        return Err(Failure::InvalidAdditionalDirectory { directory: invalid.clone() });
    }
    let root = fs_resolve(cwd);
    let mut unique: Vec<String> = Vec::new();
    for directory in directories.iter().map(|directory| resolve_lexical(&windows_path(Flavor::NATIVE, directory))) {
        if !unique.contains(&directory) {
            unique.push(directory);
        }
    }
    Ok(unique.into_iter().filter(|directory| fs_resolve(directory) != root).collect())
}

pub fn parse_cwd(cwd: &str) -> Result<String, Failure> {
    if !is_absolute(cwd) {
        return Err(Failure::invalid_request(format!("cwd must be an absolute path: {cwd}"), Some("cwd")));
    }
    Ok(cwd.to_owned())
}

/// The permissions and metadata a new session starts with.
pub fn grant(directories: &[String]) -> (Option<Vec<PermissionRule>>, Option<SessionMetadata>) {
    if directories.is_empty() {
        return (None, None);
    }
    let granted = roots(directories);
    let mut metadata = SessionMetadata::new();
    metadata.insert(KEY.to_owned(), json!(directories));
    metadata.insert(ROOTS_KEY.to_owned(), json!(granted));
    (Some(rules(&granted)), Some(metadata))
}

pub fn list(session: &SessionInfo) -> Vec<String> {
    stored(session, KEY)
}

fn stored(session: &SessionInfo, key: &str) -> Vec<String> {
    session
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get(key))
        .and_then(Value::as_array)
        .filter(|items| items.iter().all(Value::is_string))
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

pub async fn activate(client: &Client, session: &SessionInfo, directories: &[String]) -> Result<(), Failure> {
    let previous = list(session);
    let previous_roots = stored(session, ROOTS_KEY);
    // Sessions granted before roots were stored only have their directories, which are resolved again.
    let mut owned_roots = previous_roots.clone();
    for root in roots(&previous) {
        if !owned_roots.contains(&root) {
            owned_roots.push(root);
        }
    }
    let owned = rules(&owned_roots);
    let granted = roots(directories);
    let current = session.permissions.clone().unwrap_or_default();
    // ACP rules lead so the session's other rules keep precedence for the same paths.
    let permissions: Vec<PermissionRule> =
        rules(&granted).into_iter().chain(current.iter().filter(|rule| !owned.contains(rule)).cloned()).collect();
    let mut metadata: SessionMetadata = session
        .metadata
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, _)| name != KEY && name != ROOTS_KEY)
        .collect();
    if !directories.is_empty() {
        metadata.insert(KEY.to_owned(), json!(directories));
        metadata.insert(ROOTS_KEY.to_owned(), json!(granted));
    }
    let permissions_changed = permissions != current;
    let stored_roots = session.metadata.as_ref().and_then(|metadata| metadata.get(ROOTS_KEY));
    let expected_roots = (!directories.is_empty()).then(|| json!(granted));
    let metadata_changed = previous != directories || stored_roots != expected_roots.as_ref();
    if !permissions_changed && !metadata_changed {
        return Ok(());
    }
    check(
        client
            .session_update(&SessionUpdateInput {
                session_id: session.id.clone(),
                permissions: permissions_changed.then_some(permissions),
                metadata: metadata_changed.then_some(metadata),
                ..SessionUpdateInput::default()
            })
            .await,
    )
}

// Tools compare the written path without following symlinks, so both spellings of a root are granted.
fn roots(directories: &[String]) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for directory in directories.iter().flat_map(|directory| [directory.clone(), fs_resolve(directory)]) {
        if !roots.contains(&directory) {
            roots.push(directory);
        }
    }
    roots
}

fn rules(roots: &[String]) -> Vec<PermissionRule> {
    roots
        .iter()
        .map(|directory| PermissionRule {
            action: "external_directory".to_owned(),
            resource: Flavor::NATIVE.join(&[directory, "*"]),
            effect: PermissionEffect::Allow,
        })
        .collect()
}
