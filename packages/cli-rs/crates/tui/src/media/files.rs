//! Where media bytes come from (`packages/tui/src/component/media/file.ts`): this machine, the media files, or the
//! server. Everything here runs on the app's runtime or a blocking worker, never on the UI thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine;
use futures_util::FutureExt;
use futures_util::StreamExt;
use futures_util::future::{BoxFuture, Shared};
use opencode_api::calls;
use opencode_api::client::{Call, Client};
use opencode_api::error::Error as ApiError;
use opencode_api::generated::{
    BlobID, ExperimentalBlobContentInput, ExperimentalMediaGetInput, FileNotFoundError, FileReadInput,
    LocationQueryInput, MediaHash, SessionID, SessionMessageGetInput, SessionMessageID,
};
use opencode_plugin::image::Pixels;
use opencode_tui_ui::prompt_input::attach::data_uri;

use tokio::io::AsyncWriteExt;

use super::model::{MEDIA_EXTENSIONS, MediaItem, blob, lazy, location_path, media_hash, message_media, percent_decode};
use opencode_util::path::Flavor;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// `MEDIA_FILE_LIMITS`.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A file unused for this long goes.
    pub unused: Duration,
    /// Then the least recently used go until the rest fit.
    pub bytes: u64,
    /// A temporary file this old is left over from a write that never finished; a younger one may be being written.
    pub temporary: Duration,
}

pub const LIMITS: Limits = Limits { unused: Duration::from_secs(7 * 24 * 60 * 60), bytes: 2 << 30, temporary: DAY };

/// `createMediaFiles`: content-addressed files under `directory`, named `<sha256><extension>`. Each is written to a
/// temporary name and renamed into place, so a reader never opens a partial file. Creating them prunes the directory
/// on a worker thread, and a write waits for that.
#[derive(Clone)]
pub struct MediaFiles {
    directory: PathBuf,
    pruned: Arc<(Mutex<bool>, Condvar)>,
    /// The reads of whole messages in flight or just done, by message, so the files of one message read it once.
    messages: Arc<Mutex<Vec<(String, MessageRead)>>>,
}

/// A read of a message's inline files into the media files, which every file of the message waits for.
type MessageRead = Shared<BoxFuture<'static, Result<(), String>>>;

impl MediaFiles {
    pub fn new(directory: PathBuf, limits: Limits) -> Self {
        let pruned = Arc::new((Mutex::new(false), Condvar::new()));
        let (dir, done) = (directory.clone(), pruned.clone());
        let spawned = std::thread::Builder::new().name("media-prune".into()).spawn(move || {
            prune(&dir, limits, SystemTime::now());
            *done.0.lock().unwrap_or_else(|poison| poison.into_inner()) = true;
            done.1.notify_all();
        });
        if spawned.is_err() {
            *pruned.0.lock().unwrap_or_else(|poison| poison.into_inner()) = true;
        }
        Self { directory, pruned, messages: Arc::default() }
    }

    fn wait_pruned(&self) {
        let (done, wake) = &*self.pruned;
        let mut done = done.lock().unwrap_or_else(|poison| poison.into_inner());
        while !*done {
            done = wake.wait(done).unwrap_or_else(|poison| poison.into_inner());
        }
    }

    /// The file for `hash`, touched as a use, when it exists. Blocks.
    pub fn existing(&self, hash: &str, extension: &str) -> Option<PathBuf> {
        self.wait_pruned();
        let file = self.directory.join(format!("{hash}{extension}"));
        let touched = std::fs::File::options().write(true).open(&file).and_then(|f| f.set_modified(SystemTime::now()));
        touched.is_ok().then_some(file)
    }

    /// The file for `name`, and a temporary one to rename to it once written.
    fn paths(&self, name: &str, extension: &str) -> (PathBuf, PathBuf) {
        let temporary = format!("{name}{extension}.{}.tmp", opencode_local::id::v4());
        (self.directory.join(format!("{name}{extension}")), self.directory.join(temporary))
    }

