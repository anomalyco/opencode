//! Where media bytes come from (`packages/tui/src/component/media/file.ts`): this machine, the media files, or the
//! server. Everything here runs on the app's runtime or a blocking worker, never on the UI thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine;
use opencode_api::client::Client;
use opencode_api::generated::{ExperimentalMediaGetInput, FileReadInput, LocationQueryInput, MediaHash};

use super::model::{MEDIA_EXTENSIONS, MediaItem, location_path, media_hash, media_mime, percent_decode};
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
}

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
        Self { directory, pruned }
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

    /// Writes `bytes` as the file for `hash` unless it exists. Blocks.
    pub fn ensure(&self, hash: &str, extension: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        if let Some(file) = self.existing(hash, extension) {
            return Ok(file);
        }
        let file = self.directory.join(format!("{hash}{extension}"));
        std::fs::create_dir_all(&self.directory)?;
        let temporary = self.directory.join(format!("{hash}{extension}.{}.tmp", opencode_local::id::v4()));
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
    if let Some(file) = local_file(&item, sources.local_server).await {
        return Ok(file);
    }
    let find = |mime: &str| MEDIA_EXTENSIONS.iter().find(|(_, known)| *known == mime).map(|(extension, _)| *extension);
    let named = item.path.as_deref().or(item.name.as_deref()).unwrap_or_default();
    let extension =
        find(&item.mime.to_lowercase()).or_else(|| media_mime(named, Flavor::NATIVE).and_then(find)).unwrap_or(".mp4");
    let files = sources.files.clone();
    if let Some(hash) = media_hash(&item.uri).map(str::to_owned) {
        let cached = blocking({
            let (files, hash) = (files.clone(), hash.clone());
            move || Ok(files.existing(&hash, extension))
        })
        .await?;
        if let Some(file) = cached {
            return Ok(file);
        }
        let bytes = read_media(&sources.client, &hash).await?;
        return blocking(move || files.ensure(&hash, extension, &bytes).map_err(|error| error.to_string())).await;
    }
    let bytes = if item.uri.starts_with("data:") {
        let (meta, payload) = item.uri.split_once(',').unwrap_or_default();
        if !meta.ends_with(";base64") {
            return Err("Only base64 data URIs hold video".into());
        }
        base64::engine::general_purpose::STANDARD.decode(payload.trim()).map_err(|error| error.to_string())?
    } else {
        read_server_file(&item, &sources.client).await?
    };
    blocking(move || files.write(&bytes, extension).map_err(|error| error.to_string())).await
}

/// `resolveImageSource`: the bytes an image view decodes: its own file, a data URI, or the bytes of a media ref or
/// server file.
pub async fn image_bytes(item: MediaItem, sources: Sources) -> Result<Vec<u8>, String> {
    if let Some(file) = local_file(&item, sources.local_server).await {
        return tokio::fs::read(file).await.map_err(|error| error.to_string());
    }
    if item.uri.starts_with("data:") {
        return opencode_ui::prompt_input::attach::data_uri(&item.uri).ok_or_else(|| "Invalid data URI".into());
    }
    if let Some(hash) = media_hash(&item.uri) {
        return read_media(&sources.client, hash).await;
    }
    read_server_file(&item, &sources.client).await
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
    let uri = if item.uri.starts_with("file:") { Some(item.uri.as_str()) } else { item.source.as_deref() };
    let file =
        uri.filter(|_| local_server).and_then(|uri| opencode_api::js::parse_url(uri).ok()?.to_file_path().ok())?;
    exists(file).await
}

async fn read_media(client: &Client, hash: &str) -> Result<Vec<u8>, String> {
    let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
    client.experimental_media_get(&input).await.map(|bytes| bytes.to_vec()).map_err(|error| error.to_string())
}

/// `readServerFile`: a `file:` uri inside the item's Location, read through the server.
async fn read_server_file(item: &MediaItem, client: &Client) -> Result<Vec<u8>, String> {
    let unreadable = || format!("Cannot read {} from this terminal", item.uri);
    let url = opencode_api::js::parse_url(&item.uri).map_err(|_| unreadable())?;
    let location = item.location.as_ref().ok_or_else(unreadable)?;
    if url.scheme() != "file" || url.host_str().is_some_and(|host| !host.is_empty() && host != "localhost") {
        return Err(unreadable());
    }
    let pathname = percent_decode(url.path()).ok_or_else(unreadable)?;
    let bytes = pathname.as_bytes();
    let drive = bytes.len() >= 4 && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && bytes[3] == b'/';
    let file = if drive { &pathname[1..] } else { pathname.as_str() };
    let relative = location_path(file, &location.directory.0)
        .ok_or_else(|| format!("{} lies outside {}", item.uri, location.directory.0))?;
    let input = FileReadInput {
        location: Some(LocationQueryInput { directory: Some(location.directory.0.clone()) }),
        path: relative,
    };
    client.file_read(&input).await.map(|bytes| bytes.to_vec()).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_drops_stale_files_then_the_least_recent_over_the_budget() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let now = SystemTime::now();
        let write = |name: &str, size: usize, age: Duration| {
            let file = dir.path().join(name);
            std::fs::write(&file, vec![0; size]).unwrap();
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(now - age).unwrap();
        };
        write("old.mp4", 1, 8 * DAY);
        write("recent.mp4", 6, Duration::from_secs(10));
        write("older.mp4", 6, Duration::from_secs(20));
        write("stale.mp4.x.tmp", 1, 2 * DAY);
        write("fresh.mp4.x.tmp", 1, Duration::from_secs(1));
        prune(dir.path(), Limits { bytes: 10, ..LIMITS }, now);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["fresh.mp4.x.tmp", "recent.mp4"]);
    }
}
