//! Build-script helpers for embedding Windows icons, version info (`VS_VERSION_INFO`), and
//! application manifests into executables and companion libraries via `winresource`.
//!
//! Kept standalone from `rune-update` so host `build.rs` crates compile only `winresource`
//! instead of pulling `rune-update`, `windows 0.62`, and `windows-registry` onto the build host.

#![forbid(unsafe_code)]

use std::path::Path;

/// Resources embedded into a Windows executable during `build.rs`.
pub struct Resources<'a> {
    icon: &'a Path,
    manifest: &'a Path,
    description: &'a str,
    product: &'a str,
    publisher: &'a str,
    file_name: &'a str,
    version: &'a str,
}

impl<'a> Resources<'a> {
    pub fn new(icon: &'a Path, manifest: &'a Path, file_name: &'a str, version: &'a str) -> Self {
        Self {
            icon,
            manifest,
            description: "",
            product: "",
            publisher: "",
            file_name,
            version,
        }
    }

    /// Sets `FileDescription`, `ProductName`, and `CompanyName`.
    pub fn names(mut self, description: &'a str, product: &'a str, publisher: &'a str) -> Self {
        self.description = description;
        self.product = product;
        self.publisher = publisher;
        self
    }
}

/// Compiles icon, manifest, and version resources into the executable being built.
pub fn embed(r: &Resources<'_>) -> Result<(), String> {
    println!("cargo:rerun-if-changed={}", r.icon.display());
    println!("cargo:rerun-if-changed={}", r.manifest.display());
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&r.icon.to_string_lossy())
        .set_manifest_file(&r.manifest.to_string_lossy());
    set_version(
        &mut res,
        r.file_name,
        r.version,
        r.description,
        r.product,
        r.publisher,
    );
    res.compile().map_err(|e| format!("windows resources: {e}"))
}

/// Compiles icon and version info into a companion library (`.dll`); Windows reads the
/// application manifest from the hosting `.exe`.
pub fn embed_library(
    icon: &Path,
    file_name: &str,
    version_text: &str,
    description: &str,
    product: &str,
    publisher: &str,
) -> Result<(), String> {
    println!("cargo:rerun-if-changed={}", icon.display());
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&icon.to_string_lossy());
    set_version(
        &mut res,
        file_name,
        version_text,
        description,
        product,
        publisher,
    );
    res.compile().map_err(|e| format!("windows resources: {e}"))
}

fn set_version(
    res: &mut winresource::WindowsResource,
    file_name: &str,
    version: &str,
    description: &str,
    product: &str,
    publisher: &str,
) {
    let packed = pack(version);
    res.set("FileDescription", description)
        .set("ProductName", product)
        .set("CompanyName", publisher)
        .set("OriginalFilename", file_name)
        .set(
            "InternalName",
            file_name.trim_end_matches(".exe").trim_end_matches(".dll"),
        )
        .set("FileVersion", version)
        .set("ProductVersion", version)
        .set("LegalCopyright", "")
        .set_version_info(winresource::VersionInfo::FILEVERSION, packed)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed);
}

/// Packs `major.minor.patch[-preN]` into a 64-bit `VS_FIXEDFILEINFO` version word.
pub fn pack(version: &str) -> u64 {
    let (core, pre) = version.split_once('-').unwrap_or((version, ""));
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let mut next = || u64::from(parts.next().unwrap_or(0));
    let (major, minor, patch) = (next(), next(), next());
    let trim_len = pre
        .as_bytes()
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let build = u64::from(pre[pre.len() - trim_len..].parse::<u16>().unwrap_or(0));
    (major << 48) | (minor << 32) | (patch << 16) | build
}