    /// Writes `bytes` as the file for `hash` unless it exists. Blocks.
    pub fn ensure(&self, hash: &str, extension: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        if let Some(file) = self.existing(hash, extension) {
            return Ok(file);
        }
        let (file, temporary) = self.paths(hash, extension);
        std::fs::create_dir_all(&self.directory)?;
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, &file))
            .inspect_err(|_| drop(std::fs::remove_file(&temporary)))?;
        Ok(file)
    }

    /// Writes `bytes` under their own hash. Blocks.
    pub fn write(&self, bytes: &[u8], extension: &str) -> std::io::Result<PathBuf> {
        self.ensure(&opencode_util::hash::sha256_hex(bytes), extension, bytes)
    }
}

/// `pruneMediaFiles`: removes the files unused for `limits.unused`, then the least recently used until the rest fit
/// in `limits.bytes`, and leftover temporary files. Every TUI on this machine shares the directory, so a file another
/// one removes first is skipped.
pub fn prune(directory: &Path, limits: Limits, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    let mut files: Vec<(PathBuf, bool, u64, SystemTime)> = entries
        .flatten()
        .filter_map(|entry| {
            let info = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            let temporary = entry.file_name().to_string_lossy().ends_with(".tmp");
            Some((entry.path(), temporary, info.len(), info.modified().ok()?))
        })
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.3));
    let age = |used: SystemTime| now.duration_since(used).unwrap_or_default();
    let mut total = 0;
    for (file, temporary, size, used) in files {
        let remove = if temporary {
            age(used) > limits.temporary
        } else if age(used) > limits.unused {
            true
        } else {
            total += size;
            total > limits.bytes
        };
        if remove {
            drop(std::fs::remove_file(file));
        }
    }
}

/// `MediaSources`.
#[derive(Clone)]
pub struct Sources {
    pub files: MediaFiles,
    /// The server runs on this machine, so `file://` uris name local files.
    pub local_server: bool,
    pub client: Client,
}

/// `resolveVideoFile`: a local path a video player can open: the item's own file, or its bytes copied into the media
/// files.
pub async fn video_file(item: MediaItem, sources: Sources) -> Result<PathBuf, String> {
    match open(item, sources, None, None).await {
        Ok(Some(origin)) => Ok(origin.path),
        Ok(None) | Err(Refused::TooLarge) => Err("No file".into()),
        Err(Refused::Failed(error)) => Err(error),
    }
}

/// The most a tile downloads by itself. An MP4 often has its index at the end, and its still needs the frames since the
/// last key frame, so a part of the file is not enough: a larger one is read once the viewer opens it.
const TILE_BYTES: u64 = 8 << 20;

/// A video's local file, and which version of it that is: two reads with one version have the same bytes.
pub struct Origin {
    pub path: PathBuf,
    pub version: String,
}

pub enum Refused {
    /// Larger than a tile downloads.
    TooLarge,
    Failed(String),
}

impl<E: std::fmt::Display> From<E> for Refused {
    fn from(error: E) -> Self {
        Self::Failed(error.to_string())
    }
}

/// [`video_file`] for a tile, which downloads at most [`TILE_BYTES`]; `None` while the file is still at `version`.
pub async fn tile_file(item: MediaItem, sources: Sources, version: Option<String>) -> Result<Option<Origin>, Refused> {
    open(item, sources, Some(TILE_BYTES), version).await
}

/// Whether the item may name a file, whose bytes can change under the same name.
pub fn names_file(item: &MediaItem) -> bool {
    item.path.is_some() || item.source.is_some() || item.uri.starts_with("file:")
}

/// The version of a data URI's file: its bytes are in the URI.
const DATA: &str = "data";

