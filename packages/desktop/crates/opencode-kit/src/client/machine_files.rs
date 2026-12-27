//! Files on the server's machines (`crate::machine_path`), read and listed through the server:
//! `GET /api/experimental/machine/file/read?path=…` streams one (ranged, with `ETag` and its
//! type), `GET /api/experimental/machine/file/list?path=…` lists a folder, each entry its full
//! machine path, folders first. A relative path is 400, an unknown machine or a missing file
//! 404, an offline machine 503.

use serde_json::Value;

use super::{Server, encode_component};
use crate::async_task::BoxFuture;
use crate::machine_path;
use crate::wire_error::{WireError, WireKind};

/// A signed read URL for one machine file, valid across range requests without credentials
/// (`POST /api/experimental/machine/file/ticket`, `opencode#68279`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineFileTicket {
    /// Full URL under the server's base path, carrying `ticket=` when the server has a password.
    pub url: String,
    /// When the ticket expires in Unix epoch milliseconds, if bounded.
    pub expires: Option<u64>,
}

/// The read route for machine path `path`, its Windows path sent with `/` separators. Media
/// players stream it (`Server::stream_url`), asking ranges.
pub fn machine_file_route(path: &str) -> String {
    route("read", path)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn route(op: &str, path: &str) -> String {
    let path = machine_path::canonical(path).unwrap_or_else(|| path.to_owned());
    format!("/api/experimental/machine/file/{op}?path={}", encode_component(&path))
}

impl Server {
    /// Resolves a server-relative path returned by the server (such as a ticketed machine file
    /// read URL) under `self.base`, preserving any base path prefix (`serverRelativeUrl`,
    /// `packages/app/src/runtime/server/api.ts:71-73`, `opencode#68279`). Refuses non-relative
    /// or protocol-relative URLs.
    pub fn server_relative_url(&self, path: &str) -> Option<String> {
        if !path.starts_with('/') || path.starts_with("//") {
            return None;
        }
        Some([self.base.trim_end_matches('/'), "/", path.trim_start_matches('/')].concat())
    }

    /// Requests a signed read URL for machine file `path` so media players can stream range
    /// requests on password-protected servers without embedding credentials (`opencode#68279`).
    pub async fn machine_file_ticket(&self, path: &str) -> Result<MachineFileTicket, WireError> {
        self.machine_file_ticket_boxed(path).await
    }

    // Cold machine-file methods are outlined behind `BoxFuture` (`Pin<Box<dyn Future>>`, `+ Send`
    // on native, `!Send`-compatible on `wasm32`) to keep duplicated `Server` HTTP futures out of
    // callers.
    #[cold]
    #[inline(never)]
    fn machine_file_ticket_boxed<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<MachineFileTicket, WireError>> {
        Box::pin(async move {
            let req = route("ticket", path);
            let res = self.write("POST", &req, None).await;
            finish_machine_file_ticket(self, &req, res)
        })
    }

    /// Probes a signed read URL with `HEAD` without `Authorization`, matching how a media
    /// element reads it (`headStreamedFile`, `packages/app/src/workspaces/files/model.tsx`).
    /// Returns `Some(server_now_ms)` on 2xx, parsing the HTTP `Date` header when exposed so
    /// expiry timing avoids client/server clock skew (`opencode#68381`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn head_ticket(&self, url: &str) -> Option<Option<u64>> {
        let agent = self.agent();
        let timeout = std::time::Duration::from_secs(10);
        let resp = super::http::call_idempotent(Some(timeout), || {
            agent
                .head(url)
                .config()
                .timeout_global(Some(timeout))
                .build()
        })
        .ok()?;
        if !(200..300).contains(&resp.status().as_u16()) {
            return None;
        }
        let server_now_ms = resp
            .headers()
            .get("date")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_date_ms);
        Some(server_now_ms)
    }

    /// Machine file `path`'s bytes.
    pub async fn machine_file(&self, path: &str) -> Result<Vec<u8>, WireError> {
        self.machine_file_boxed(path).await
    }

    #[cold]
    #[inline(never)]
    fn machine_file_boxed<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, WireError>> {
        Box::pin(async move { self.get_bytes(&machine_file_route(path)).await })
    }

    /// Machine file `path`'s bytes up to `limit` bytes (for large binary viewers such as PDFs).
    pub async fn machine_file_with_limit(&self, path: &str, limit: u64) -> Result<Vec<u8>, WireError> {
        self.machine_file_with_limit_boxed(path, limit).await
    }

    #[cold]
    #[inline(never)]
    fn machine_file_with_limit_boxed<'a>(&'a self, path: &'a str, limit: u64) -> BoxFuture<'a, Result<Vec<u8>, WireError>> {
        Box::pin(async move { self.get_bytes_with_limit(&machine_file_route(path), limit).await })
    }

    /// Machine folder `path`'s entries: each one's machine path and whether it's a folder.
    pub async fn machine_files(&self, path: &str) -> Result<Vec<(String, bool)>, WireError> {
        self.machine_files_boxed(path).await
    }

    #[cold]
    #[inline(never)]
    fn machine_files_boxed<'a>(&'a self, path: &'a str) -> BoxFuture<'a, MachineFilesResult> {
        Box::pin(async move {
            let req = route("list", path);
            let res = self.get(&req).await;
            drop(req);
            finish_machine_files(res)
        })
    }
}

type MachineFilesResult = Result<Vec<(String, bool)>, WireError>;

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_machine_file_ticket(
    server: &Server,
    req: &str,
    res: Result<Value, WireError>,
) -> Result<MachineFileTicket, WireError> {
    let v = res?;
    let raw = v["data"]["url"]
        .as_str()
        .ok_or_else(|| WireError::new("POST", req, WireKind::Shape("missing machine file ticket url".into())))?;
    let url = server
        .server_relative_url(raw)
        .ok_or_else(|| WireError::new("POST", req, WireKind::Shape("invalid machine file ticket url".into())))?;
    let expires = v["data"]["expires"].as_u64();
    Ok(MachineFileTicket { url, expires })
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_machine_files(res: Result<Value, WireError>) -> Result<Vec<(String, bool)>, WireError> {
    let v = res?;
    Ok(v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["path"].as_str()?.to_owned(), e["type"].as_str() == Some("directory"))))
        .collect())
}

/// Parses an RFC 7231 IMF-fixdate HTTP `Date` header (e.g. `Fri, 04 Dec 2026 22:31:48 GMT`) into
/// Unix epoch milliseconds (`opencode#68381`).
#[cfg(not(target_arch = "wasm32"))]
fn parse_http_date_ms(header: &str) -> Option<u64> {
    let (_, rest) = header.trim().split_once(',')?;
    let mut parts = rest.split_ascii_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month: u32 = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let time = parts.next()?;
    let tz = parts.next()?;
    if parts.next().is_some() || !tz.eq_ignore_ascii_case("GMT") {
        return None;
    }
    let mut hms = time.split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let minute: u64 = hms.next()?.parse().ok()?;
    let second: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || !(1970..=9999).contains(&year) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let secs = days.checked_mul(86_400)? + (hour * 3_600 + minute * 60 + second) as i64;
    u64::try_from(secs).ok()?.checked_mul(1_000)
}
