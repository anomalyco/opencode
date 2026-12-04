//! Files on the server's machines (`crate::machine_path`), read and listed through the server:
//! `GET /api/experimental/machine/file/read?path=…` streams one (ranged, with `ETag` and its
//! type), `GET /api/experimental/machine/file/list?path=…` lists a folder, each entry its full
//! machine path, folders first. A relative path is 400, an unknown machine or a missing file
//! 404, an offline machine 503.

use super::{Server, encode_component};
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
        Some(format!("{}/{}", self.base.trim_end_matches('/'), path.trim_start_matches('/')))
    }

    /// Requests a signed read URL for machine file `path` so media players can stream range
    /// requests on password-protected servers without embedding credentials (`opencode#68279`).
    pub fn machine_file_ticket(&self, path: &str) -> Result<MachineFileTicket, WireError> {
        let req = route("ticket", path);
        let v = self.write("POST", &req, None)?;
        let raw = v["data"]["url"]
            .as_str()
            .ok_or_else(|| WireError::new("POST", &req, WireKind::Shape("missing machine file ticket url".into())))?;
        let url = self
            .server_relative_url(raw)
            .ok_or_else(|| WireError::new("POST", &req, WireKind::Shape("invalid machine file ticket url".into())))?;
        let expires = v["data"]["expires"].as_u64();
        Ok(MachineFileTicket { url, expires })
    }

    /// Probes a ticketed read URL with `HEAD` without `Authorization`, matching how a media
    /// element reads it (`headStreamedFile`, `packages/app/src/workspaces/files/model.tsx:265`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn head_ticket_ok(&self, url: &str) -> bool {
        self.agent()
            .head(url)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build()
            .call()
            .is_ok_and(|r| (200..300).contains(&r.status().as_u16()))
    }

    /// Machine file `path`'s bytes.
    pub fn machine_file(&self, path: &str) -> Result<Vec<u8>, WireError> {
        self.get_bytes(&machine_file_route(path))
    }

    /// Machine folder `path`'s entries: each one's machine path and whether it's a folder.
    pub fn machine_files(&self, path: &str) -> Result<Vec<(String, bool)>, WireError> {
        let v = self.get(&route("list", path))?;
        Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e["path"].as_str()?.to_owned(), e["type"].as_str() == Some("directory"))))
            .collect())
    }
}
