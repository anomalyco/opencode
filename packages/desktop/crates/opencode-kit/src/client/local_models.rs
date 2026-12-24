//! Experimental local model runtimes (`packages/protocol/src/groups/local-model.ts`):
//! `GET /api/experimental/local-model/{runtime,search,variant}` and the
//! `POST /api/experimental/local-model/pull` event stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Server, encode_component};
use crate::integration::location_query;
use crate::wire_error::WireError;

/// A search asks the registries live, which can outlast the usual 15 s.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const PULL: &str = "/api/experimental/local-model/pull";

/// A local runtime that can pull models.
#[derive(Clone, Debug)]
pub struct LocalRuntime {
    pub provider_id: String,
    pub name: String,
    /// Whether its last model discovery reached it.
    pub available: bool,
    pub search: bool,
    /// Closing a pull's stream stops the download; otherwise the runtime carries on.
    pub cancel_stops: bool,
}

/// A search result, or one of a result's variants.
#[derive(Clone, Debug)]
pub struct LocalModelEntry {
    /// The reference to pull, or to list the variants of.
    pub name: String,
    /// A variant's tag; empty for a search result.
    pub tag: String,
    /// Bytes a pull downloads.
    pub size: Option<u64>,
    /// Percent of the runtime machine's model memory `size` takes.
    pub fit: Option<u64>,
    pub default: bool,
}

#[derive(Clone, Debug)]
pub enum PullEvent {
    Progress { status: String, completed: u64, total: u64 },
    /// `listed` is false for a model the provider does not list, such as an embedding model.
    Success { listed: bool },
    /// An empty message when the stream ended without saying why.
    Failed(String),
}

impl Server {
    pub async fn local_runtimes(&self, dir: Option<&str>) -> Result<Vec<LocalRuntime>, WireError> {
        let path = format!("/api/experimental/local-model/runtime{}", location_query(dir));
        let value = self.get_within(&path, Duration::from_secs(15)).await?;
        Ok(data(&value)
            .filter_map(|item| {
                Some(LocalRuntime {
                    provider_id: item["providerID"].as_str()?.to_owned(),
                    name: item["name"].as_str()?.to_owned(),
                    available: item["available"].as_bool()?,
                    search: item["search"].as_bool()?,
                    cancel_stops: item["cancel"].as_str()? == "stops",
                })
            })
            .collect())
    }

    /// Searches the runtime's model registries; an empty `query` lists popular repositories.
    pub async fn local_search(&self, dir: Option<&str>, provider: &str, query: &str) -> Result<Vec<LocalModelEntry>, WireError> {
        let path = local_path("search", dir, &[("providerID", provider), ("query", query)]);
        let value = self.get_within(&path, SEARCH_TIMEOUT).await?;
        Ok(data(&value).filter_map(entry).collect())
    }

    pub async fn local_variants(&self, dir: Option<&str>, provider: &str, name: &str) -> Result<Vec<LocalModelEntry>, WireError> {
        let path = local_path("variant", dir, &[("providerID", provider), ("name", name)]);
        let value = self.get_within(&path, SEARCH_TIMEOUT).await?;
        Ok(data(&value).filter(|item| item["unsupported"].as_bool() != Some(true)).filter_map(entry).collect())
    }

    /// Pulls `model` in the background, handing each event to `on_event` until the stream ends or
    /// `cancel` is set, which closes the stream at its next event.
    pub fn pull_local_model(
        &self,
        dir: Option<&str>,
        provider: &str,
        model: &str,
        cancel: Arc<AtomicBool>,
        on_event: impl Fn(PullEvent) + Send + 'static,
    ) {
        let server = self.clone();
        let path = format!("{PULL}{}", location_query(dir));
        let body = json!({ "providerID": provider, "model": model }).to_string();
        let stream = move |line: &str| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let Some(event) = line.strip_prefix("data:").and_then(|data| parse_event(data.trim())) else { return true };
            let more = matches!(event, PullEvent::Progress { .. });
            on_event(event);
            more
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Its own thread: a download outlasts anything the shared worker pool should hold.
            let spawned = std::thread::Builder::new()
                .name("opencode-local-pull".into())
                .spawn(move || native::read(&server, &path, &body, stream));
            drop(spawned);
        }
        #[cfg(target_arch = "wasm32")]
        {
            drop(crate::async_task::spawn_async("opencode-local-pull", async move {
                web::read(&server, &path, &body, stream).await;
            }));
        }
    }
}

fn data(value: &Value) -> impl Iterator<Item = &Value> {
    value["data"].as_array().into_iter().flatten()
}