async fn open(
    item: MediaItem,
    sources: Sources,
    limit: Option<u64>,
    version: Option<String>,
) -> Result<Option<Origin>, Refused> {
    let item = resolve(item, &sources).await?;
    if let Some(path) = local_file(&item, sources.local_server).await {
        let info = tokio::fs::metadata(&path).await?;
        let modified = info.modified().ok().and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        let found = format!("{}-{}", info.len(), modified.unwrap_or_default().as_nanos());
        return Ok((version.as_ref() != Some(&found)).then_some(Origin { path, version: found }));
    }
    let extension = extension(&item);
    // A blob, media ref or data URI never changes, so its version is its key or `DATA` and reads nothing again.
    if let Some((blob_id, hash)) = blob(&item.uri) {
        let key = hash.unwrap_or(blob_id);
        if version.as_deref() == Some(key) {
            return Ok(None);
        }
        let input = ExperimentalBlobContentInput { blob_id: BlobID(blob_id.to_owned()) };
        let call = calls::experimental_blob_content(&input);
        let origin = download(&sources, call.try_into()?, (Some(key), extension), limit, None).await?;
        return Ok(origin.map(|origin| Origin { version: key.to_owned(), ..origin }));
    }
    if let Some(hash) = media_hash(&item.uri) {
        if version.as_deref() == Some(hash) {
            return Ok(None);
        }
        let call = calls::experimental_media_get(&ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) });
        let origin = download(&sources, call.try_into()?, (Some(hash), extension), limit, None).await?;
        return Ok(origin.map(|origin| Origin { version: hash.to_owned(), ..origin }));
    }
    if !item.uri.starts_with("data:") {
        let call = calls::file_read(&server_file(&item)?);
        return download(&sources, call.try_into()?, (None, extension), limit, version).await;
    }
    if version.as_deref() == Some(DATA) {
        return Ok(None);
    }
    let (meta, payload) = item.uri.split_once(',').unwrap_or_default();
    if !meta.ends_with(";base64") {
        return Err(Refused::Failed("Only base64 data URIs hold video".into()));
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload.trim())?;
    let files = sources.files.clone();
    let path = blocking(move || files.write(&bytes, extension).map_err(|error| error.to_string())).await?;
    Ok(Some(Origin { path, version: DATA.to_owned() }))
}

/// Extra extensions indexed by `session_asset` beyond `MEDIA_EXTENSIONS` (which stays aligned with TypeScript).
const EXTRA_EXTENSIONS: &[(&str, &str)] = &[
    (".webm", "video/webm"),
    (".mkv", "video/x-matroska"),
    (".avi", "video/x-msvideo"),
    (".ogv", "video/ogg"),
    (".svg", "image/svg+xml"),
    (".avif", "image/avif"),
    (".bmp", "image/bmp"),
    (".tif", "image/tiff"),
    (".tiff", "image/tiff"),
    (".heic", "image/heic"),
    (".heif", "image/heif"),
    (".ico", "image/x-icon"),
];

/// The extension of the item's file in the media files.
fn extension(item: &MediaItem) -> &'static str {
    let all = || MEDIA_EXTENSIONS.iter().chain(EXTRA_EXTENSIONS);
    let mime = item.mime.to_lowercase();
    if let Some((ext, _)) = all().find(|(_, known)| *known == mime) {
        return ext;
    }
    let named = item.path.as_deref().or(item.name.as_deref()).unwrap_or_default();
    let base = Flavor::NATIVE.basename(named);
    let ext = base.rfind('.').filter(|dot| *dot > 0).map(|dot| base[dot..].to_lowercase());
    ext.and_then(|ext| all().find(|(known, _)| *known == ext).map(|(known, _)| *known)).unwrap_or(".mp4")
}

/// A [`lazy`] item as its file in the media files, unless the file it was read from is here: from there, or from its
/// message. The server sends that whole, so it is read once for all its files, which go to the media files.
async fn resolve(item: MediaItem, sources: &Sources) -> Result<MediaItem, String> {
    let Some((session, hash)) = lazy(&item.uri) else { return Ok(item) };
    if local_file(&item, sources.local_server).await.is_some() {
        return Ok(item);
    }
    let (files, name, extension) = (sources.files.clone(), hash.to_owned(), extension(&item));
    let existing = || {
        let (files, name) = (files.clone(), name.clone());
        blocking(move || Ok(files.existing(&name, extension)))
    };
    let path = match existing().await? {
        Some(path) => path,
        None => match try_media_blob(sources, hash, extension).await? {
            Some(path) => path,
            None => {
                let message = item.id.split(':').next().unwrap_or_default();
                read_message(sources, session, message).await?;
                existing().await?.ok_or_else(|| format!("{message} no longer holds this file"))?
            }
        },
    };
    Ok(MediaItem { path: Some(path.to_string_lossy().into_owned()), ..item })
}

