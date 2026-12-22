//! The installed application of each browser `sources::list_sources` names, and its icon as the
//! OS draws it (official `profile/sources.ts:183-233` `applications`, `:535-605` `windowsIcons` /
//! `windowsAppPaths`, `profile/index.ts:693-712` `applicationIcons`): the executable's own 64 px
//! icon on Windows, the bundle's icon on macOS. Linux has no single file that carries a browser's
//! icon, so it has none there and the row keeps the globe, as official's does.

use std::path::{Path, PathBuf};

/// A browser's icon: straight-alpha RGBA pixels (Windows) or an encoded PNG (macOS).
pub enum AppIcon {
    Rgba { width: u32, height: u32, pixels: Vec<u8> },
    Png(Vec<u8>),
}

/// Where the browser `source_id` is installed, if anywhere this knows to look. On Windows a
/// candidate is an executable file on a local drive (`local_disk`: a UNC or device path would make
/// reading its icon sign in to another machine over SMB). On macOS a candidate is an `.app` bundle
/// directory, following symlinks so `/Applications/Safari.app` matches
/// (`packages/gui-plugins/src/browser/profile/sources.ts` `applications`).
pub fn application(source_id: &str) -> Option<PathBuf> {
    let found = candidates(source_id).into_iter().find(|p| local_disk(p) && is_application(p));
    #[cfg(windows)]
    let found = found.or_else(|| app_path_name(source_id).and_then(windows_app_path));
    found
}

/// The icon of the application at `path`; `None` when the OS has none for it.
pub fn application_icon(path: &Path) -> Option<AppIcon> {
    #[cfg(windows)]
    return windows_icon(path);
    #[cfg(target_os = "macos")]
    return bundle_icon(path);
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        None
    }
}

#[cfg(windows)]
fn candidates(id: &str) -> Vec<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roots: Vec<PathBuf> = [std::env::var_os("ProgramFiles").map(PathBuf::from), std::env::var_os("ProgramFiles(x86)").map(PathBuf::from), local]
        .into_iter()
        .flatten()
        .collect();
    let parts: &[&str] = match id {
        "chrome" => &["Google", "Chrome", "Application", "chrome.exe"],
        "edge" => &["Microsoft", "Edge", "Application", "msedge.exe"],
        "helium" => &["imput", "Helium", "Application", "chrome.exe"],
        "brave" => &["BraveSoftware", "Brave-Browser", "Application", "brave.exe"],
        "vivaldi" => &["Vivaldi", "Application", "vivaldi.exe"],
        "opera" => &["Programs", "Opera", "opera.exe"],
        "chromium" => &["Chromium", "Application", "chrome.exe"],
        "firefox" => &["Mozilla Firefox", "firefox.exe"],
        "zen" => &["Zen Browser", "zen.exe"],
        "librewolf" => &["LibreWolf", "librewolf.exe"],
        "floorp" => &["Ablaze Floorp", "floorp.exe"],
        "opencode" => &["Programs", "OpenCode", "OpenCode.exe"],
        "opencode-beta" => &["Programs", "OpenCode Beta", "OpenCode Beta.exe"],
        "opencode-dev" => &["Programs", "OpenCode Dev", "OpenCode Dev.exe"],
        _ => &[],
    };
    if parts.is_empty() {
        return Vec::new();
    }
    roots.into_iter().map(|root| parts.iter().fold(root, |p, part| p.join(part))).collect()
}

#[cfg(target_os = "macos")]
fn candidates(id: &str) -> Vec<PathBuf> {
    let names: &[&str] = match id {
        "chrome" => &["Google Chrome"],
        "edge" => &["Microsoft Edge"],
        "helium" => &["Helium"],
        "arc" => &["Arc"],
        "brave" => &["Brave Browser"],
        "dia" => &["Dia"],
        "comet" => &["Comet"],
        "vivaldi" => &["Vivaldi"],
        "opera" => &["Opera"],
        "chromium" => &["Chromium"],
        "safari" => &["Safari"],
        "firefox" => &["Firefox"],
        "zen" => &["Zen", "Zen Browser"],
        "librewolf" => &["LibreWolf"],
        "floorp" => &["Floorp"],
        "opencode" => &["OpenCode"],
        "opencode-beta" => &["OpenCode Beta"],
        "opencode-dev" => &["OpenCode Dev"],
        _ => &[],
    };
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    names
        .iter()
        .flat_map(|name| {
            let bundle = format!("{name}.app");
            [Some(Path::new("/Applications").join(&bundle)), home.as_ref().map(|h| h.join("Applications").join(&bundle))]
        })
        .flatten()
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn candidates(_id: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// True when `path` is the expected filesystem entry for an installed browser on this OS: an
/// executable file on Windows, or an `.app` bundle directory on macOS (following symlinks because
/// `/Applications/Safari.app` symlinks into a system volume).
fn is_application(path: &Path) -> bool {
    #[cfg(windows)]
    {
        path.is_file()
    }
    #[cfg(target_os = "macos")]
    {
        path.is_dir()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        false
    }
}

/// A path on a local drive (`C:\..`, `\\?\C:\..`), never `\\host\share` or a device: elsewhere true.
fn local_disk(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// The program names Windows registers an install path under (`sources.ts:567-577`).
#[cfg(windows)]
fn app_path_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "chrome" => "chrome.exe",
        "edge" => "msedge.exe",
        "brave" => "brave.exe",
        "vivaldi" => "vivaldi.exe",
        "opera" => "opera.exe",
        "firefox" => "firefox.exe",
        "zen" => "zen.exe",
        "librewolf" => "librewolf.exe",
        "floorp" => "floorp.exe",
        _ => return None,
    })
}