fn entry(item: &Value) -> Option<LocalModelEntry> {
    let number = |key: &str| item[key].as_u64().or_else(|| item[key].as_f64().map(|n| n.max(0.0) as u64));
    Some(LocalModelEntry {
        name: item["name"].as_str()?.to_owned(),
        tag: item["tag"].as_str().unwrap_or_default().to_owned(),
        size: number("size"),
        fit: number("fit"),
        default: item["default"].as_bool().unwrap_or(false),
    })
}

fn local_path(route: &str, dir: Option<&str>, query: &[(&str, &str)]) -> String {
    let mut path = format!("/api/experimental/local-model/{route}{}", location_query(dir));
    for (key, value) in query {
        path.push(if path.contains('?') { '&' } else { '?' });
        path.push_str(key);
        path.push('=');
        path.push_str(&encode_component(value));
    }
    path
}

fn parse_event(data: &str) -> Option<PullEvent> {
    let value: Value = serde_json::from_str(data).ok()?;
    match value["type"].as_str()? {
        "progress" => Some(PullEvent::Progress {
            status: value["status"].as_str().unwrap_or_default().to_owned(),
            completed: value["completed"].as_f64().unwrap_or(0.0) as u64,
            total: value["total"].as_f64().unwrap_or(0.0) as u64,
        }),
        "success" => Some(PullEvent::Success { listed: value["modelID"].is_string() }),
        "error" => Some(PullEvent::Failed(value["message"].as_str().unwrap_or_default().to_owned())),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::io::{BufRead as _, BufReader};

    use super::Server;

    /// Posts `body` and hands `line` each line of the answer until it returns false. A stream that
    /// ends first is reported as a failure.
    pub(super) fn read(server: &Server, path: &str, body: &str, mut line: impl FnMut(&str) -> bool) {
        let request = server
            .agent()
            .post(server.endpoint_url(path))
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
        let answer = server.dress(request, &[], None).send(body.as_bytes());
        let mut response = match answer {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => return super::fail(&mut line, &format!("HTTP {}", response.status().as_u16())),
            Err(error) => return super::fail(&mut line, &error.to_string()),
        };
        for next in BufReader::new(response.body_mut().as_reader()).lines() {
            match next {
                Ok(text) if line(&text) => {}
                Ok(_) => return,
                Err(_) => break,
            }
        }
        super::fail(&mut line, "");
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::{JsCast as _, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::Server;

    /// [`super::native::read`] over a streamed `fetch`.
    pub(super) async fn read(server: &Server, path: &str, body: &str, mut line: impl FnMut(&str) -> bool) {
        let reader = match open(server, path, body).await {
            Ok(reader) => reader,
            Err(message) => return super::fail(&mut line, &message),
        };
        let mut buffer = Vec::new();
        while let Ok(chunk) = JsFuture::from(reader.read()).await {
            let done = js_sys::Reflect::get(&chunk, &JsValue::from_str("done")).ok().and_then(|v| v.as_bool());
            let Ok(value) = js_sys::Reflect::get(&chunk, &JsValue::from_str("value")) else { break };
            if done != Some(false) {
                break;
            }
            buffer.extend(js_sys::Uint8Array::new(&value).to_vec());
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let text = String::from_utf8_lossy(&buffer[..end]).into_owned();
                buffer.drain(..=end);
                if !line(&text) {
                    drop(reader.cancel());
                    return;
                }
            }
        }
        super::fail(&mut line, "");
    }

    async fn open(server: &Server, path: &str, body: &str) -> Result<web_sys::ReadableStreamDefaultReader, String> {
        let unavailable = |_: JsValue| String::new();
        let init = web_sys::RequestInit::new();
        init.set_method("POST");
        init.set_body(&JsValue::from_str(body));
        init.set_credentials(web_sys::RequestCredentials::SameOrigin);
        let headers = web_sys::Headers::new().map_err(unavailable)?;
        headers.set("Content-Type", "application/json").map_err(unavailable)?;
        headers.set("Accept", "text/event-stream").map_err(unavailable)?;
        if let Some(auth) = &server.auth {
            headers.set("Authorization", auth).map_err(unavailable)?;
        }
        init.set_headers(&headers);
        let request = web_sys::Request::new_with_str_and_init(&server.endpoint_url(path), &init).map_err(unavailable)?;
        let window = web_sys::window().ok_or_else(String::new)?;
        let response: web_sys::Response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(unavailable)?
            .dyn_into()
            .map_err(unavailable)?;
        if !response.ok() {
            return Err(format!("HTTP {}", response.status()));
        }
        response.body().ok_or_else(String::new)?.get_reader().dyn_into().map_err(|_| String::new())
    }
}

/// Reports a stream that ended without its own last event, unless it was cancelled.
fn fail(line: &mut impl FnMut(&str) -> bool, message: &str) {
    line(&format!("data:{}", json!({ "type": "error", "message": message })));
}
