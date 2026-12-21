//! Copying a file to the server for a prompt to name by path, as Desktop's attachment destination
//! does (`composer/attachments/destination.ts`): the body streams into the server's temporary
//! directory, one folder per upload, and reports how much has gone as it goes, as an
//! `XMLHttpRequest`'s `upload.onprogress` does there.

use std::io::Read;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rune_core::time::Instant;
use serde::Deserialize;

use super::{Server, encode_component, message_id};
use crate::async_task::BoxFuture;
use crate::wire_error::WireKind;

/// Maximum time an upload waits for HTTP response headers and body after the request body finishes
/// sending (`Transfer::Sent`), preventing hung or trickling responses from wedging the composer.
pub const UPLOAD_RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(not(target_arch = "wasm32"))]
const UPLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(not(target_arch = "wasm32"))]
const UPLOAD_PER_READ_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_arch = "wasm32"))]
const MAX_UPLOAD_RESPONSE_BYTES: u64 = 64 << 10;

/// Why an upload didn't land (`<= 16 B` on 64-bit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadError {
    /// `sent` asked it to stop (cancelled, or stalled).
    Aborted,
    /// Server rejected credentials (`401` / `403`).
    Unauthorized(u16),
    /// A proxy or SSO login wall intercepted the upload (`3xx` redirect or `2xx` HTML login page).
    Redirected(u16),
    Failed(Box<String>),
}

impl UploadError {
    #[cold]
    #[inline(never)]
    pub fn failed(msg: impl Into<String>) -> Self {
        Self::Failed(Box::new(msg.into()))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<UploadError>() <= 16);

impl Server {
    /// Aborts any in-flight browser `fetch` upload associated with `tag` immediately.
    pub fn abort_upload(tag: &str) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ureq_web::abort_tag(tag);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = tag;
        }
    }

    /// Streams `size` bytes from `body` into the server's temporary directory as `name` and
    /// returns the path there. `sent` hears the bytes sent so far after each piece goes; when it
    /// answers false the request ends there. Waiting for the server's response after the body
    /// finishes sending is bounded by [`UPLOAD_RESPONSE_TIMEOUT`], and auth/SSO responses
    /// (`401`/`403`/`302`/HTML login walls) are surfaced distinctly.
    pub async fn upload(&self, directory: &str, name: &str, body: &mut (dyn Read + Send), size: u64, sent: &mut (dyn FnMut(u64) -> bool + Send)) -> Result<String, UploadError> {
        self.upload_inner(directory, name, body, size, sent).await
    }

    /// Like [`Server::upload`], attaching `tag` on `wasm32` so [`Server::abort_upload`] cancels
    /// the underlying browser `AbortController` immediately on cancel or stall timeout.
    pub async fn upload_tagged(&self, tag: &str, directory: &str, name: &str, body: &mut (dyn Read + Send), size: u64, sent: &mut (dyn FnMut(u64) -> bool + Send)) -> Result<String, UploadError> {
        #[cfg(target_arch = "wasm32")]
        {
            let (res, aborted) = ureq_web::with_abort_tag_async(tag, self.upload_inner(directory, name, body, size, sent)).await;
            if aborted {
                return Err(UploadError::Aborted);
            }
            res
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = tag;
            self.upload_inner(directory, name, body, size, sent).await
        }
    }

    // Outlined behind `BoxFuture` (`Pin<Box<dyn Future>>`, `+ Send` on native,
    // `!Send`-compatible on `wasm32`) so `upload` and `upload_tagged` share one compiled
    // state machine. `body` and `sent` keep separate `'b: 'a` and `'s: 'a` bounds because
    // `&'a mut dyn ...` is invariant in its trait-object lifetime.
    #[cold]
    #[inline(never)]
    fn upload_inner<'a, 'b: 'a, 's: 'a>(
        &'a self,
        directory: &'a str,
        name: &'a str,
        body: &'a mut (dyn Read + Send + 'b),
        size: u64,
        sent: &'a mut (dyn FnMut(u64) -> bool + Send + 's),
    ) -> BoxFuture<'a, Result<String, UploadError>> {
        Box::pin(async move {
            // What Desktop's request rejects with (`destination.ts:60-64`): its status, or nothing more.
            let failed = |status: Option<u16>| UploadError::failed(status.map_or_else(|| "Upload failed".to_owned(), |n| format!("Upload failed with status {n}")));
            let tmp = self
                .get_json_with("/api/info", parse_info_tmp)
                .await
                .map_err(|e| match e.kind {
                    WireKind::Status { status: status @ (401 | 403), .. } => UploadError::Unauthorized(status),
                    WireKind::Redirected { status, .. } => UploadError::Redirected(status),
                    WireKind::NotOpenCode { status, ref what } if (200..300).contains(&status) && what.contains("text/html") => UploadError::Redirected(status),
                    _ => UploadError::failed(e.to_string()),
                })?
                .ok_or_else(|| UploadError::failed("GET /api/info: no paths.tmp"))?;
            let target = format!("{}/uploads/{}/{name}", tmp.trim_end_matches('/'), message_id());
            drop(tmp);
            let path = format!(
                "/api/experimental/fs/write?location%5Bdirectory%5D={}&path={}",
                encode_component(directory),
                encode_component(&target)
            );
            let agent = self.agent();
            #[cfg(target_arch = "wasm32")]
            let timeout = Some(UPLOAD_RESPONSE_TIMEOUT);
            #[cfg(not(target_arch = "wasm32"))]
            let timeout = None;
            let req = self.dress(agent.post(self.endpoint_url(&path)), &[], timeout);
            #[cfg(not(target_arch = "wasm32"))]
            let req = req
                .config()
                .max_idle_age(super::http::WRITE_IDLE_REUSE)
                .timeout_connect(Some(UPLOAD_CONNECT_TIMEOUT))
                .timeout_recv_response(Some(UPLOAD_RESPONSE_TIMEOUT))
                .timeout_per_read(Some(UPLOAD_PER_READ_TIMEOUT))
                .build();
            let req = req
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", size.to_string());
            let mut reader = Progress { body, sent: 0, report: sent, stopped: false };
            self.invalidate_inflight_gets();
            #[cfg(not(target_arch = "wasm32"))]
            let result = req.send(ureq::SendBody::from_reader(&mut reader));
            #[cfg(target_arch = "wasm32")]
            let result = req.send_async(ureq::SendBody::from_reader(&mut reader)).await;
            self.invalidate_inflight_gets();
            if reader.stopped {
                return Err(UploadError::Aborted);
            }
            let mut resp = result.map_err(|e| match e {
                ureq::Error::Timeout(_) => UploadError::failed("Upload timed out waiting for server response"),
                _ => failed(None),
            })?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                return Err(UploadError::Redirected(status));
            }
            if matches!(status, 401 | 403) {
                #[cfg(target_arch = "wasm32")]
                {
                    let ct = resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    let www_authenticate = resp
                        .headers()
                        .get("www-authenticate")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let (bytes, _) = resp.into_body().into_parts();
                    if super::web::handle_auth_response(
                        self,
                        super::web::AuthResponse {
                            status,
                            from_info: false,
                            redirected: false,
                            content_type: &ct,
                            www_authenticate: www_authenticate.as_deref(),
                            body: super::web::AuthBody::Bytes(&bytes),
                        },
                    ) {
                        return Err(UploadError::Redirected(status));
                    }
                }
                return Err(UploadError::Unauthorized(status));
            }
            if !(200..300).contains(&status) {
                return Err(failed(Some(status)));
            }
            let content_type = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if content_type.split(';').next().is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html")) {
                return Err(UploadError::Redirected(status));
            }
            let text = read_response_bounded(resp.body_mut(), reader.sent, reader.report)?;
            let written = crate::json::from_str::<WriteResponse>(&text)
                .map_err(|_| failed(None))?
                .data
                .path;
            crate::servers::fs::invalidate_file(&self.base, directory, &target);
            if written != target {
                crate::servers::fs::invalidate_file(&self.base, directory, &written);
            }
            Ok(written)
        })
    }
}

