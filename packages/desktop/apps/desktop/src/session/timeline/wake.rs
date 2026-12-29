//! Optional review images. Use the attachment loader's background queue, decode budget
//! and viewer. Only this known, read-only RPC is eligible; event data cannot pick a method.

use opencode_kit::{client::Server, integration::location_query, model::{self, Attachment}};
use serde_json::{Value, json};

const PREFIX: &str = "materia-preview:";

pub(crate) fn attachment(session: &str, directory: &str, metadata: &Value) -> Option<Attachment> {
    if metadata["source"] != "materia" { return None; }
    let asset = metadata["assetID"].as_str()?;
    let suffix = asset.strip_prefix('a')?;
    if suffix.len() != 22 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let key = serde_json::to_string(&(session, directory, asset)).ok()?;
    Some(Attachment {
        mime: "image/png".into(),
        name: format!("{asset}.png"),
        media: Some(format!("{PREFIX}{key}")),
        ..Default::default()
    })
}

pub(crate) async fn fetch(server: &Server, key: &str) -> Result<Vec<u8>, String> {
    let Some(key) = key.strip_prefix(PREFIX).filter(|_| model::ExternalInput::ENABLED) else {
        return server.media(key).await.map_err(|e| e.to_string());
    };
    let (session, directory, asset): (String, String, String) =
        serde_json::from_str(key).map_err(|e| e.to_string())?;
    // Fetch one 512×288 poster for both sizes. Resolved reviews can be unavailable.
    let path = format!("/api/rpc/materia/preview{}", location_query(Some(&directory)));
    let body = json!({ "input": { "sessionID": session, "assetID": asset } });
    let response = server.write("POST", &path, Some(body)).await.map_err(|e| e.to_string())?;
    let poster = &response["output"];
    if poster["asset"] == asset && poster["mime"] == "image/png"
        && let Some(url) = poster["url"].as_str().filter(|u| u.len() <= 1 << 20)
        && let Some(data) = url.strip_prefix("data:image/png;base64,")
        && let Some(bytes) = model::base64_decode(data)
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Ok(bytes);
    }
    Err("Invalid review preview".into())
}
