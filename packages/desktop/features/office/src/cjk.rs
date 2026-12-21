//! The Chinese, Japanese and Korean faces, fetched the first time a file needs them rather than
//! shipped (27 MB): until they are installed those scripts draw with the Latin faces. Once
//! installed, every open file lays out again with them in the office-engine sidecar.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use office_protocol::cjk::{BASE_URL, FILES, VERSION};
use rune_sha::Sha256;

enum Pack {
    Unknown,
    Missing,
    Installing(Receiver<Result<PathBuf, String>>),
    Ready(PathBuf),
    Failed,
}

thread_local! {
    static PACK: RefCell<Pack> = const { RefCell::new(Pack::Unknown) };
}

fn fonts_dir() -> Option<PathBuf> {
    crate::cache_dir().map(|c| c.join("office-fonts"))
}

fn dir(fonts: &Path) -> PathBuf {
    fonts.join("cjk").join(VERSION)
}

fn installed(fonts: &Path) -> bool {
    let dir = dir(fonts);
    FILES.iter().all(|(name, size, _)| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() == *size))
}

/// Lowercase hex of `bytes`, one exact-size allocation instead of a `String` per byte.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

fn install(fonts: &Path) -> Result<PathBuf, String> {
    let dir = dir(fonts);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, size, sha) in FILES {
        let path = dir.join(name);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == *size) {
            continue;
        }
        let bytes = fetch(&format!("{BASE_URL}/{name}"))?;
        let digest = hex(&Sha256::digest(&bytes));
        if bytes.len() as u64 != *size || digest != *sha {
            return Err(format!("{name} does not match the pinned font pack"));
        }
        let partial = path.with_extension("part");
        std::fs::write(&partial, &bytes).map_err(|e| format!("{}: {e}", partial.display()))?;
        #[cfg(windows)]
        std::fs::remove_file(&path).ok();
        std::fs::rename(&partial, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(dir)
}

/// The CJK pack's folder, when files open with it now.
pub fn pack_dir() -> Option<PathBuf> {
    PACK.with_borrow_mut(|pack| {
        if matches!(pack, Pack::Unknown | Pack::Missing | Pack::Failed)
            && let Some(d) = fonts_dir().filter(|d| installed(d))
        {
            *pack = Pack::Ready(dir(&d));
        } else if matches!(pack, Pack::Unknown) {
            *pack = Pack::Missing;
        }
        match pack {
            Pack::Ready(d) => Some(d.clone()),
            _ => None,
        }
    })
}

/// A file needs the CJK faces: fetches them unless they are here or on their way.
pub fn want() {
    let _ = pack_dir();
    PACK.with_borrow_mut(|pack| {
        if !matches!(pack, Pack::Missing) || rune::is_headless() {
            return;
        }
        let Some(fonts) = fonts_dir() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new().name("office-fonts".into()).spawn(move || {
            tx.send(install(&fonts)).ok();
            #[cfg(not(target_arch = "wasm32"))]
            super::engine::notify_activity();
            super::registry::redraw();
        });
        *pack = if started.is_ok() { Pack::Installing(rx) } else { Pack::Failed };
    });
}

/// Takes the fetch's answer; true when the faces arrived and every file opens again.
pub fn poll() -> bool {
    let arrived = PACK.with_borrow_mut(|pack| {
        let Pack::Installing(rx) = pack else { return false };
        match rx.try_recv() {
            Ok(Ok(d)) => {
                *pack = Pack::Ready(d);
                true
            }
            Ok(Err(e)) => {
                opencode_kernel::diag_eprintln!("office: the CJK faces could not be installed: {e}");
                *pack = Pack::Failed;
                false
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                *pack = Pack::Failed;
                false
            }
        }
    });
    if arrived {
        super::registry::reopen_all();
    }
    arrived
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let agent = net_trust::build_agent(
        net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_global(Some(std::time::Duration::from_secs(300)))
            .build(),
    );
    let mut resp = agent.get(url).call().map_err(|e| e.to_string())?;
    net_trust::read_body_bytes_limited(resp.body_mut(), 16 << 20).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
fn fetch(_url: &str) -> Result<Vec<u8>, String> {
    Err("Office CJK fonts are not supported on wasm32".to_owned())
}