/// The program's "App Paths" entry, the user's first, then the machine's, as official reads them
/// (`sources.ts:583-605`: `foreach($h in 'HKCU:','HKLM:')`; per-user installs such as Chrome's
/// register under HKCU). It counts only when it names `name` on a local drive (`local_disk`): the
/// user-writable HKCU key could otherwise point at `\\host\share\chrome.exe`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_app_path(name: &str) -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, PCWSTR};

    let key = HSTRING::from(format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{name}"));
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|hive| {
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `bytes` writable bytes for the duration of the call, and the key and
        // value names are valid NUL-terminated wide strings.
        let status = unsafe {
            RegGetValueW(hive, &key, PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
        };
        if status.is_err() {
            return None;
        }
        let len = (bytes as usize / 2).saturating_sub(1).min(buf.len());
        let value = String::from_utf16_lossy(&buf[..len]);
        let path = PathBuf::from(value.trim().trim_matches('"'));
        let named = path.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(name));
        (named && local_disk(&path) && path.is_file()).then_some(path)
    })
}

/// The executable's own 64 px icon (`PrivateExtractIcons`), which a row draws at 20 px and stays
/// sharp at 2x (`sources.ts:538-553`).
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_icon(path: &Path) -> Option<AppIcon> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetObjectW, HGDIOBJ,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, PrivateExtractIconsW};

    const SIZE: i32 = 64;
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.len() >= 260 {
        return None;
    }
    let mut name = [0u16; 260];
    name[..wide.len()].copy_from_slice(&wide);
    let mut icons = [HICON::default()];
    // SAFETY: `name` is a NUL-terminated MAX_PATH buffer and `icons` has room for the one icon asked for.
    let got = unsafe { PrivateExtractIconsW(&name, 0, SIZE, SIZE, Some(&mut icons), None, 0) };
    let icon = icons[0];
    if got == 0 || got == u32::MAX || icon.is_invalid() {
        return None;
    }
    let mut info = ICONINFO::default();
    // SAFETY: `icon` is a live icon handle and `info` is a valid out pointer.
    let ok = unsafe { GetIconInfo(icon, &mut info) }.is_ok();
    let pixels = ok.then(|| {
        let mut bm = BITMAP::default();
        // SAFETY: `hbmColor` is the icon's colour bitmap and `bm` is large enough for a `BITMAP`.
        let read = unsafe { GetObjectW(HGDIOBJ(info.hbmColor.0), size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast())) };
        if read == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        // An icon asked for at 64 is never larger than 256; anything else is not trusted to size a buffer.
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
            return None;
        }
        let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bgra = vec![0u8; len];
        // SAFETY: a memory DC compatible with the screen; deleted below.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return None;
        }
        // SAFETY: `bgra` holds `w * h` 32-bit pixels, the size `bmi` describes, for the call.
        let lines = unsafe { GetDIBits(dc, info.hbmColor, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS) };
        // SAFETY: `dc` came from `CreateCompatibleDC` above and is deleted once.
        unsafe {
            let _ = DeleteDC(dc);
        }
        if lines != h {
            return None;
        }
        // An icon drawn without an alpha channel is opaque where it draws.
        let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
        for p in bgra.chunks_exact_mut(4) {
            p.swap(0, 2);
            if !has_alpha {
                p[3] = 255;
            }
        }
        Some(AppIcon::Rgba { width: w as u32, height: h as u32, pixels: bgra })
    });
    // SAFETY: the bitmaps `GetIconInfo` created belong to this call and the icon to `PrivateExtractIcons`;
    // each is released once.
    unsafe {
        if ok {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
        let _ = DestroyIcon(icon);
    }
    pixels.flatten()
}

