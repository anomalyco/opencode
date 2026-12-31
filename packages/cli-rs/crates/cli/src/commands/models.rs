use opencode_api::client::Client;
use opencode_api::generated::ModelListInput;
use opencode_util::error;
use serde_json::Value;
use std::time::Duration;

use super::Context;
use super::client::{block_on, connect, here, locale_compare};

pub fn run(context: &Context) -> error::Result<()> {
    let response = block_on(async {
        let server = connect(context).await?;
        super::client::wait_for_plugins(&server.client, Some(here()?))
            .await
            .map_err(|error| super::client::report_plugins_not_loaded(&error))?;
        let input = ModelListInput { location: Some(here()?), types: None };
        let mut response = server.client.json::<Value>(Client::model_list_call(&input)?).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while response["discovering"].as_bool() == Some(true) {
            let call = Client::model_list_call(&input)?;
            let read = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                server.client.json::<Value>(call).await
            };
            let Ok(next) = tokio::time::timeout_at(deadline, read).await else { break };
            response = next?;
        }
        Ok::<_, error::Error>(response)
    })??;
    let mut models: Vec<String> =
        data(&response).iter().map(|model| format!("{}/{}", text(&model["providerID"]), text(&model["id"]))).collect();
    models.sort_by(|a, b| locale_compare(a, b));
    if models.is_empty() {
        return Ok(());
    }
    crate::output::print(&opencode_tui_ui::terminal_text(&(models.join("\n") + "\n")))
}

/// `response.data` of a `{ location, data: [...] }` list.
pub fn data(response: &Value) -> &[Value] {
    response["data"].as_array().map_or(&[], Vec::as_slice)
}

// A value in a template string: a string as it is, a missing field as `undefined`.
fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => "undefined".to_owned(),
        value => value.to_string(),
    }
}
