//! `opencode-desktop --write-plugin-types <dir>`: writes what a plugin author's editor needs
//! beside their plugins (`opencode.d.ts`, `types/*.d.ts`, `tsconfig.json`, `plugin.schema.json`),
//! generated from the contract this app implements, and exits.

use std::path::Path;

/// Relative paths copied from `Contents/Resources/plugin-types/` when `cfg(bundle_assets)` is set.
/// Keep in sync with `opencode_plugin_spec::AUTHOR_FILES` and `apps/desktop/scripts/build-app.sh`.
#[cfg(bundle_assets)]
const AUTHOR_FILE_NAMES: &[&str] = &[
    "tsconfig.json",
    "opencode.d.ts",
    "types/ui.d.ts",
    "types/plugin.d.ts",
    "plugin.schema.json",
];

fn ensure_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| path_err(parent, &e))?;
    }
    Ok(())
}

/// Writes the files into `dir`; the paths written, or why it stopped.
#[cfg(not(bundle_assets))]
pub fn write(dir: &Path) -> Result<Vec<String>, String> {
    let mut wrote = Vec::new();
    for (rel, content) in opencode_plugin_spec::AUTHOR_FILES {
        let path = dir.join(rel);
        ensure_parent(&path)?;
        std::fs::write(&path, content).map_err(|e| path_err(&path, &e))?;
        wrote.push(path.display().to_string());
    }
    Ok(wrote)
}

/// Writes the files into `dir`; the paths written, or why it stopped.
#[cfg(bundle_assets)]
pub fn write(dir: &Path) -> Result<Vec<String>, String> {
    let src_root = crate::bundle::path("plugin-types")
        .ok_or_else(|| "plugin-types directory missing from app bundle".to_owned())?;
    let mut wrote = Vec::new();
    for rel in AUTHOR_FILE_NAMES {
        let src = src_root.join(rel);
        let content = std::fs::read(&src).map_err(|e| path_err(&src, &e))?;
        let path = dir.join(rel);
        ensure_parent(&path)?;
        std::fs::write(&path, content).map_err(|e| path_err(&path, &e))?;
        wrote.push(path.display().to_string());
    }
    Ok(wrote)
}

/// The `<path>: <error>` line for a failed write, kept out of the loop above.
#[cold]
#[inline(never)]
fn path_err(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

/// Handles `--write-plugin-types <dir>` at launch: true when it ran (the app then exits).
pub fn from_args() -> bool {
    let Some(dir) = crate::arg("--write-plugin-types") else { return false };
    match write(Path::new(&dir)) {
        Ok(paths) => {
            for p in paths {
                println!("wrote {p}");
            }
            println!("contract {}", opencode_plugin_spec::CONTRACT);
        }
        Err(e) => eprintln!("--write-plugin-types: {e}"),
    }
    true
}
