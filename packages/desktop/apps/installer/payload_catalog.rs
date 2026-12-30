//! Embed the expected content of a reusable, on-disk setup stage in the installer itself.
//! bsdtar's mtree writer hashes the archive stream without extracting or running any files.

use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path, process::Command};

// Some mtree writers omit the digest when a regular file has no data blocks.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub(super) fn embed(archive: &Path, have_payload: bool) {
    let catalog = if have_payload {
        entries(archive).unwrap_or_else(|e| {
            println!("cargo:warning=Preloading unavailable: {e}. Setup can still install its embedded archive.");
            String::from("&[]")
        })
    } else {
        String::from("&[]")
    };
    let dest = archive.with_file_name("prestage-files.rs");
    if fs::read(&dest).ok().as_deref() != Some(catalog.as_bytes()) {
        fs::write(&dest, catalog).unwrap_or_else(|e| panic!("{}: {e}", dest.display()));
    }
}

fn entries(archive: &Path) -> Result<String, String> {
    #[cfg(windows)]
    let tar = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .ok_or("no Windows directory")?
        .join(r"System32\tar.exe");
    #[cfg(not(windows))]
    let tar = if cfg!(target_os = "macos") { "tar" } else { "bsdtar" };
    let listing = Command::new(tar)
        // A named input lets libarchive seek to the ZIP central directory. Keep the possibly
        // non-ASCII OUT_DIR out of Windows tar's argv.
        .current_dir(archive.parent().ok_or("no setup output directory")?)
        .args([
            "-cf",
            "-",
            "--format",
            "mtree",
            "--options",
            "!all,type,size,sha256",
            "@payload.bin",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !listing.status.success() {
        return Err(String::from_utf8_lossy(&listing.stderr).into_owned());
    }
    let mut entries = BTreeMap::new();
    for line in std::str::from_utf8(&listing.stdout).map_err(|e| e.to_string())?.lines() {
        if line == "#mtree" || line.is_empty() {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let path = unescape(fields.next().ok_or("missing mtree path")?.trim_start_matches("./"))?;
        let fields: Vec<_> = fields.collect();
        // ZIP archives need not contain entries for intermediate directories.
        for (i, _) in path.match_indices('/') {
            entries.entry(path[..i].to_owned()).or_insert(None);
        }
        if fields.contains(&"type=dir") {
            entries.insert(path, None);
            continue;
        }
        let size: u64 = fields
            .iter()
            .find_map(|s| s.strip_prefix("size="))
            .and_then(|s| s.parse().ok())
            .ok_or("missing file size")?;
        let digest = fields
            .iter()
            .find_map(|s| s.strip_prefix("sha256digest="))
            .or_else(|| (size == 0).then_some(EMPTY_SHA256))
            .ok_or("missing file digest")?;
        if !fields.contains(&"type=file") || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("unsupported mtree entry".into());
        }
        let mut bytes = [0u8; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).map_err(|e| e.to_string())?;
        }
        entries.insert(path, Some((size, bytes)));
    }
    // unpack() accepts a flat bundle or a single wrapping directory.
    let exe = win_install::EXE;
    let mut files = entries.iter().filter_map(|(path, file)| file.is_some().then_some(path.as_str()));
    let prefix = if files.clone().any(|path| path.eq_ignore_ascii_case(exe)) {
        ""
    } else {
        files
            .find_map(|path| {
                let (dir, file) = path.split_once('/')?;
                file.eq_ignore_ascii_case(exe).then_some(&path[..dir.len() + 1])
            })
            .ok_or("no setup executable in archive")?
    };
    let mut out = String::from("&[\n");
    for (path, entry) in &entries {
        if let Some(path) = path.strip_prefix(prefix).filter(|p| !p.is_empty() && *p != ".") {
            writeln!(out, "({path:?}, {entry:?}),").map_err(|e| e.to_string())?;
        }
    }
    out.push(']');
    Ok(out)
}

/// mtree represents spaces, non-ASCII bytes and special characters as backslash + octal.
fn unescape(path: &str) -> Result<String, String> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            decoded.push(b);
            continue;
        }
        let mut octet = 0u16;
        for _ in 0..3 {
            let digit = bytes.next().filter(|b| (b'0'..=b'7').contains(b)).ok_or("invalid mtree escape")?;
            octet = octet * 8 + u16::from(digit - b'0');
        }
        decoded.push(u8::try_from(octet).map_err(|e| e.to_string())?);
    }
    String::from_utf8(decoded).map_err(|e| e.to_string())
}