#[derive(Deserialize)]
struct InfoResponse {
    #[serde(default)]
    paths: Option<InfoPaths>,
}

#[derive(Deserialize)]
struct InfoPaths {
    #[serde(default)]
    tmp: Option<String>,
}

#[derive(Deserialize)]
struct WriteResponse {
    data: WriteResponseData,
}

#[derive(Deserialize)]
struct WriteResponseData {
    path: String,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_info_tmp(bytes: &[u8]) -> Result<Option<String>, String> {
    crate::json::from_slice::<Option<InfoResponse>>(bytes)
        .map(|info| info.and_then(|i| i.paths).and_then(|p| p.tmp))
        .map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn read_response_bounded(body: &mut ureq::Body, sent: u64, report: &mut dyn FnMut(u64) -> bool) -> Result<String, UploadError> {
    let deadline = Instant::now() + UPLOAD_RESPONSE_TIMEOUT;
    let mut reader = body.as_reader().take(MAX_UPLOAD_RESPONSE_BYTES);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if !report(sent) {
            return Err(UploadError::Aborted);
        }
        if Instant::now() >= deadline {
            return Err(UploadError::failed("Upload timed out waiting for server response"));
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                if !report(sent) {
                    return Err(UploadError::Aborted);
                }
                return Err(UploadError::failed("Upload timed out waiting for server response"));
            }
            Err(_) => return Err(UploadError::failed("Upload failed")),
        }
    }
    String::from_utf8(bytes).map_err(|_| UploadError::failed("Upload failed"))
}

#[cfg(target_arch = "wasm32")]
fn read_response_bounded(body: &mut ureq::Body, _sent: u64, _report: &mut dyn FnMut(u64) -> bool) -> Result<String, UploadError> {
    body.with_config()
        .limit(64 << 10)
        .read_to_string()
        .map_err(|_| UploadError::failed("Upload failed"))
}

/// The body as it's read for sending, counting what has gone.
struct Progress<'a> {
    body: &'a mut dyn Read,
    sent: u64,
    report: &'a mut dyn FnMut(u64) -> bool,
    stopped: bool,
}

impl Read for Progress<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stopped {
            return Err(std::io::Error::other("upload aborted"));
        }
        let n = self.body.read(buf)?;
        self.sent += n as u64;
        if !(self.report)(self.sent) {
            self.stopped = true;
            return Err(std::io::Error::other("upload aborted"));
        }
        Ok(n)
    }
}
