//! `opencode.goal/rewrite`: the server shortens an over-limit `/goal` objective with the
//! selected model (retrying a few times), returning the objective without the `/goal` prefix.

use super::Server;
use crate::model;
use crate::wire_error::{WireError, WireKind};

impl Server {
    /// `opencode.goal/rewrite`: shortens an over-limit `/goal` objective with `model` until the
    /// server's rewrite fits the goal limit, returning the objective without the `/goal` prefix.
    /// The server retries a few times with the selected model, so allow for a slow reply.
    pub async fn goal_rewrite(
        &self,
        directory: Option<&str>,
        objective: &str,
        model: Option<&model::ModelRef>,
    ) -> Result<String, WireError> {
        let path = format!("/api/rpc/opencode.goal/rewrite{}", crate::integration::location_query(directory));
        let mut input = serde_json::json!({ "objective": objective });
        if let Some(m) = model.filter(|m| !m.id.is_empty() && !m.provider.is_empty()) {
            let mut r = serde_json::json!({ "id": m.id, "providerID": m.provider });
            if !m.variant.is_empty() && m.variant != "default" {
                r["variant"] = m.variant.clone().into();
            }
            input["model"] = r;
        }
        let v = self
            .write_within("POST", &path, Some(serde_json::json!({ "input": input })), std::time::Duration::from_secs(180))
            .await?;
        let output = v
            .get("output")
            .or_else(|| v.get("data").and_then(|d| d.get("output")))
            .unwrap_or(&v);
        output
            .get("objective")
            .and_then(|o| o.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| WireError::new("POST", &path, WireKind::Shape("no objective in the rewrite reply".into())))
    }
}
