//! HTTP and `file:` archive download with `Range` resume, per-read stall detection, streaming
//! SHA-256 verification, and progress callbacks.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use net_trust::sidecar::{
    BODY_LIMIT, NetReason, ReadChunk, RequestError, STALL_TIMEOUT, WatchedReader,
    classify_io_error, classify_request_error, get_from, local_file_url_path, sidecar_body_agent,
};
use sha2::{Digest, Sha256};

use super::installer::{Fault, Net, err_write};
use super::source::Release;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Downloads `release` into `partial` (resuming with HTTP `Range` when bytes already exist),
/// calls `on_progress(downloaded, total)`, and verifies exact byte size and SHA-256.
/// On hash/size corruption deletes `partial`; on transient interruption keeps `partial` for resume.
pub(crate) fn fetch_archive(
    release: &Release,
    partial: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<(), Fault> {
    if let Some(path) = local_file_url_path(&release.url) {
        return copy_verified(&path, partial, release, &mut on_progress);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(partial)
        .map_err(|e| err_write(&e))?;
    let mut have = file.metadata().map_or(0, |m| m.len());
    if have > release.size {
        file.set_len(0).map_err(|e| err_write(&e))?;
        have = 0;
    }

    if have < release.size {
        let agent = sidecar_body_agent(CONNECT_TIMEOUT, BODY_LIMIT);
        let resp = match get_from(&agent, &release.url, have) {
            Ok(resp) => resp,
            Err(ureq::Error::StatusCode(416)) if have > 0 => {
                drop(file);
                std::fs::remove_file(partial).ok();
                return Err(Fault::Corrupt);
            }
            Err(e) => return Err(request_fault(&release.url, e)),
        };
        let resumed = have > 0 && resp.status().as_u16() == 206;
        if !resumed && have > 0 {
            file.set_len(0).map_err(|e| err_write(&e))?;
            have = 0;
        }
        file.seek(SeekFrom::Start(have)).map_err(|e| err_write(&e))?;
        stream_watched(resp.into_body().into_reader(), &mut file, have, release, &mut on_progress)?;
    } else {
        on_progress(have, Some(release.size));
    }

    // Verify full file size and SHA-256 across both resumed and freshly downloaded bytes.
    file.flush().map_err(|e| err_write(&e))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| err_write(&e))?;
    let mut hasher = Sha256::new();
    let total = std::io::copy(&mut file, &mut hasher).map_err(|e| err_write(&e))?;
    drop(file);
    if total != release.size || format!("{:x}", hasher.finalize()) != release.sha256 {
        std::fs::remove_file(partial).ok();
        return Err(Fault::Corrupt);
    }
    Ok(())
}

fn stream_watched(
    reader: impl Read + Send + 'static,
    out: &mut File,
    mut written: u64,
    release: &Release,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Fault> {
    let mut watched = WatchedReader::spawn("office-download", Box::new(reader), || {})
        .map_err(|e| Fault::Launch(e.to_string()))?;

    let mut last_report = written;
    let total = Some(release.size);
    on_progress(written, total);
    loop {
        match watched.next_chunk(STALL_TIMEOUT) {
            ReadChunk::Bytes(chunk) => {
                out.write_all(&chunk).map_err(|e| err_write(&e))?;
                written += chunk.len() as u64;
                if written > release.size {
                    return Err(Fault::Corrupt);
                }
                if written.saturating_sub(last_report) >= 128 * 1024 || written == release.size {
                    last_report = written;
                    on_progress(written, total);
                }
            }
            ReadChunk::Eof => break,
            ReadChunk::Error(Some(e)) => {
                if written > 0 {
                    return Err(Fault::Interrupted { have: written, total: release.size });
                }
                return Err(io_fault(&release.url, &e));
            }
            ReadChunk::Error(None) => {
                return Err(Fault::Interrupted { have: written, total: release.size });
            }
            ReadChunk::Timeout => {
                if written > 0 {
                    return Err(Fault::Interrupted { have: written, total: release.size });
                }
                return Err(Fault::Unreachable {
                    host: Fault::host(&release.url),
                    why: Net::TimedOut,
                });
            }
        }
    }
    if written != release.size {
        return Err(Fault::Interrupted { have: written, total: release.size });
    }
    Ok(())
}

fn copy_verified(
    src: &Path,
    dest: &Path,
    release: &Release,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Fault> {
    let mut reader = File::open(src).map_err(|_| Fault::NotPublished)?;
    let mut out = File::create(dest).map_err(|e| err_write(&e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut written: u64 = 0;
    on_progress(0, Some(release.size));
    loop {
        let n = reader.read(&mut buf).map_err(|e| io_fault(&release.url, &e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| err_write(&e))?;
        written += n as u64;
        if written > release.size {
            std::fs::remove_file(dest).ok();
            return Err(Fault::Corrupt);
        }
    }
    out.flush().map_err(|e| err_write(&e))?;
    on_progress(written, Some(release.size));
    if written != release.size || format!("{:x}", hasher.finalize()) != release.sha256 {
        std::fs::remove_file(dest).ok();
        return Err(Fault::Corrupt);
    }
    Ok(())
}

fn map_request_error(err: RequestError) -> Fault {
    match err {
        RequestError::Blocked { host, status } => Fault::Blocked { host, status },
        RequestError::Server { host, status } => Fault::Server { host, status },
        RequestError::Unreachable { host, why } => {
            let why = match why {
                NetReason::NotFound => Net::NotFound,
                NetReason::Refused => Net::Refused,
                NetReason::TimedOut => Net::TimedOut,
                NetReason::Secure => Net::Secure,
                NetReason::Proxy => Net::Proxy,
                NetReason::Other => Net::Other,
            };
            Fault::Unreachable { host, why }
        }
    }
}

pub(crate) fn request_fault(url: &str, err: ureq::Error) -> Fault {
    map_request_error(classify_request_error(url, err))
}

pub(crate) fn io_fault(url: &str, err: &std::io::Error) -> Fault {
    map_request_error(classify_io_error(url, err))
}
