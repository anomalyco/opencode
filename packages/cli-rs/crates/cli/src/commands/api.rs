use std::io::{ErrorKind, IsTerminal, Write};

use futures_util::{Stream, StreamExt};
use opencode_api::client::Auth;
use opencode_api::generated::types::LocationQueryInput;
use opencode_api::transport::{Request, Reqwest, Transport};
use opencode_util::{bail, error};
use serde_json::Value;

use super::Context;
use super::client::{block_on, connect, wait_for_plugins};
use crate::args::ApiArgs;
use crate::output::Exit;

const METHODS: [(&str, &str); 7] = [
    ("delete", "DELETE"),
    ("get", "GET"),
    ("head", "HEAD"),
    ("options", "OPTIONS"),
    ("patch", "PATCH"),
    ("post", "POST"),
    ("put", "PUT"),
];

pub fn run(context: &Context, args: &ApiArgs) -> error::Result<()> {
    let ok = block_on(async {
        let server = connect(context).await?;
        let endpoint = server.endpoint();
        let transport = Reqwest::default();
        let auth = match &endpoint.auth {
            Some(auth @ Auth::Basic { .. }) => vec![("authorization".to_owned(), format!("Basic {}", auth.token()))],
            _ => Vec::new(),
        };
        let params = params(&args.param);
        let (method, path) = match raw_request(&args.request) {
            Some(request) => request,
            None if args.request.len() != 1 => {
                bail!("Expected an operation name or an HTTP method and path")
            }
            None => {
                let response = transport
                    .send(Request {
                        method: "GET",
                        url: opencode_api::js::join_url(&opencode_api::js::parse_url(&endpoint.url)?, "/openapi.json")?,
                        headers: auth.clone(),
                        body: None,
                    })
                    .await
                    .map_err(error::Error::msg)?;
                if !(200..300).contains(&response.status) {
                    bail!("Failed to load OpenAPI document: HTTP {}", response.status);
                }
                let spec: Value = serde_json::from_slice(&response.bytes().await.map_err(error::Error::msg)?)?;
                resolve_operation(&spec, &args.request[0], &params)?
            }
        };
        let mut headers = auth;
        for header in &args.header {
            let Some((name, value)) = header.split_once(':').filter(|(name, _)| !name.is_empty()) else {
                bail!("Invalid header, expected name:value");
            };
            // `headers.set`: a later value replaces an earlier one of the same name.
            let name = name.trim().to_ascii_lowercase();
            headers.retain(|(existing, _)| *existing != name);
            headers.push((name, value.trim().to_owned()));
        }
        if args.data.is_some() && !headers.iter().any(|(name, _)| name == "content-type") {
            headers.push(("content-type".to_owned(), "application/json".to_owned()));
        }
        let url = opencode_api::js::join_url(&opencode_api::js::parse_url(&endpoint.url)?, &path)?;
        let location = directory(&url, &headers).map(|directory| LocationQueryInput { directory: Some(directory) });
        // Any endpoint can be called here, including ones that need no plugins, so a slow plugin does not block the request.
        let _ = wait_for_plugins(&server.client, location).await;
        let response = transport
            .send(Request { method, url, headers, body: args.data.clone().map(Into::into) })
            .await
            .map_err(error::Error::msg)?;
        let status = response.status;
        let stdout = std::io::stdout().lock();
        let newline = stdout.is_terminal();
        write_body(response.body, stdout, newline).await?;
        if !(200..300).contains(&status) {
            let text = reqwest::StatusCode::from_u16(status)
                .ok()
                .and_then(|status| status.canonical_reason())
                .unwrap_or_default();
            eprintln!("HTTP {status} {text}");
            return Ok(false);
        }
        Ok::<_, error::Error>(true)
    })??;
    if ok {
        return Ok(());
    }
    Err(Exit(1).into())
}

/// The directory the request targets, from the query or the header.
fn directory(url: &url::Url, headers: &[(String, String)]) -> Option<String> {
    let query = url.query_pairs().find(|(name, _)| name == "location[directory]").map(|(_, value)| value.into_owned());
    query.filter(|value| !value.is_empty()).or_else(|| {
        let (_, value) = headers.iter().find(|(name, _)| name == "x-opencode-directory")?;
        Some(opencode_api::js::decode_component(value).unwrap_or_else(|| value.clone()))
    })
}

/// Writes each chunk of `body` as it arrives, so a streamed response such as `/api/event` shows up
/// before it ends. A missing final newline is only added for a terminal (`newline`), so output
/// redirected to a file or pipe is written byte for byte, and a reader that closes its pipe stops the
/// read instead of failing it.
async fn write_body<B, S, W>(mut body: S, mut output: W, newline: bool) -> error::Result<()>
where
    B: AsRef<[u8]>,
    S: Stream<Item = Result<B, String>> + Unpin,
    W: Write,
{
    let mut last = None;
    let mut open = true;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(error::Error::msg)?;
        let Some(&byte) = chunk.as_ref().last() else { continue };
        match output.write_all(chunk.as_ref()).and_then(|()| output.flush()) {
            Err(error) if error.kind() == ErrorKind::BrokenPipe => {
                open = false;
                break;
            }
            Err(error) => return Err(error.into()),
            Ok(()) => last = Some(byte),
        }
    }
    if open && newline && last.is_some_and(|byte| byte != b'\n') {
        match output.write_all(b"\n").and_then(|()| output.flush()) {
            Err(error) if error.kind() != ErrorKind::BrokenPipe => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
}

fn method(name: &str) -> Option<&'static str> {
    METHODS.iter().find(|(lower, _)| *lower == name).map(|(_, upper)| *upper)
}