/// Writes the inline files of `message` to the media files, under the hash of their bytes. The message goes once
/// they are written.
async fn read_message(sources: &Sources, session: &str, message: &str) -> Result<(), String> {
    let read = {
        let mut reads = sources.files.messages.lock().unwrap_or_else(|poison| poison.into_inner());
        match reads.iter().find(|(id, _)| id == message) {
            Some((_, read)) => read.clone(),
            None => {
                let (client, files) = (sources.client.clone(), sources.files.clone());
                let input = SessionMessageGetInput {
                    session_id: SessionID(session.to_owned()),
                    message_id: SessionMessageID(message.to_owned()),
                };
                let read = async move {
                    let message = client.session_message_get(&input).await.map_err(|error| error.to_string())?;
                    blocking(move || {
                        for item in message_media(&message, None, false) {
                            if let Some(bytes) = item.uri.starts_with("data:").then(|| data_uri(&item.uri)).flatten() {
                                files.write(&bytes, extension(&item)).map_err(|error| error.to_string())?;
                            }
                        }
                        Ok(())
                    })
                    .await
                };
                if reads.len() == 2 {
                    drop(reads.remove(0));
                }
                let read = read.boxed().shared();
                reads.push((message.to_owned(), read.clone()));
                read
            }
        }
    };
    let result = read.await;
    if result.is_err() {
        sources.files.messages.lock().unwrap_or_else(|poison| poison.into_inner()).retain(|(id, _)| id != message);
    }
    result
}

/// Streams the reply to `call` into the media files, without holding it in memory: under `hash`, else under the URL and
/// its ETag. A file already there is not read again. `None` when the server still has `version`.
async fn download(
    sources: &Sources,
    mut call: Call,
    (hash, extension): (Option<&str>, &'static str),
    limit: Option<u64>,
    version: Option<String>,
) -> Result<Option<Origin>, Refused> {
    let existing = |name: String| {
        let files = sources.files.clone();
        blocking(move || Ok(files.existing(&name, extension)))
    };
    if let Some(hash) = hash
        && let Some(path) = existing(hash.to_owned()).await?
    {
        return Ok(Some(Origin { path, version: String::new() }));
    }
    call.headers.extend(version.filter(|version| !version.is_empty()).map(|tag| ("if-none-match".to_owned(), tag)));
    let request = sources.client.prepare(call)?;
    let url = request.url.to_string();
    let mut response = sources.client.transport().send(request).await?;
    match response.status {
        200 => {}
        304 => return Ok(None),
        status => return Err(Refused::Failed(format!("{url}: {status}"))),
    }
    let over = |bytes: u64| limit.is_some_and(|limit| bytes > limit);
    if response.header("content-length").and_then(|length| length.parse().ok()).is_some_and(over) {
        return Err(Refused::TooLarge);
    }
    let tag = response.header("etag").unwrap_or_default().to_owned();
    let name = match hash {
        Some(hash) => hash.to_owned(),
        None if tag.is_empty() => opencode_local::id::v4().to_string(),
        None => opencode_util::hash::sha256_hex(format!("{url}\n{tag}").as_bytes()),
    };
    if let Some(path) = existing(name.clone()).await? {
        return Ok(Some(Origin { path, version: tag }));
    }
    let (path, temporary) = sources.files.paths(&name, extension);
    tokio::fs::create_dir_all(&sources.files.directory).await?;
    let written = async {
        let mut file = tokio::fs::File::create(&temporary).await?;
        let mut bytes = 0;
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk?;
            bytes += chunk.len() as u64;
            if over(bytes) {
                return Err(Refused::TooLarge);
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);
        Ok(tokio::fs::rename(&temporary, &path).await?)
    }
    .await;
    if let Err(refused) = written {
        drop(tokio::fs::remove_file(&temporary).await);
        return Err(refused);
    }
    Ok(Some(Origin { path, version: tag }))
}

/// `resolveImageSource`: the bytes an image view decodes: its own file, a data URI, or the bytes of a media ref or
/// server file.
pub async fn image_bytes(item: MediaItem, sources: Sources) -> Result<Vec<u8>, String> {
    let item = resolve(item, &sources).await?;
    if let Some(file) = local_file(&item, sources.local_server).await {
        return tokio::fs::read(file).await.map_err(|error| error.to_string());
    }
    if item.uri.starts_with("data:") {
        return data_uri(&item.uri).ok_or_else(|| "Invalid data URI".into());
    }
    if let Some((blob_id, hash)) = blob(&item.uri) {
        return read_blob(&sources, blob_id, hash, extension(&item)).await;
    }
    if let Some(hash) = media_hash(&item.uri) {
        return read_media(&sources.client, hash).await;
    }
    read_server_file(&item, &sources.client).await
}

/// `item`'s picture, decoded off the UI thread: scaled down to cover `target` pixels, or whole without one. The
/// encoded bytes go once it is decoded. Two decode at a time: each holds the whole picture while it does, 32 MB for 8
/// megapixels, and a row of tiles scrolling in would otherwise decode all of them at once.
pub async fn picture(item: MediaItem, sources: Sources, target: Option<(u32, u32)>) -> Result<Pixels, String> {
    static DECODING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let bytes = image_bytes(item, sources).await?;
    let _turn = DECODING.acquire().await.map_err(|error| error.to_string())?;
    blocking(move || {
        let pixels = match target {
            Some(target) => opencode_plugin::image::thumbnail(&bytes, target),
            None => opencode_plugin::image::decode(&bytes),
        };
        pixels.ok_or_else(|| "The picture does not decode".into())
    })
    .await
}

async fn blocking<T: Send + 'static>(run: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(run).await.map_err(|error| error.to_string())?
}

