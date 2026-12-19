//! Experimental write-only environment secret endpoints (`packages/protocol/src/groups/env-secret.ts`,
//! `opencode#68325`): `GET/PUT/DELETE /api/experimental/secret`.

use serde_json::{Map, Value};

use super::{Server, encode_component};
use crate::model::{self, EnvSecretScope, EnvSecretSummary};
use crate::wire_error::WireError;

fn list_path(project_id: Option<&str>, scope: Option<EnvSecretScope>) -> String {
    let mut query = Vec::new();
    if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
        query.push(format!("projectID={}", encode_component(pid)));
    }
    if let Some(sc) = scope {
        query.push(format!("scope={}", sc.as_str()));
    }
    if query.is_empty() {
        "/api/experimental/secret".to_owned()
    } else {
        format!("/api/experimental/secret?{}", query.join("&"))
    }
}

fn remove_path(name: &str, scope: EnvSecretScope, project_id: Option<&str>) -> String {
    let mut query = vec![
        format!("name={}", encode_component(name)),
        format!("scope={}", scope.as_str()),
    ];
    if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
        query.push(format!("projectID={}", encode_component(pid)));
    }
    format!("/api/experimental/secret?{}", query.join("&"))
}

impl Server {
    /// `GET /api/experimental/secret` (`experimental.secret.list`): returns write-only metadata.
    pub async fn list_secrets(
        &self,
        project_id: Option<&str>,
        scope: Option<EnvSecretScope>,
    ) -> Result<Vec<EnvSecretSummary>, WireError> {
        let path = list_path(project_id, scope);
        self.get(&path).await.map(|v| model::parse_secret_summaries(&v))
    }

    /// `PUT /api/experimental/secret` (`experimental.secret.set`): creates or rotates a secret.
    pub async fn set_secret(
        &self,
        name: &str,
        value: &str,
        scope: EnvSecretScope,
        project_id: Option<&str>,
    ) -> Result<Option<EnvSecretSummary>, WireError> {
        let mut obj = Map::new();
        obj.insert("name".to_owned(), Value::String(name.to_owned()));
        obj.insert("value".to_owned(), Value::String(value.to_owned()));
        obj.insert("scope".to_owned(), Value::String(scope.as_str().to_owned()));
        if scope == EnvSecretScope::Project
            && let Some(pid) = project_id.filter(|s| !s.is_empty())
        {
            obj.insert("projectID".to_owned(), Value::String(pid.to_owned()));
        }
        self.write("PUT", "/api/experimental/secret", Some(Value::Object(obj))).await
            .map(|v| model::parse_secret_summary(&v))
    }

    /// `DELETE /api/experimental/secret` (`experimental.secret.remove`).
    pub async fn remove_secret(
        &self,
        name: &str,
        scope: EnvSecretScope,
        project_id: Option<&str>,
    ) -> Result<(), WireError> {
        let path = remove_path(name, scope, project_id);
        self.write("DELETE", &path, None).await.map(|_| ())
    }
}

