//! HTTP and `file:` archive download with `Range` resume, per-read stall detection, streaming
//! SHA-256 verification, and progress callbacks.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::installer::{Fault, Net, err_write};
use super::source::{Release, file_path};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STALL_TIMEOUT: Duration = Duration::from_secs(25);
const BODY_LIMIT: Duration = Duration::from_secs(60 * 60);

pub(crate) fn agent(timeout: Duration) -> ureq::Agent {
    net_trust::build_agent(
        net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(BODY_LIMIT))
            .build(),
    )
}

pub(crate) fn small_agent(timeout: Duration) -> ureq::Agent {
    net_trust::build_agent(
        net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(timeout))
            .build(),
    )
}

/// Downloads `release` into `partial` (resuming with HTTP `Range` when bytes already exist),
/// calls `on_progress(downloaded, total)`, and verifies exact byte size and SHA-256.
/// On hash/size corruption deletes `partial`; on transient interruption keeps `partial` for resume.
pub(crate) fn fetch_archive(
    release: &Release,
    partial: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<(), Fault> {
    if let Some(path) = file_path(&release.url) {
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
        let agent = agent(CONNECT_TIMEOUT);
        let mut req = agent.get(&release.url);
        if have > 0 {
            req = req.header("Range", format!("bytes={have}-"));
        }
        let resp = match req.call() {
            Ok(resp) => resp,
            Err(ureq::Error::StatusCode(416)) if have > 0 => {
                drop(file);
                std::fs::remove_file(partial).ok();
                return Err(Fault::Corrupt);
            }
            Err(e) => return Err(request_fault(&release.url, e)),
        };
        let status = resp.status().as_u16();
        let resumed = have > 0 && status == 206;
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
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| err_write(&e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    drop(file);
    let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if total != release.size || digest != release.sha256 {
        std::fs::remove_file(partial).ok();
        return Err(Fault::Corrupt);
    }
    Ok(())
}

fn stream_watched(
    mut reader: impl Read + Send + 'static,
    out: &mut File,
    mut written: u64,
    release: &Release,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Fault> {
    let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
    std::thread::Builder::new()
        .name("office-download".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        tx.send(Err(e)).ok();
                        break;
                    }
                }
            }
        })
        .map_err(|e| Fault::Launch(e.to_string()))?;

    let mut last_report = written;
    let total = Some(release.size);
    on_progress(written, total);
    loop {
        match rx.recv_timeout(STALL_TIMEOUT) {
            Ok(Ok(chunk)) => {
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
            Ok(Err(e)) => {
                if written > 0 {
                    return Err(Fault::Interrupted { have: written, total: release.size });
                }
                return Err(io_fault(&release.url, &e));
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if written > 0 {
                    return Err(Fault::Interrupted { have: written, total: release.size });
                }
                return Err(Fault::Unreachable { host: Fault::host(&release.url), why: Net::TimedOut });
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
    let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if written != release.size || digest != release.sha256 {
        std::fs::remove_file(dest).ok();
        return Err(Fault::Corrupt);
    }
    Ok(())
}

pub(crate) fn request_fault(url: &str, err: ureq::Error) -> Fault {
    let host = Fault::host(url);
    match err {
        ureq::Error::StatusCode(code) => match code {
            401 | 403 | 407 | 451 => Fault::Blocked { host, status: code },
            _ => Fault::Server { host, status: code },
        },
        ureq::Error::HostNotFound => Fault::Unreachable { host, why: Net::NotFound },
        ureq::Error::ConnectionFailed => Fault::Unreachable { host, why: Net::Refused },
        ureq::Error::Timeout(_) => Fault::Unreachable { host, why: Net::TimedOut },
        ureq::Error::Tls(_) | ureq::Error::BadUri(_) => Fault::Unreachable { host, why: Net::Secure },
        ureq::Error::ConnectProxyFailed(_) => Fault::Unreachable { host, why: Net::Proxy },
        ureq::Error::Io(e) => io_fault(url, &e),
        _ => Fault::Unreachable { host, why: Net::Other },
    }
}

pub(crate) fn io_fault(url: &str, err: &std::io::Error) -> Fault {
    let host = Fault::host(url);
    let why = match err.kind() {
        std::io::ErrorKind::TimedOut => Net::TimedOut,
        std::io::ErrorKind::ConnectionRefused => Net::Refused,
        _ => Net::Other,
    };
    Fault::Unreachable { host, why }
}