/// A draft's path, or the file a sent attachment was read from, may be gone while its uri still holds the bytes.
async fn local_file(item: &MediaItem, local_server: bool) -> Option<PathBuf> {
    let exists = |file: PathBuf| async move {
        tokio::fs::metadata(&file).await.ok().filter(|info| info.is_file()).map(|_| file)
    };
    if let Some(path) = &item.path
        && let Some(file) = exists(PathBuf::from(path)).await
    {
        return Some(file);
    }
    let uri = if item.uri.starts_with("file:") { Some(&*item.uri) } else { item.source.as_deref() };
    let file =
        uri.filter(|_| local_server).and_then(|uri| opencode_api::js::parse_url(uri).ok()?.to_file_path().ok())?;
    exists(file).await
}

async fn read_blob(
    sources: &Sources,
    blob_id: &str,
    hash: Option<&str>,
    extension: &'static str,
) -> Result<Vec<u8>, String> {
    let key = hash.unwrap_or(blob_id);
    let input = ExperimentalBlobContentInput { blob_id: BlobID(blob_id.to_owned()) };
    let call: Call =
        calls::experimental_blob_content(&input).try_into().map_err(|error: ApiError| error.to_string())?;
    let origin = download(sources, call, (Some(key), extension), None, None).await.map_err(|error| match error {
        Refused::TooLarge => "No file".into(),
        Refused::Failed(message) => message,
    })?;
    let path = origin.ok_or_else(|| "No file".to_owned())?.path;
    tokio::fs::read(path).await.map_err(|error| error.to_string())
}

