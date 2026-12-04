//! Files on the server's machines (`crate::machine_path`), read and listed through the server:
//! `GET /api/experimental/machine/file/read?path=…` streams one (ranged, with `ETag` and its
//! type), `GET /api/experimental/machine/file/list?path=…` lists a folder, each entry its full
//! machine path, folders first. A relative path is 400, an unknown machine or a missing file
//! 404, an offline machine 503.

use super::{Server, encode_component};
use crate::machine_path;
use crate::wire_error::WireError;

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
