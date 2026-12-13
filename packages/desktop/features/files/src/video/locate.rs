//! Where a video file is read from: open-codec detection, the server read route, and the stream source.

/// Open-codec web video containers (`.webm`, `.ogv`) that the embedded Chromium browser can
/// decode natively (VP8/VP9/AV1, Opus/Vorbis/Theora) even when the OS native player cannot.
pub fn is_open_web_video(path: &str) -> bool {
    let open_ext = |ext: &str| ext.eq_ignore_ascii_case("webm") || ext.eq_ignore_ascii_case("ogv");
    opencode_kit::path::basename(path).rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && open_ext(ext))
}

fn lowercase_ext(path: &str) -> String {
    let ext = opencode_kit::path::basename(path).rsplit('.').next().unwrap_or("");
    if ext.bytes().any(|b| b.is_ascii_uppercase()) { ext.to_ascii_lowercase() } else { ext.to_owned() }
}

/// Builds the `/api/fs/read/...` path and lowercase file extension for downloading remote media
/// via `Authorization` HTTP headers (never `auth_token` query parameters).
pub fn remote_read_request(directory: &str, path: &str) -> (String, String) {
    use opencode_search::query::{encode_fs_path, percent_encode};
    // A machine's file streams over the server's machine route, wherever the server is.
    if let Some(p) = opencode_kit::machine_path::parse(path) {
        return (opencode_kit::client::machine_file_route(path), lowercase_ext(p.path));
    }
    // Outside-workspace absolute paths are read with their own parent folder as the Location
    // (`packages/app/src/workspaces/files/model.tsx:169-175`, `features/files/src/data.rs:97-102`).
    let (directory, rel) = if let Some(rel) = opencode_kit::path::strip_dir(path, directory) {
        (directory, rel)
    } else if opencode_kit::path::is_absolute(path) {
        let folder = opencode_kit::path::parent(path);
        (if folder.is_empty() { "/" } else { folder }, opencode_kit::path::basename(path))
    } else {
        (directory, path)
    };
    let normalized = rel.replace('\\', "/");
    let req = format!("/api/fs/read/{}?location%5Bdirectory%5D={}", encode_fs_path(&normalized), percent_encode(directory));
    (req, lowercase_ext(rel))
}

/// Workspace movie source shared by the file viewer and chat; never fetch the entire file, never
/// embed credentials (`auth_token`) in URLs (`packages/app/src/runtime/server/api.ts:45-56`), and
/// verify the whole local path before handing it to `rune::Player`. On native local servers
/// (or with no server), a rejected path returns `None` with no fallback to `/api/fs/read/...`
/// so symlinks and junctions cannot bypass confinement. On password-protected remote servers,
/// returns `None` so callers download media via `Authorization` headers (`TempMediaFile`) instead.
pub fn source(server: Option<&opencode_kit::client::Server>, directory: &str, path: &str) -> Option<String> {
    let stream_url = |s: &opencode_kit::client::Server| {
        let (req, _) = remote_read_request(directory, path);
        s.stream_url(&req)
    };
    // A machine's file is on no disk here, local server or not.
    if crate::data::is_machine_file(path) {
        return server.and_then(stream_url);
    }
    #[cfg(target_arch = "wasm32")]
    {
        return server.and_then(stream_url);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(s) = server.filter(|s| !s.is_local()) {
            return stream_url(s);
        }
        // As in packages/app/src/workspaces/files/model.tsx, an absolute video names
        // the file itself. Verify it just like an absolute PDF, without granting a folder.
        if opencode_kit::path::is_absolute(path) {
            return browser_policy::verify_local_path(path).ok().filter(|v| v.is_file).map(|v| v.path);
        }
        let candidate = std::path::Path::new(directory).join(path).to_string_lossy().into_owned();
        browser_policy::verify_within_root(&candidate, directory, true)
    }
}