/// Tries `/api/experimental/media/:hash` for legacy blobs before falling back to reading the whole message.
async fn try_media_blob(sources: &Sources, hash: &str, extension: &'static str) -> Result<Option<PathBuf>, String> {
    let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
    let call: Call = calls::experimental_media_get(&input).try_into().map_err(|error: ApiError| error.to_string())?;
    match sources.client.reply_bytes(call).await {
        Ok(bytes) => {
            let (files, name) = (sources.files.clone(), hash.to_owned());
            blocking(move || files.ensure(&name, extension, &bytes).map_err(|error| error.to_string())).await.map(Some)
        }
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn is_not_found(error: &ApiError) -> bool {
    match error {
        ApiError::Declared(declared) => declared.status == 404 || declared.is::<FileNotFoundError>(),
        ApiError::UnexpectedStatus { status } | ApiError::Status { status, .. } => *status == 404,
        _ => false,
    }
}

async fn read_media(client: &Client, hash: &str) -> Result<Vec<u8>, String> {
    let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
    client.experimental_media_get(&input).await.map(|bytes| bytes.to_vec()).map_err(|error| error.to_string())
}

/// `readServerFile`: a `file:` uri inside the item's Location, read through the server.
async fn read_server_file(item: &MediaItem, client: &Client) -> Result<Vec<u8>, String> {
    let input = server_file(item)?;
    client.file_read(&input).await.map(|bytes| bytes.to_vec()).map_err(|error| error.to_string())
}

/// The read of a `file:` uri inside the item's Location.
fn server_file(item: &MediaItem) -> Result<FileReadInput, String> {
    let unreadable = || format!("Cannot read {} from this terminal", item.uri);
    let url = opencode_api::js::parse_url(&item.uri).map_err(|_| unreadable())?;
    let location = item.location.as_ref().ok_or_else(unreadable)?;
    if url.scheme() != "file" || url.host_str().is_some_and(|host| !host.is_empty()) {
        return Err(unreadable());
    }
    let pathname = percent_decode(url.path()).ok_or_else(unreadable)?;
    let bytes = pathname.as_bytes();
    let drive = bytes.len() >= 4 && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && bytes[3] == b'/';
    let file = if drive { &pathname[1..] } else { pathname.as_str() };
    let relative = location_path(file, &location.directory.0)
        .ok_or_else(|| format!("{} lies outside {}", item.uri, location.directory.0))?;
    Ok(FileReadInput {
        location: Some(LocationQueryInput { directory: Some(location.directory.0.clone()) }),
        path: relative,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::MediaKind;
    use opencode_api::memory::{Memory, Route};

    fn item(uri: &str, mime: &str, name: Option<&str>) -> MediaItem {
        MediaItem {
            id: "msg_1:file:0".into(),
            kind: MediaKind::Image,
            mime: mime.into(),
            uri: uri.into(),
            name: name.map(str::to_owned),
            path: None,
            source: None,
            location: None,
        }
    }

    #[test]
    fn extension_preserves_extra_types() {
        assert_eq!(extension(&item("u", "video/webm", None)), ".webm");
        assert_eq!(extension(&item("u", "application/octet-stream", Some("clip.MKV"))), ".mkv");
        assert_eq!(extension(&item("u", "image/avif", None)), ".avif");
        assert_eq!(extension(&item("u", "application/octet-stream", Some("unknown"))), ".mp4");
    }

    #[tokio::test]
    async fn blob_caches_by_hash_and_lazy_tries_media_before_message() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let hash = opencode_util::hash::sha256_hex(b"blob-bytes");
        let legacy_hash = opencode_util::hash::sha256_hex(b"legacy-bytes");
        let inline_hash = opencode_util::hash::sha256_hex(b"inline-bytes");
        let inline_b64 = base64::engine::general_purpose::STANDARD.encode(b"inline-bytes");
        let memory = Memory::new(vec![
            Route::body(
                "GET",
                "/api/experimental/blob/blob_1/content",
                200,
                Some("image/png"),
                b"blob-bytes".as_slice(),
            ),
            Route::body(
                "GET",
                &format!("/api/experimental/media/{legacy_hash}"),
                200,
                Some("image/png"),
                b"legacy-bytes".as_slice(),
            ),
            Route::json(
                "GET",
                &format!("/api/experimental/media/{inline_hash}"),
                404,
                &serde_json::json!({ "_tag": "FileNotFoundError", "path": "x", "message": "missing" }),
            ),
            Route::json(
                "GET",
                "/api/session/ses_1/message/msg_1",
                200,
                &serde_json::json!({
                    "data": {
                        "id": "msg_1", "type": "user", "text": "", "time": { "created": 1 },
                        "files": [{ "mime": "image/png", "data": inline_b64, "source": { "type": "inline" } }]
                    }
                }),
            ),
        ]);
        let sources = Sources {
            files: MediaFiles::new(dir.path().to_path_buf(), LIMITS),
            local_server: false,
            client: Client::with_transport("http://opencode.local", Arc::new(memory.clone())).unwrap(),
        };

        let blob_item = item(&format!("blob:blob_1:{hash}"), "image/png", None);
        assert_eq!(image_bytes(blob_item.clone(), sources.clone()).await.unwrap(), b"blob-bytes");
        assert_eq!(image_bytes(blob_item, sources.clone()).await.unwrap(), b"blob-bytes");
        assert_eq!(memory.requests().iter().filter(|r| r.path.contains("/blob/")).count(), 1);

        let legacy_item = item(&format!("lazy:ses_1:{legacy_hash}"), "image/png", None);
        assert_eq!(image_bytes(legacy_item, sources.clone()).await.unwrap(), b"legacy-bytes");
        assert_eq!(memory.requests().iter().filter(|r| r.path.contains("/message/")).count(), 0);

        let inline_item = item(&format!("lazy:ses_1:{inline_hash}"), "image/png", None);
        assert_eq!(image_bytes(inline_item, sources).await.unwrap(), b"inline-bytes");
        assert_eq!(memory.requests().iter().filter(|r| r.path.contains("/message/")).count(), 1);
    }
}
