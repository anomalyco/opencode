//! Provider error envelope unwrapping, shared with Desktop's session timeline
//! (`session-view/src/turn_errors.rs`).

/// Desktop's `unwrapErrorMessage`: a provider's JSON error envelope as `type: message`.
#[cfg(opencode_client_core)]
pub fn unwrap_error_message(message: &str) -> String {
    opencode_client_core::protocol::model::unwrap_error_message(message)
}

/// Desktop's `unwrapErrorMessage`: a provider's JSON error envelope as `type: message`.
#[cfg(not(opencode_client_core))]
pub fn unwrap_error_message(message: &str) -> String {
    let text = message.strip_prefix("Error:").unwrap_or(message).trim();
    let read = |v: &str| -> Option<serde_json::Value> {
        let first: serde_json::Value = serde_json::from_str(v).ok()?;
        match first.as_str() {
            Some(inner) => serde_json::from_str(inner.trim()).ok(),
            None => Some(first),
        }
    };
    let json = read(text).or_else(|| {
        let (a, b) = (text.find('{')?, text.rfind('}')?);
        (b > a).then(|| read(&text[a..=b])).flatten()
    });
    let Some(env) = json.filter(|j| j.is_object()) else { return message.to_owned() };
    let e = &env["error"];
    let field = |k: &str| e[k].as_str().filter(|x| !x.is_empty());
    match (field("type"), field("message")) {
        (Some(t), Some(m)) => format!("{t}: {m}"),
        (None, Some(m)) => m.to_owned(),
        (Some(t), None) => t.to_owned(),
        _ => field("code")
            .or_else(|| env["message"].as_str().filter(|s| !s.is_empty()))
            .or_else(|| e.as_str().filter(|s| !s.is_empty()))
            .map_or_else(|| message.to_owned(), str::to_owned),
    }
}
