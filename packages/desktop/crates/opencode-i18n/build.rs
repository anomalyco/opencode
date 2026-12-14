#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

/// Standalone JSON -> `.txt`/`.spans`/`i18n.rs` catalog codegen matching `rune_i18n::codegen`,
/// using only `std` and `serde_json` so `opencode-i18n/build.rs` does not compile ICU4X or
/// `windows` onto the build host.
mod codegen {
    use core::cmp::Ordering;
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fmt::Write as _;
    use std::path::Path;
    use std::{fs, io};

    use serde_json::Value;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PluralCategory {
        Zero,
        One,
        Two,
        Few,
        Many,
        Other,
    }

    impl PluralCategory {
        const ALL: [Self; 6] = [
            Self::Zero,
            Self::One,
            Self::Two,
            Self::Few,
            Self::Many,
            Self::Other,
        ];

        const fn suffix(self) -> &'static str {
            match self {
                Self::Zero => "zero",
                Self::One => "one",
                Self::Two => "two",
                Self::Few => "few",
                Self::Many => "many",
                Self::Other => "other",
            }
        }
    }

    pub(super) fn generate(dir: &Path, out_dir: &Path) -> io::Result<()> {
        let arch = std::env::var_os("CARGO_CFG_TARGET_ARCH");
        let os = std::env::var_os("CARGO_CFG_TARGET_OS");
        write(dir, out_dir, is_browser_target(arch.as_deref(), os.as_deref()))
    }

    pub(super) fn generate_later(dir: &Path, out_dir: &Path) -> io::Result<()> {
        write(dir, out_dir, true)
    }

    /// Returns `true` only for browser WebAssembly (`wasm32-unknown-unknown`), excluding WASI and
    /// other non-browser `wasm32` targets.
    fn is_browser_target(arch: Option<&std::ffi::OsStr>, os: Option<&std::ffi::OsStr>) -> bool {
        arch.is_some_and(|a| a == "wasm32") && os.is_some_and(|o| o == "unknown")
    }

    fn write(dir: &Path, out_dir: &Path, later: bool) -> io::Result<()> {
        println!("cargo:rerun-if-changed={}", dir.display());
        let manifest = read_json(&dir.join("locales.json"))?;
        let layers: Vec<&str> = manifest["layers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let locales = locales(&manifest)?;

        let messages: Vec<BTreeMap<String, String>> = locales
            .iter()
            .map(|locale| {
                let mut merged = BTreeMap::new();
                for layer in &layers {
                    let path = dir.join(layer).join([locale.id.as_str(), ".json"].concat());
                    let value = match read_json(&path) {
                        Ok(value) => value,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    };
                    let Value::Object(map) = value else {
                        return Err(invalid(format!("{} is not a JSON object", path.display())));
                    };
                    merged.extend(map.into_iter().filter_map(|(key, value)| match value {
                        Value::String(text) => Some((key, text)),
                        _ => None,
                    }));
                }
                Ok(merged)
            })
            .collect::<io::Result<_>>()?;

        let source = &messages[0];
        let mut one_key = String::new();
        let mut plurals: Vec<&str> = source
            .keys()
            .filter_map(|key| key.strip_suffix(".other"))
            .filter(|base| {
                one_key.clear();
                one_key.push_str(*base);
                one_key.push_str(".one");
                source.contains_key(one_key.as_str())
            })
            .collect();
        plurals.sort_unstable();
        let mut keys: BTreeSet<&str> = source.keys().map(String::as_str).collect();
        for locale in &messages {
            keys.extend(locale.keys().map(String::as_str).filter(|key| {
                key.rsplit_once('.').is_some_and(|(base, category)| {
                    plurals.binary_search(&base).is_ok()
                        && PluralCategory::ALL.iter().any(|c| c.suffix() == category)
                })
            }));
        }
        let keys: Vec<&str> = keys.into_iter().collect();

        let parents = fallback_parents(locales.iter().map(|locale| locale.tag.as_str()));
        let blobs = out_dir.join("i18n");
        fs::create_dir_all(&blobs)?;
        for (index, (locale, map)) in locales.iter().zip(&messages).enumerate() {
            let own = |key: &str| map.get(key).map(String::as_str);
            let (text, spans) = blob(&keys, own, |key| {
                if !locale.rtl {
                    return None;
                }
                resolve_rtl_fallback(
                    key,
                    &plurals,
                    &own,
                    FallbackChain::new(&parents, index).skip(1),
                    |anc| locales[anc].rtl,
                    |anc, k| messages[anc].get(k).map(String::as_str),
                )
            });
            fs::write(blobs.join([locale.id.as_str(), ".txt"].concat()), text)?;
            fs::write(blobs.join([locale.id.as_str(), ".spans"].concat()), spans)?;
        }
        fs::write(
            out_dir.join("i18n.rs"),
            source_file(&keys, &plurals, &locales, later),
        )
    }

    struct Locale {
        id: String,
        tag: String,
        label: String,
        rtl: bool,
    }

    fn locales(manifest: &Value) -> io::Result<Vec<Locale>> {
        let list = manifest["locales"].as_array().filter(|list| !list.is_empty());
        let list = list.ok_or_else(|| invalid("locales.json lists no locales".into()))?;
        list.iter()
            .map(|entry| {
                let field = |name: &str| entry[name].as_str().map(str::to_owned);
                let id = field("id")
                    .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
                let id = id.ok_or_else(|| {
                    invalid(format!(
                        "locale entry {entry} needs an id of letters, digits, - or _"
                    ))
                })?;
                Ok(Locale {
                    tag: field("tag").unwrap_or_else(|| id.clone()),
                    label: field("label").unwrap_or_else(|| id.clone()),
                    rtl: entry["rtl"].as_bool().unwrap_or(false),
                    id,
                })
            })
            .collect()
    }

    fn normalize_tag(tag: &str) -> String {
        let trimmed = tag.trim();
        let mut out = String::with_capacity(trimmed.len());
        for segment in trimmed.split(['-', '_']).filter(|s| !s.is_empty()) {
            if !out.is_empty() {
                out.push('-');
            }
            let start = out.len();
            out.push_str(segment);
            out[start..].make_ascii_lowercase();
        }
        out
    }

    fn parent_tag(tag: &str) -> Option<&str> {
        let (mut prefix, _) = tag.rsplit_once('-')?;
        loop {
            let last = prefix.rsplit_once('-').map_or(prefix, |(_, tail)| tail);
            if last.len() != 1 {
                return Some(prefix);
            }
            prefix = prefix.rsplit_once('-')?.0;
        }
    }

    fn fallback_parents<'a>(tags: impl IntoIterator<Item = &'a str>) -> Box<[Option<usize>]> {
        let normalized: Vec<String> = tags.into_iter().map(normalize_tag).collect();
        let mut first_index: HashMap<&str, usize> = HashMap::with_capacity(normalized.len());
        for (idx, tag) in normalized.iter().enumerate() {
            if !tag.is_empty() {
                first_index.entry(tag.as_str()).or_insert(idx);
            }
        }

        normalized
            .iter()
            .enumerate()
            .map(|(idx, tag)| {
                if idx == 0 {
                    return None;
                }
                let mut candidate = tag.as_str();
                while let Some(parent) = parent_tag(candidate) {
                    if let Some(&parent_idx) = first_index.get(parent) {
                        return Some(parent_idx);
                    }
                    candidate = parent;
                }
                Some(0)
            })
            .collect()
    }

    struct FallbackChain<'a> {
        parents: &'a [Option<usize>],
        next: Option<usize>,
        remaining: usize,
    }

    impl<'a> FallbackChain<'a> {
        fn new(parents: &'a [Option<usize>], locale: usize) -> Self {
            let next = if parents.is_empty() {
                None
            } else if locale < parents.len() {
                Some(locale)
            } else {
                Some(0)
            };
            Self {
                parents,
                next,
                remaining: parents.len(),
            }
        }
    }

    impl Iterator for FallbackChain<'_> {
        type Item = usize;

        fn next(&mut self) -> Option<usize> {
            let current = self.next?;
            if self.remaining == 0 {
                self.next = None;
                return None;
            }
            self.remaining -= 1;
            self.next = self.parents.get(current).copied().flatten();
            Some(current)
        }
    }

    fn blob<'m, 's>(
        keys: &[&str],
        message: impl Fn(&str) -> Option<&'m str>,
        isolate: impl Fn(&str) -> Option<&'s str>,
    ) -> (String, Vec<u8>) {
        let mut text = String::new();
        let mut spans = Vec::with_capacity(keys.len() * 8);
        for key in keys {
            let (start, len) = if let Some(message) = message(key) {
                let start = text.len() as u32;
                text.push_str(message);
                (start, message.len() as u32)
            } else if let Some(fallback) = isolate(key) {
                let start = text.len() as u32;
                text.push('\u{2066}');
                text.push_str(fallback);
                text.push('\u{2069}');
                (start, (text.len() - start as usize) as u32)
            } else {
                (u32::MAX, 0)
            };
            spans.extend_from_slice(&start.to_le_bytes());
            spans.extend_from_slice(&len.to_le_bytes());
        }
        (text, spans)
    }

    fn resolve_rtl_fallback<'m, 's>(
        key: &str,
        plurals: &[&str],
        own: &impl Fn(&str) -> Option<&'m str>,
        ancestors: impl Iterator<Item = usize>,
        is_rtl: impl Fn(usize) -> bool,
        ancestor_message: impl Fn(usize, &str) -> Option<&'s str>,
    ) -> Option<&'s str> {
        if let Some((base, category)) = plural_key(key, plurals) {
            if category != PluralCategory::Other {
                let other_key = [base, ".", PluralCategory::Other.suffix()].concat();
                if own(&other_key).is_some() {
                    return None;
                }
                for anc in ancestors {
                    if let Some(msg) = ancestor_message(anc, key) {
                        return (!is_rtl(anc)).then_some(msg);
                    }
                    if ancestor_message(anc, &other_key).is_some() {
                        return None;
                    }
                }
                return None;
            }
            for anc in ancestors {
                if is_rtl(anc) {
                    if ancestor_message(anc, key).is_some()
                        || ancestor_has_any_plural_form(anc, base, &ancestor_message)
                    {
                        return None;
                    }
                } else if let Some(msg) = ancestor_message(anc, key) {
                    return Some(msg);
                }
            }
            return None;
        }

        for anc in ancestors {
            if let Some(msg) = ancestor_message(anc, key) {
                return (!is_rtl(anc)).then_some(msg);
            }
        }
        None
    }

    fn plural_key<'a>(key: &'a str, plurals: &[&str]) -> Option<(&'a str, PluralCategory)> {
        let (base, suffix) = key.rsplit_once('.')?;
        let category = PluralCategory::ALL
            .iter()
            .copied()
            .find(|c| c.suffix() == suffix)?;
        find(plurals, base)?;
        Some((base, category))
    }

    fn ancestor_has_any_plural_form<'s>(
        anc: usize,
        base: &str,
        ancestor_message: &impl Fn(usize, &str) -> Option<&'s str>,
    ) -> bool {
        let mut key = String::with_capacity(base.len() + 6);
        key.push_str(base);
        key.push('.');
        let prefix_len = key.len();
        PluralCategory::ALL.iter().any(|c| {
            key.truncate(prefix_len);
            key.push_str(c.suffix());
            ancestor_message(anc, &key).is_some()
        })
    }

    fn find(keys: &[&str], name: &str) -> Option<usize> {
        let (mut lo, mut hi) = (0, keys.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match keys[mid].as_bytes().cmp(name.as_bytes()) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    fn source_file(keys: &[&str], plurals: &[&str], locales: &[Locale], later: bool) -> String {
        let mut out = String::with_capacity(
            512 + keys.len() * 32 + plurals.len() * 64 + locales.len() * 192,
        );
        out.push_str(
            "// Generated by rune_i18n::codegen. Do not edit.\n\npub const KEYS: &[&str] = &[\n",
        );
        for key in keys {
            writeln!(out, "    {key:?},").ok();
        }
        out.push_str("];\n\npub const PLURALS: &[&str] = &[\n");
        for base in plurals {
            writeln!(out, "    {base:?},").ok();
        }
        writeln!(out, "];\n\nstatic PLURAL_FORMS: [[u32; 6]; {}] = [", plurals.len()).ok();
        let mut key_buf = String::new();
        for base in plurals {
            let forms = PluralCategory::ALL.map(|category| {
                key_buf.clear();
                key_buf.push_str(base);
                key_buf.push('.');
                key_buf.push_str(category.suffix());
                keys.binary_search(&key_buf.as_str())
                    .map_or(u32::MAX, |index| index as u32)
            });
            writeln!(out, "    {forms:?},").ok();
        }
        writeln!(
            out,
            "];\n\nstatic LOCALES: [::rune_i18n::LocaleInfo; {}] = [",
            locales.len()
        )
        .ok();
        for locale in locales {
            writeln!(
                out,
                "    ::rune_i18n::LocaleInfo::new({:?}, {:?}, {:?}, {}),",
                locale.id, locale.tag, locale.label, locale.rtl
            )
            .ok();
        }
        writeln!(
            out,
            "];\n\nstatic MESSAGES: [::rune_i18n::Messages; {}] = [",
            locales.len()
        )
        .ok();
        for (i, locale) in locales.iter().enumerate() {
            if later && i > 0 {
                out.push_str("    ::rune_i18n::Messages::later(),\n");
                continue;
            }
            writeln!(
                out,
                "    ::rune_i18n::Messages::new(include_str!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.txt\")), \
                 include_bytes!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.spans\"))),",
                locale.id
            )
            .ok();
        }
        out.push_str(
            "];\n\npub static CATALOG: ::rune_i18n::Catalog = \
             ::rune_i18n::Catalog::new(KEYS, PLURALS, &PLURAL_FORMS, &LOCALES, &MESSAGES);\n",
        );
        out
    }

    fn read_json(path: &Path) -> io::Result<Value> {
        let text = fs::read_to_string(path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        serde_json::from_str(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
    }

    #[cold]
    #[inline(never)]
    fn invalid(message: String) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }
}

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

fn main() -> io::Result<()> {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    println!("cargo:rustc-check-cfg=cfg(bundle_assets)");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_I18N");
    let bundle_assets = std::env::var_os("OPENCODE_RUNE_BUNDLE_ASSETS").is_some_and(|v| v == "1");
    let bundle_i18n = std::env::var_os("OPENCODE_RUNE_BUNDLE_I18N").is_some_and(|v| v == "1");
    let target_os = std::env::var_os("CARGO_CFG_TARGET_OS");
    let is_macos_or_windows = target_os
        .as_deref()
        .is_some_and(|os| os == "macos" || os == "windows");
    let is_linux = target_os.as_deref().is_some_and(|os| os == "linux");
    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").is_some_and(|arch| arch == "wasm32");
    // Linux packaged builds (`apps/desktop/scripts/package-linux.sh`) stage only the executable,
    // so `OPENCODE_RUNE_BUNDLE_ASSETS=1` stays macOS/Windows-only while `OPENCODE_RUNE_BUNDLE_I18N=1`
    // enables externalized locales across macOS, Windows, and Linux dev builds.
    let bundled = !is_wasm
        && ((bundle_assets && is_macos_or_windows)
            || (bundle_i18n && (is_macos_or_windows || is_linux)));
    if !bundled {
        return codegen::generate(Path::new("locales"), &out);
    }
    // Packaged macOS (`apps/desktop/scripts/build-app.sh`) and Windows
    // (`apps/installer/scripts/package.ps1`) builds (`OPENCODE_RUNE_BUNDLE_ASSETS=1`), as well as
    // fast local dev loops (`scripts/dev-fast.{sh,ps1}`, `OPENCODE_RUNE_BUNDLE_I18N=1`) on
    // Windows, macOS, and Linux, keep English embedded in the binary and ship every other language
    // as `<id>.txt` and `<id>.spans` (`src/bundle.rs`): on macOS XProtect reads every byte of a
    // new exe before launch, on Windows it trims ~8 MiB of unused `.rdata` from
    // `opencode-desktop.dll`, and in `dev-fast` it strips ~8 MiB of static locale `.rodata` from
    // every relink without enabling `apps/desktop`'s macOS font-bundle `cfg(bundle_assets)`. The
    // files go beside the binary (`target/[<triple>/]<profile>/i18n`), where both the packaging
    // scripts and local `cargo run` launches pick them up.
    println!("cargo:rustc-cfg=bundle_assets");
    let generated = out.join("i18n");
    // Clear previous outputs first so dropped or renamed locales do not linger across rebuilds.
    std::fs::remove_dir_all(&generated).ok();
    codegen::generate_later(Path::new("locales"), &out)?;

    // In dev-only `OPENCODE_RUNE_BUNDLE_I18N=1` builds (never in `OPENCODE_RUNE_BUNDLE_ASSETS=1`
    // packaged builds), expose `OUT_DIR/i18n` so binaries built with a split Cargo `build.build-dir`
    // still find all externalized locales at runtime.
    let dev_i18n_only = bundle_i18n && !bundle_assets;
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
                format!(
                    "could not derive target profile directory from OUT_DIR={}",
                    out.display()
                ),
            ));
        }
    };

    let mut locales: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
    for entry in std::fs::read_dir(&generated)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("non-UTF-8 locale file {}", path.display()),
            )
        })?;
        if let Some(id) = name_str.strip_suffix(".txt") {
            if id != "en" {
                locales.entry(id.to_owned()).or_default().0 = Some(path);
            }
        } else if let Some(id) = name_str.strip_suffix(".spans") {
            if id != "en" {
                locales.entry(id.to_owned()).or_default().1 = Some(path);
            }
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected file in generated i18n dir: {name_str}"),
            ));
        }
    }

    let mut written: HashSet<OsString> = HashSet::with_capacity(locales.len() * 2);
    let mut manifest = String::from(
        "type ManifestEntry = (&'static str, usize, u64, u64, usize, u64, u64);\n\
         const BUNDLE_MANIFEST: &[ManifestEntry] = &[\n",
    );
    for (id, (txt_path, spans_path)) in &locales {
        let txt_path = txt_path.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("missing generated {id}.txt"))
        })?;
        let spans_path = spans_path.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing generated {id}.spans"),
            )
        })?;
        let txt = std::fs::read(txt_path)?;
        let spans = std::fs::read(spans_path)?;
        let (txt_h1, txt_h2) = fnv1a_128(&txt);
        let (spans_h1, spans_h2) = fnv1a_128(&spans);
        let txt_name = OsString::from(format!("{id}.txt"));
        let spans_name = OsString::from(format!("{id}.spans"));
        if let Some(beside) = &beside {
            std::fs::write(beside.join(&txt_name), &txt)?;
            std::fs::write(beside.join(&spans_name), &spans)?;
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
    }
    manifest.push_str("];\n");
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
