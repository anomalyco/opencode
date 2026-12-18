use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

fn fnv1a_128(bytes: &[u8]) -> (u64, u64) {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    ((hash >> 64) as u64, hash as u64)
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    println!("cargo:rustc-check-cfg=cfg(bundle_assets)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_I18N");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_PACKAGED");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_EMBED_I18N");
    let bundle_assets = std::env::var_os("OPENCODE_RUNE_BUNDLE_ASSETS").is_some_and(|v| v == "1");
    let bundle_i18n = std::env::var_os("OPENCODE_RUNE_BUNDLE_I18N").is_some_and(|v| v == "1");
    let embed_i18n = std::env::var_os("OPENCODE_RUNE_EMBED_I18N").is_some_and(|v| v == "1");
    let packaged = std::env::var_os("OPENCODE_RUNE_PACKAGED").is_some_and(|v| v == "1")
        || std::env::var_os("OPENCODE_RUNE_BUILD_CHANNEL").is_some_and(|v| !v.is_empty() && v != "local");
    let target_os = std::env::var_os("CARGO_CFG_TARGET_OS");
    let is_macos_or_windows = target_os.as_deref().is_some_and(|os| os == "macos" || os == "windows");
    let is_linux = target_os.as_deref().is_some_and(|os| os == "linux");
    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").is_some_and(|arch| arch == "wasm32");
    // macOS and Windows externalize locales under `OPENCODE_RUNE_BUNDLE_ASSETS=1` or
    // `OPENCODE_RUNE_BUNDLE_I18N=1`. Linux externalizes them automatically on packaged builds
    // (`OPENCODE_RUNE_PACKAGED=1` or a non-empty, non-`local` `OPENCODE_RUNE_BUILD_CHANNEL`,
    // matching `apps/desktop/build.rs`), as well as under `OPENCODE_RUNE_BUNDLE_ASSETS=1` or
    // `OPENCODE_RUNE_BUNDLE_I18N=1`, unless `OPENCODE_RUNE_EMBED_I18N=1` opts out.
    let bundled = !is_wasm
        && ((is_macos_or_windows && (bundle_assets || bundle_i18n))
            || (is_linux && (packaged || bundle_assets || bundle_i18n) && !embed_i18n));
    if !bundled {
        return rune_i18n::codegen::generate(Path::new("locales"), &out);
    }
    // Packaged macOS (`apps/desktop/scripts/build-app.sh`), Windows
    // (`apps/installer/scripts/package.ps1`), and Linux (`apps/desktop/scripts/package-linux.sh`)
    // builds, as well as fast local dev loops (`scripts/dev-fast.{sh,ps1}`,
    // `OPENCODE_RUNE_BUNDLE_I18N=1`) on Windows, macOS, and Linux, keep English embedded in the
    // binary and ship every other language as `<id>.txt` and `<id>.spans` (`src/bundle.rs`): on
    // macOS XProtect reads every byte of a new exe before launch, on Windows it trims unused
    // `.rdata` from `opencode-desktop.dll`, on Linux it strips unused locale `.rodata` from the
    // ELF and AppImage read-ahead, and in `dev-fast` it keeps static locale `.rodata` out of every
    // relink without enabling `apps/desktop`'s macOS font-bundle `cfg(bundle_assets)`. The files
    // go beside the binary (`target/[<triple>/]<profile>/i18n`), where both the packaging scripts
    // and local `cargo run` launches pick them up.
    println!("cargo:rustc-cfg=bundle_assets");
    let generated = out.join("i18n");
    // Clear previous outputs first so dropped or renamed locales do not linger across rebuilds.
    std::fs::remove_dir_all(&generated).ok();
    rune_i18n::codegen::generate_later(Path::new("locales"), &out)?;

    // In dev-only `OPENCODE_RUNE_BUNDLE_I18N=1` builds (never in `OPENCODE_RUNE_BUNDLE_ASSETS=1`
    // or packaged builds), expose `OUT_DIR/i18n` so binaries built with a split Cargo
    // `build.build-dir` still find all externalized locales at runtime.
    let dev_i18n_only = bundle_i18n && !bundle_assets && !packaged;
    if dev_i18n_only && let Some(dir) = generated.to_str() {
        println!("cargo:rustc-env=OPENCODE_I18N_DEV_DIR={dir}");
    }

    let beside = match out.ancestors().nth(3) {
        Some(profile) => {
            let dir = profile.join("i18n");
            std::fs::create_dir_all(&dir)?;
            Some(dir)
        }
        None if dev_i18n_only => None,
        None => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("could not derive target profile directory from OUT_DIR={}", out.display()),
            ));
        }
    };

    let mut locales: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
    for entry in std::fs::read_dir(&generated)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, format!("non-UTF-8 locale file {}", path.display()))
        })?;
        if let Some(id) = name_str.strip_suffix(".txt") {
            if id != "en" {
                locales.entry(id.to_owned()).or_default().0 = Some(path);
            }
        } else if let Some(id) = name_str.strip_suffix(".spans") {
            if id != "en" {
                locales.entry(id.to_owned()).or_default().1 = Some(path);
            }
        } else if name_str == "manifest.json" {
            // `rune_i18n::codegen::generate_later` emits `manifest.json` for manifest-driven
            // loaders; `opencode-i18n` builds its own `BUNDLE_MANIFEST` and Windows/macOS/Linux
            // packagers stage only `<id>.txt` and `<id>.spans`.
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected file in generated i18n dir: {name_str}"),
            ));
        }
    }

    let mut written: HashSet<OsString> = HashSet::with_capacity(locales.len() * 2);
    let mut manifest = String::from(
        "type ManifestEntry = (&'static str, usize, u64, u64, usize, u64, u64);
         const BUNDLE_MANIFEST: &[ManifestEntry] = &[
",
    );
    let mut share_files = String::from("pub(crate) const SHARE_FILES: &[&str] = &[\n");
    for (id, (txt_path, spans_path)) in &locales {
        let txt_path = txt_path.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("missing generated {id}.txt"))
        })?;
        let spans_path = spans_path.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("missing generated {id}.spans"))
        })?;
        let txt = std::fs::read(txt_path)?;
        let spans = std::fs::read(spans_path)?;
        let (txt_h1, txt_h2) = fnv1a_128(&txt);
        let (spans_h1, spans_h2) = fnv1a_128(&spans);
        let txt_name = OsString::from(format!("{id}.txt"));
        let spans_name = OsString::from(format!("{id}.spans"));
        if let Some(beside) = &beside {
            write_if_changed(&beside.join(&txt_name), &txt)?;
            write_if_changed(&beside.join(&spans_name), &spans)?;
        }
        written.insert(txt_name);
        written.insert(spans_name);
        writeln!(
            manifest,
            "    ({id:?}, {}, 0x{txt_h1:016x}, 0x{txt_h2:016x}, {}, 0x{spans_h1:016x}, 0x{spans_h2:016x}),",
            txt.len(),
            spans.len(),
        )
        .ok();
        let share_spans = format!("i18n/{id}.spans");
        let share_txt = format!("i18n/{id}.txt");
        writeln!(share_files, "    {share_spans:?},\n    {share_txt:?},").ok();
    }
    manifest.push_str("];
");
    share_files.push_str("];\n");
    manifest.push_str(&share_files);
    std::fs::write(out.join("bundle_manifest.rs"), manifest)?;

    if let Some(beside) = &beside {
        // Remove stale locale files left behind when a locale is dropped or renamed across builds.
        for entry in std::fs::read_dir(beside)? {
            let entry = entry?;
            if !written.contains(&entry.file_name()) {
                let path = entry.path();
                if path.is_dir() {
                    std::fs::remove_dir_all(path).ok();
                } else {
                    std::fs::remove_file(path).ok();
                }
            }
        }
    }
    Ok(())
}
