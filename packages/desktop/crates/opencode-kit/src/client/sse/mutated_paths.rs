//! Worker-side extraction of the paths a file-mutating `session.tool.success` changed, so UI
//! reactions (`files::watch`) can invalidate only those paths instead of the whole workspace.

/// Upper bound on changed paths forwarded to UI-thread reactions for one tool success; larger
/// changes fall back to a broad invalidation.
const MAX_MUTATED_PATHS: usize = 64;

#[derive(serde::Deserialize)]
struct WireFileRef {
    #[serde(default)]
    file: Option<String>,
    #[serde(default, rename = "filePath")]
    file_path: Option<String>,
    #[serde(default, rename = "movePath")]
    move_path: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(serde::Deserialize)]
struct WireMutatedMeta {
    #[serde(default)]
    filediff: Option<WireFileRef>,
    #[serde(default)]
    files: Option<Vec<WireFileRef>>,
}

/// Extracts the bounded list of paths changed by a file-mutating tool success from its wire
/// `metadata`, skipping patch bodies. Returns `None` when any entry names no path, the list is
/// empty or exceeds [`MAX_MUTATED_PATHS`], or the metadata does not parse, so callers keep the
/// broad workspace invalidation for unknown or incomplete changes.
pub(super) fn scan(raw_meta: &str) -> Option<Box<[Box<str>]>> {
    let clean = crate::json::sanitize_str(raw_meta);
    let meta = serde_json::from_str::<WireMutatedMeta>(&clean).ok()?;
    let mut out: Vec<Box<str>> = Vec::new();
    let mut add = |entry: &WireFileRef| -> Option<()> {
        let mut named = false;
        for p in [&entry.file, &entry.file_path, &entry.move_path, &entry.path] {
            let Some(p) = p.as_deref().map(str::trim).filter(|p| !p.is_empty()) else {
                continue;
            };
            named = true;
            if !out.iter().any(|o| &**o == p) {
                out.push(Box::from(p));
            }
        }
        named.then_some(())
    };
    let files = meta.files.unwrap_or_default();
    match &meta.filediff {
        Some(diff) if files.is_empty() => add(diff)?,
        Some(diff) => {
            let _ = add(diff);
        }
        None => {}
    }
    for entry in &files {
        add(entry)?;
    }
    (!out.is_empty() && out.len() <= MAX_MUTATED_PATHS).then(|| out.into_boxed_slice())
}
