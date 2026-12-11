//! Ensures every `<!-- example: <name>#<region> -->` block in `packages/ai-rs/README.md`
//! stays byte-for-byte in sync with `crates/opencode-ai/examples/<name>.rs`, mirroring
//! `packages/ai/test/examples.test.ts`'s README snippet sync check.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn ai_rs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("packages/ai-rs root exists")
}

fn extract_regions(source: &str, file_label: &str) -> BTreeMap<String, String> {
    let lines: Vec<&str> = source.lines().collect();
    let mut parts_by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(id) = trimmed.strip_prefix("// #region ") {
            let id = id.trim();
            assert!(!id.is_empty(), "empty #region id in {file_label}:{}", i + 1);
            let Some(end_rel) = lines[i + 1..]
                .iter()
                .position(|line| line.trim() == "// #endregion")
            else {
                panic!("unclosed #region {id} in {file_label}:{}", i + 1);
            };
            let end = i + 1 + end_rel;
            let body = &lines[i + 1..end];
            let indent = body
                .iter()
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.bytes().take_while(|&b| b == b' ').count())
                .min()
                .unwrap_or(0);
            let dedented: String = body
                .iter()
                .map(|line| {
                    if line.len() >= indent {
                        &line[indent..]
                    } else {
                        line.trim_start()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            parts_by_id.entry(id.to_owned()).or_default().push(dedented);
            i = end + 1;
            continue;
        }
        i += 1;
    }
    parts_by_id
        .into_iter()
        .map(|(id, parts)| (id, parts.join("\n\n")))
        .collect()
}

fn collect_all_regions(examples_dir: &Path) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    let mut entries: Vec<PathBuf> = fs::read_dir(examples_dir)
        .expect("examples directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("rs"))
        .collect();
    entries.sort();

    for path in entries {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("utf-8 example file stem");
        let source = fs::read_to_string(&path).expect("readable example file");
        for (id, code) in extract_regions(&source, stem) {
            all.insert(format!("{stem}#{id}"), code);
        }
    }
    all
}

#[test]
fn readme_example_snippets_match_regions() {
    let root = ai_rs_root();
    let readme_path = root.join("README.md");
    let readme = fs::read_to_string(&readme_path).expect("packages/ai-rs/README.md exists");
    let examples_dir = root.join("crates/opencode-ai/examples");
    let snippets = collect_all_regions(&examples_dir);

    let lines: Vec<&str> = readme.lines().collect();
    let mut checked = 0usize;
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx].trim();
        if let Some(rest) = line.strip_prefix("<!-- example: ")
            && let Some(key) = rest.strip_suffix(" -->")
        {
            let expected = snippets.get(key).unwrap_or_else(|| {
                panic!(
                    "README.md:{} references missing example region `{key}`",
                    idx + 1
                )
            });
            let mut fence_start = idx + 1;
            while fence_start < lines.len() && lines[fence_start].trim().is_empty() {
                fence_start += 1;
            }
            assert!(
                fence_start < lines.len() && lines[fence_start].trim() == "```rust",
                "README.md:{} marker `{key}` must be followed by a ```rust fenced block",
                idx + 1
            );
            let Some(fence_end_rel) = lines[fence_start + 1..]
                .iter()
                .position(|l| l.trim() == "```")
            else {
                panic!(
                    "README.md:{} unclosed ```rust block for `{key}`",
                    fence_start + 1
                );
            };
            let fence_end = fence_start + 1 + fence_end_rel;
            let actual = lines[fence_start + 1..fence_end].join("\n");
            assert_eq!(
                actual, *expected,
                "README.md snippet for `{key}` is out of sync with crates/opencode-ai/examples/"
            );
            checked += 1;
            idx = fence_end + 1;
            continue;
        }
        idx += 1;
    }

    assert!(
        checked >= 20,
        "expected README.md to verify at least 20 synced example blocks, found {checked}"
    );
}