/// The `<string>` value immediately following `<key>{key}</key>` in an XML plist, without crossing
/// into later keys if the entry is self-closing (`<string/>`) or non-string.
#[cfg(target_os = "macos")]
fn plist_string<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let tag = format!("<key>{key}</key>");
    let at = plist.find(&tag)?;
    let rest = plist[at + tag.len()..].trim_start().strip_prefix("<string>")?;
    let end = rest.find("</string>")?;
    Some(rest[..end].trim())
}

/// The bundle's own icon: the `.icns` its `Info.plist` names (`CFBundleIconFile` or
/// `CFBundleIconName`, each a plain file name in `Contents/Resources`, else `AppIcon` or the only
/// `.icns` there), as the PNG it holds closest to 64 px. The bundle is read through its real path,
/// as official reads Safari's (`/Applications/Safari.app` is a symlink); every file in it through a
/// bounded, non-symlink, non-blocking regular-file read (`database::read_regular_bounded`):
/// `Info.plist` at most 1 MiB, the `.icns` at most 16 MiB.
#[cfg(target_os = "macos")]
fn bundle_icon(path: &Path) -> Option<AppIcon> {
    use super::database::read_regular_bounded;
    const MAX_PLIST: u64 = 1024 * 1024;
    const MAX_ICNS: u64 = 16 * 1024 * 1024;

    let bundle = std::fs::canonicalize(path).ok()?;
    let resources = bundle.join("Contents").join("Resources");
    let plist = read_regular_bounded(&bundle.join("Contents").join("Info.plist"), MAX_PLIST)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let named: Vec<PathBuf> = plist
        .as_deref()
        .into_iter()
        .flat_map(|text| ["CFBundleIconFile", "CFBundleIconName"].into_iter().filter_map(move |k| plist_string(text, k)))
        .filter(|name| !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.starts_with('.'))
        .map(|name| {
            let has_ext = Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("icns"));
            resources.join(if has_ext { name.to_owned() } else { format!("{name}.icns") })
        })
        .collect();
    let candidates: Vec<PathBuf> = named
        .into_iter()
        .chain(std::iter::once(resources.join("AppIcon.icns")))
        .chain(
            std::fs::read_dir(&resources)
                .ok()
                .map(|dir| {
                    let icns: Vec<PathBuf> = dir
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("icns")))
                        .collect();
                    if icns.len() == 1 { icns } else { Vec::new() }
                })
                .unwrap_or_default(),
        )
        .collect();
    let mut unique: Vec<PathBuf> = Vec::new();
    for file in candidates {
        if !unique.contains(&file) {
            unique.push(file);
        }
    }
    unique
        .iter()
        .find_map(|file| read_regular_bounded(file, MAX_ICNS).ok().and_then(|data| icns_png(&data)))
        .map(AppIcon::Png)
}

/// A PNG's width and height from its `IHDR`, when the header is well formed.
#[cfg(target_os = "macos")]
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let ihdr = png.get(8..24)?;
    if &ihdr[4..8] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(ihdr[8..12].try_into().ok()?);
    let h = u32::from_be_bytes(ihdr[12..16].try_into().ok()?);
    Some((w, h))
}
/// The PNG entry of an `.icns` file closest to 64 px, preferring larger: `ic12` (64), `ic07`
/// (128), `ic13` (256), `ic08` (256), `ic11` (32), `ic09` (512), `ic14` (512), `ic10` (1024).
#[cfg(target_os = "macos")]
fn icns_png(data: &[u8]) -> Option<Vec<u8>> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const ORDER: [&[u8; 4]; 8] = [b"ic12", b"ic07", b"ic13", b"ic08", b"ic11", b"ic09", b"ic14", b"ic10"];
    if data.len() < 8 || &data[..4] != b"icns" {
        return None;
    }
    let mut entries: Vec<(&[u8], &[u8])> = Vec::new();
    let mut at = 8;
    while at + 8 <= data.len() {
        let kind = &data[at..at + 4];
        let len = u32::from_be_bytes([data[at + 4], data[at + 5], data[at + 6], data[at + 7]]) as usize;
        let Some(end) = at.checked_add(len) else {
            break;
        };
        if len < 8 || end > data.len() {
            break;
        }
        entries.push((kind, &data[at + 8..end]));
        at = end;
    }
    ORDER
        .iter()
        .find_map(|want| {
            entries.iter().find(|(k, body)| {
                // Decoded later off the PNG alone: only sizes an icon has (`IHDR` 1..=1024 each way).
                *k == &want[..] && body.starts_with(PNG) && png_size(body).is_some_and(|(w, h)| (1..=1024).contains(&w) && (1..=1024).contains(&h))
            })
        })
        .map(|(_, body)| body.to_vec())
}
