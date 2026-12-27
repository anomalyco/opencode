//! Embeds the app (`OPENCODE_RUNE_SETUP_PAYLOAD`: the release `.tar.zst` or legacy `.zip` of
//! the install folder, the same archive the updater downloads) and, on Windows, the setup's icon,
//! version and manifest.
//! Without a payload the setup builds, and says it has nothing to install.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

mod payload_catalog;

// Keep the streaming buffer on the heap so Windows build-script threads stay clear of the 1 MiB default stack.
const CHUNK_SIZE: usize = 256 * 1024;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=payload_catalog.rs");
    for name in ["OPENCODE_RUNE_SETUP_PAYLOAD", "OPENCODE_RUNE_WINDOW_TITLE", "OPENCODE_RUNE_VERSION", "OPENCODE_RUNE_BUNDLE_ID", "OPENCODE_RUNE_BUILD_CHANNEL", "OPENCODE_RUNE_URL_SCHEME"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    #[allow(clippy::disallowed_methods)]
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let out = PathBuf::from(env("OUT_DIR").unwrap_or_default()).join("payload.bin");
    let payload = env("OPENCODE_RUNE_SETUP_PAYLOAD");
    if let Some(payload) = &payload {
        println!("cargo:rerun-if-changed={payload}");
    }
    let is_windows = env("CARGO_CFG_TARGET_OS").as_deref() == Some("windows");
    let (tag, len) = stage_payload(payload.as_deref(), &out, is_windows);
    if !is_windows {
        return;
    }
    // `win_install::resources::embed` reads these on `gnu` targets.
    if env("CARGO_CFG_TARGET_ENV").as_deref() == Some("gnu") {
        println!("cargo:rerun-if-env-changed=WINDRES");
        println!("cargo:rerun-if-env-changed=CROSS_COMPILE");
    }
    // Both setup invocations know the exact archive without paging it in on the restart path.
    println!("cargo:rustc-env=SETUP_PAYLOAD_TAG={:016x}", tag ^ len);
    payload_catalog::embed(&out, len > 0);
    let channel = env("OPENCODE_RUNE_BUILD_CHANNEL");
    let title = env("OPENCODE_RUNE_WINDOW_TITLE").unwrap_or_else(|| win_install::default_name(channel.as_deref()).into());
    let version = env("OPENCODE_RUNE_VERSION").or_else(|| env("CARGO_PKG_VERSION")).unwrap_or_default();
    let dir = PathBuf::from(env("CARGO_MANIFEST_DIR").unwrap_or_default());
    let (icon, file_name) = if channel.as_deref() == Some("stable") {
        ("../desktop/assets/icon-prod/icon.ico", "opencode-setup.exe")
    } else {
        ("../desktop/assets/icon-dev/icon.ico", "opencode-dev-setup.exe")
    };
    let icon = dir.join(icon);
    let manifest = dir.join("setup.manifest");
    let description = format!("{title} Setup");
    let resources = win_install::resources::Resources::new(&icon, &manifest, file_name, &version).names(&description, &title, win_install::PUBLISHER);
    if let Err(e) = win_install::resources::embed(&resources) {
        panic!("{e}");
    }
}

fn stage_payload(payload: Option<&str>, out: &Path, need_tag: bool) -> (u64, u64) {
    let Some(path) = payload else {
        // Unlink before creating an empty file so a stale hard link never truncates the prior source payload.
        remove_if_exists(out);
        File::create_new(out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
        return (FNV_OFFSET_BASIS, 0);
    };
    let src = Path::new(path);
    let label = format!("OPENCODE_RUNE_SETUP_PAYLOAD {path}");
    let meta = {
        let file = File::open(src).unwrap_or_else(|e| panic!("{label}: {e}"));
        file.metadata().unwrap_or_else(|e| panic!("{label}: {e}"))
    };
    let canon_src = fs::canonicalize(src).ok();
    let canon_out = fs::canonicalize(out).ok();
    let same = if let (Some(a), Some(b)) = (canon_src.as_deref(), canon_out.as_deref()) { a == b } else { src == out };
    if same {
        return if need_tag { stream_payload(src, &label, None, true) } else { (FNV_OFFSET_BASIS, 0) };
    }
    // Unlink first so neither hard-linking nor the fallback copy can truncate a previously linked source.
    remove_if_exists(out);
    // Skip hard links for empty or read-only sources (Windows refuses to remove a read-only link without clearing
    // the attribute on the shared source) and avoid linking symlinks without a resolved canonical target.
    if meta.is_file() && meta.len() > 0 && !meta.permissions().readonly() {
        let link_src = match canon_src.as_deref() {
            Some(resolved) => Some(resolved),
            None if fs::symlink_metadata(src).is_ok_and(|m| !m.file_type().is_symlink()) => Some(src),
            None => None,
        };
        if let Some(target) = link_src
            && fs::hard_link(target, out).is_ok()
        {
            return if need_tag { stream_payload(out, &label, None, true) } else { (FNV_OFFSET_BASIS, 0) };
        }
    }
    stream_payload(src, &label, Some(out), need_tag)
}

fn remove_if_exists(path: &Path) {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != ErrorKind::NotFound
    {
        panic!("{}: {e}", path.display());
    }
}

fn stream_payload(src: &Path, label: &str, dst: Option<&Path>, hash: bool) -> (u64, u64) {
    let mut reader = File::open(src).unwrap_or_else(|e| panic!("{label}: {e}"));
    let mut writer = dst.map(|out| (File::create_new(out).unwrap_or_else(|e| panic!("{}: {e}", out.display())), out));
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut tag = FNV_OFFSET_BASIS;
    let mut len = 0u64;
    loop {
        let n = read_chunk(&mut reader, &mut buf, label);
        if n == 0 {
            return (tag, len);
        }
        let chunk = &buf[..n];
        if let Some((file, out)) = writer.as_mut() {
            file.write_all(chunk).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
        }
        if hash {
            tag = update_fnv(tag, chunk);
        }
        len += n as u64;
    }
}

fn read_chunk(file: &mut File, buf: &mut [u8], label: &str) -> usize {
    loop {
        match file.read(buf) {
            Ok(n) => return n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => panic!("{label}: {e}"),
        }
    }
}

fn update_fnv(mut hash: u64, chunk: &[u8]) -> u64 {
    for &byte in chunk {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
    }
    hash
}