/// `--param` pairs as the JavaScript record holds them: a repeated key keeps its first position and
/// its last value, and integer-like keys come first in numeric order.
fn params(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut record: Vec<(String, String)> = Vec::new();
    for (key, value) in pairs {
        match record.iter_mut().find(|(existing, _)| existing == key) {
            Some(entry) => entry.1 = value.clone(),
            None => record.push((key.clone(), value.clone())),
        }
    }
    let index = |key: &str| key.parse::<u32>().ok().filter(|index| *index < u32::MAX && index.to_string() == key);
    let (mut indexes, names): (Vec<_>, Vec<_>) = record.into_iter().partition(|(key, _)| index(key).is_some());
    indexes.sort_by_key(|(key, _)| index(key));
    indexes.into_iter().chain(names).collect()
}

/// `rawRequest`: an HTTP method and a path that starts with `/`.
fn raw_request(input: &[String]) -> Option<(&'static str, String)> {
    let [name, path] = input else { return None };
    let method = method(&name.to_lowercase())?;
    path.starts_with('/').then(|| (method, path.clone()))
}

/// `resolveOperation`: the first method in the OpenAPI document with `operationId`, and its path
/// with the parameters filled in.
fn resolve_operation(
    spec: &Value,
    operation: &str,
    params: &[(String, String)],
) -> error::Result<(&'static str, String)> {
    let found = spec["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(path, operations)| {
            operations.as_object().into_iter().flatten().map(move |(name, value)| (path, name, value))
        })
        .find_map(|(path, name, value)| {
            let method = method(name)?;
            (value["operationId"].as_str() == Some(operation)).then_some((method, path))
        });
    let Some((method, path)) = found else {
        bail!("Operation not found: {operation}");
    };
    Ok((method, interpolate(path, params)?))
}

// `{name}` segments take the parameter of that name; the other parameters become the query.
fn interpolate(path: &str, params: &[(String, String)]) -> error::Result<String> {
    let mut used: Vec<&str> = Vec::new();
    let mut pathname = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open + 1..].find('}').filter(|close| *close > 0) else { break };
        let name = &rest[open + 1..open + 1 + close];
        let Some((key, value)) = params.iter().find(|(key, _)| key == name) else {
            bail!("Missing path parameter: {name}");
        };
        used.push(key);
        pathname.push_str(&rest[..open]);
        pathname.push_str(&opencode_api::js::encode_component(value));
        rest = &rest[open + close + 2..];
    }
    pathname.push_str(rest);
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params.iter().filter(|(key, _)| !used.contains(&key.as_str())) {
        query.append_pair(key, value);
    }
    let query = query.finish();
    if query.is_empty() {
        return Ok(pathname);
    }
    Ok(format!("{pathname}?{query}"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures_util::{FutureExt, stream};
    use tokio::sync::Notify;

    use super::*;

    /// Collects each write and announces it, so a test can see output before the body ends.
    #[derive(Clone, Default)]
    struct Recorder {
        bytes: Arc<Mutex<Vec<u8>>>,
        wrote: Arc<Notify>,
    }

    impl Write for Recorder {
        fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
            self.bytes.lock().unwrap().extend_from_slice(chunk);
            self.wrote.notify_waiters();
            Ok(chunk.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    #[tokio::test]
    async fn prints_each_chunk_before_the_body_ends() {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, String>>();
        let body = Box::pin(stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|chunk| (chunk, receiver))
        }));
        let output = Recorder::default();
        let writer = output.clone();
        let bytes = output.bytes.clone();

        let writing = tokio::spawn(write_body(body, writer, true));
        sender.send(Ok(b"data: first\n\n".to_vec())).unwrap();
        output.wrote.notified().await;
        assert_eq!(bytes.lock().unwrap().as_slice(), b"data: first\n\n".as_slice());
        sender.send(Ok(b"data: second".to_vec())).unwrap();
        drop(sender);
        writing.await.unwrap().unwrap();
        assert_eq!(bytes.lock().unwrap().as_slice(), b"data: first\n\ndata: second\n".as_slice());
    }

    #[test]
    fn waits_for_the_location_the_request_reads() {
        let url = |path: &str| opencode_api::js::parse_url(&format!("http://127.0.0.1:4096{path}")).unwrap();
        let header = pairs(&[("x-opencode-directory", "%2Fheader%20dir")]);
        assert_eq!(directory(&url("/api/skill?location%5Bdirectory%5D=%2Fquery"), &header).as_deref(), Some("/query"));
        assert_eq!(directory(&url("/api/skill"), &header).as_deref(), Some("/header dir"));
        assert_eq!(directory(&url("/api/skill"), &[]), None);
    }

    #[test]
    fn leaves_body_unchanged_without_terminal() {
        let mut out = Vec::new();
        write_body(stream::iter([Ok(b"\x00\x01\xff")]), &mut out, false).now_or_never().unwrap().unwrap();
        assert_eq!(out, b"\x00\x01\xff");
    }

    #[test]
    fn params_follow_javascript_record_order() {
        assert_eq!(
            params(&pairs(&[("b", "1"), ("10", "x"), ("a", "2"), ("b", "3"), ("2", "y"), ("01", "z")])),
            pairs(&[("2", "y"), ("10", "x"), ("b", "3"), ("a", "2"), ("01", "z")])
        );
    }
}
