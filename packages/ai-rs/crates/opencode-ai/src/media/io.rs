//! Media asset I/O helpers: `bytes`, `base64`, `data_url`, `chunks`, `materialize`, `file`, and `write`.
//!
//! Mirrors `packages/ai/src/media-io.ts`.

use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;

use crate::client::Client;
use crate::error::{AiError, Result};
use crate::schema::media::{MediaAsset, MediaSource, decode_base64_str, file_media_type};
use crate::schema::options::TimeoutOptions;
use crate::transport::{
    ExecutedResponse, HttpRequest, RedirectMode, RequestExecutor, TimedBodyStream,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_DOWNLOAD_REDIRECTS: usize = 10;

/// Download `url`, following credentialed redirects by hand so the asset's download headers and middleware only
/// reach the origin they were issued for. Uncredentialed downloads and hops to any other origin use the caller's
/// normal redirect-following client so custom proxies and CAs are preserved.
async fn download_url(
    executor: &RequestExecutor,
    url: &str,
    asset: &MediaAsset,
    timeouts: TimeoutOptions,
) -> Result<ExecutedResponse> {
    let has_credentials =
        !asset.download_headers().is_empty() || !asset.download_middlewares().is_empty();
    let mut current = url.to_owned();
    for _ in 0..=MAX_DOWNLOAD_REDIRECTS {
        let mut request = HttpRequest::new("GET", current.as_str());
        if !has_credentials || !asset.credentials_match_url(&current) {
            return executor.execute(request, timeouts, &[]).await;
        }
        for (k, v) in asset.download_headers() {
            request.set_header(k.clone(), v.clone());
        }
        request.redirect = RedirectMode::Manual;
        let response = executor
            .execute(request, timeouts, asset.download_middlewares())
            .await?;
        let Some(location) = matches!(response.status, 301 | 302 | 303 | 307 | 308)
            .then(|| response.header("location"))
            .flatten()
        else {
            return Ok(response);
        };
        current = url::Url::parse(&current)
            .and_then(|base| base.join(location))
            .map_err(|err| {
                AiError::invalid_request(format!(
                    "Media download from {url} redirected to invalid location {location}: {err}"
                ))
            })?
            .into();
    }
    Err(AiError::invalid_request(format!(
        "Media download from {url} exceeded {MAX_DOWNLOAD_REDIRECTS} redirects"
    )))
}

/// Decoded payload bytes. Downloads `Url` sources through the client's transport and caches the result
/// lock-free keyed by the downloaded URL.
pub async fn bytes(client: &Client, asset: &MediaAsset) -> Result<Bytes> {
    match &asset.source {
        MediaSource::Bytes { data } => Ok(data.clone()),
        MediaSource::Ref { provider, id } => Err(AiError::invalid_request(format!(
            "Cannot materialize provider ref {provider}:{id}"
        ))),
        MediaSource::Base64 { data } => {
            if let Some((cached_url, cached)) = asset.runtime.cached_bytes.get()
                && cached_url.is_none()
            {
                return Ok(cached.clone());
            }
            let decoded = decode_base64_str(data).map_err(|err| {
                AiError::invalid_request(format!("Media asset contains invalid base64 data: {err}"))
            })?;
            let bytes = Bytes::from(decoded);
            let _ = asset.runtime.cached_bytes.set((None, bytes.clone()));
            Ok(bytes)
        }
        MediaSource::Url { url } => {
            if let Some((cached_url, cached)) = asset.runtime.cached_bytes.get()
                && cached_url.as_deref() == Some(url.as_str())
            {
                return Ok(cached.clone());
            }
            download_and_cache(client.executor()?, url, asset, TimeoutOptions::default()).await
        }
    }
}

/// Base64-encoded payload. Caches the encoded string lock-free on the asset for the matching source URL.
pub async fn base64(client: &Client, asset: &MediaAsset) -> Result<String> {
    if let MediaSource::Base64 { data } = &asset.source {
        return Ok(data.clone());
    }
    let expected_url = match &asset.source {
        MediaSource::Url { url } => Some(url.as_str()),
        _ => None,
    };
    if let Some((cached_url, cached)) = asset.runtime.cached_base64.get()
        && cached_url.as_deref() == expected_url
    {
        return Ok(cached.clone());
    }
    let raw = bytes(client, asset).await?;
    let encoded = STANDARD.encode(&raw);
    let _ = asset
        .runtime
        .cached_base64
        .set((expected_url.map(str::to_owned), encoded.clone()));
    Ok(encoded)
}

/// Encode the asset as a `data:<mediaType>;base64,<payload>` URL.
pub async fn data_url(client: &Client, asset: &MediaAsset) -> Result<String> {
    let encoded = base64(client, asset).await?;
    Ok(format!("data:{};base64,{encoded}", asset.media_type))
}

/// Stream the asset's bytes. `Url` sources stream from the network without buffering unless already cached.
pub async fn chunks(client: &Client, asset: &MediaAsset) -> Result<TimedBodyStream> {
    if let MediaSource::Url { url } = &asset.source {
        let is_cached = asset
            .runtime
            .cached_bytes
            .get()
            .is_some_and(|(cached_url, _)| cached_url.as_deref() == Some(url.as_str()));
        if !is_cached {
            let response =
                download_url(client.executor()?, url, asset, TimeoutOptions::default()).await?;
            return Ok(response.body);
        }
    }
    let data = bytes(client, asset).await?;
    Ok(Box::pin(futures_util::stream::once(
        async move { Ok(data) },
    )))
}

async fn download_and_cache(
    executor: &RequestExecutor,
    url: &str,
    asset: &MediaAsset,
    timeouts: TimeoutOptions,
) -> Result<Bytes> {
    let response = download_url(executor, url, asset, timeouts).await?;
    let bytes = response.bytes().await?;
    let _ = asset
        .runtime
        .cached_bytes
        .set((Some(url.to_owned()), bytes.clone()));
    Ok(bytes)
}

fn owned_asset(asset: &MediaAsset, data: Bytes) -> MediaAsset {
    // `runtime.has_declared_media_type` is `#[serde(skip)]`, so also keep a non-empty,
    // non-octet-stream `media_type` from deserialization or direct field assignment.
    let has_declared = asset.runtime.has_declared_media_type
        || (!asset.media_type.is_empty()
            && !asset
                .media_type
                .eq_ignore_ascii_case("application/octet-stream"));
    let declared = has_declared.then_some(asset.media_type.as_str());
    let mut owned = MediaAsset::bytes_opt(data, declared);
    if let Some(info) = &asset.info {
        owned = owned.with_info((**info).clone());
    }
    if let Some(native) = &asset.native {
        owned = owned.with_native(native.clone());
    }
    owned
}

/// Pull `Url` sources into owned `Bytes` before the URL expires. Inline sources return themselves.
pub async fn materialize(client: &Client, asset: &MediaAsset) -> Result<MediaAsset> {
    if matches!(
        asset.source,
        MediaSource::Bytes { .. } | MediaSource::Base64 { .. }
    ) {
        return Ok(asset.clone());
    }
    let data = bytes(client, asset).await?;
    Ok(owned_asset(asset, data))
}

/// Pull a `Url` asset into owned `Bytes` using an already-resolved [`RequestExecutor`] and call timeouts.
#[cfg(feature = "decision")]
pub(crate) async fn materialize_with_executor(
    executor: &RequestExecutor,
    asset: &MediaAsset,
    timeouts: TimeoutOptions,
) -> Result<MediaAsset> {
    match &asset.source {
        MediaSource::Bytes { .. } | MediaSource::Base64 { .. } => Ok(asset.clone()),
        MediaSource::Ref { provider, id } => Err(AiError::invalid_request(format!(
            "Cannot materialize provider ref {provider}:{id}"
        ))),
        MediaSource::Url { url } => {
            let data = if let Some((cached_url, cached)) = asset.runtime.cached_bytes.get()
                && cached_url.as_deref() == Some(url.as_str())
            {
                cached.clone()
            } else {
                download_and_cache(executor, url, asset, timeouts).await?
            };
            Ok(owned_asset(asset, data))
        }
    }
}

/// Read a local file into an owned `Bytes` [`MediaAsset`], sniffing its media type from magic bytes then extension.
pub async fn file(path: impl AsRef<Path>) -> Result<MediaAsset> {
    let path_buf = path.as_ref().to_path_buf();
    let display = path_buf.display().to_string();
    let raw = tokio::task::spawn_blocking(move || std::fs::read(&path_buf))
        .await
        .map_err(|err| {
            AiError::invalid_request(format!("Failed to read media file {display}: {err}"))
        })?
        .map_err(|err| {
            AiError::invalid_request(format!("Failed to read media file {display}: {err}"))
        })?;
    let detected = file_media_type(&raw, &display);
    Ok(MediaAsset::bytes_opt(raw, detected))
}

/// Stream an asset's bytes into a file atomically via a temporary sibling file without buffering `Url` downloads.
///
/// If downloading or writing fails, the temporary file is removed and any existing target file is left untouched.
pub async fn write(client: &Client, asset: &MediaAsset, path: impl AsRef<Path>) -> Result<()> {
    let target = path.as_ref().to_path_buf();
    let display = target.display().to_string();
    let mut stream = chunks(client, asset).await?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp = Path::new(&format!("{display}.{pid}.{seq}.tmp")).to_path_buf();

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel::<Bytes>(4);
    let temp_for_writer = temp.clone();
    let writer = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_for_writer)?;
        while let Some(chunk) = chunk_rx.blocking_recv() {
            file.write_all(&chunk)?;
        }
        file.flush()?;
        Ok(())
    });

    let stream_outcome: Result<()> = async {
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            if chunk_tx.send(bytes).await.is_err() {
                break;
            }
        }
        Ok(())
    }
    .await;
    drop(chunk_tx);

    let write_outcome = writer
        .await
        .map_err(|err| {
            AiError::invalid_request(format!("Failed to write media file {display}: {err}"))
        })
        .and_then(|res| {
            res.map_err(|err| {
                AiError::invalid_request(format!("Failed to write media file {display}: {err}"))
            })
        });

    let combined = stream_outcome.and(write_outcome);
    if combined.is_ok() {
        let temp_for_rename = temp.clone();
        let target_for_rename = target.clone();
        let renamed = tokio::task::spawn_blocking(move || {
            std::fs::rename(&temp_for_rename, &target_for_rename)
        })
        .await
        .map_err(|err| {
            AiError::invalid_request(format!("Failed to write media file {display}: {err}"))
        })
        .and_then(|res| {
            res.map_err(|err| {
                AiError::invalid_request(format!("Failed to write media file {display}: {err}"))
            })
        });
        if renamed.is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&temp);
        return renamed;
    }

    let _ = std::fs::remove_file(&temp);
    combined
}
