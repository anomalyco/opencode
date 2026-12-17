// Build-time packing of `wasm32` built-in plugin `.psbc` modules into external
// `OUT_DIR/web-plugins/<id>.psbcpack` bundles (plus `index.json` and `PSBC_PACKS`),
// keeping `app_bg.wasm` free of idle plugin bytecode while leaving `plugin.manifest.json`,
// `icons/*.svg`, English `catalog-*.bin`, and `HOST_CHUNKS` embedded for Frame-0 chrome.
//
// Binary layout (`PSBP` v1):
//   magic:   b"PSBP" (4 bytes)
//   version: u32 LE  (1)
//   count:   u32 LE  (number of modules)
//   repeat `count` times (sorted deterministically by UTF-8 `rel` path):
//     path_len:   u32 LE
//     path_utf8:  [u8; path_len]
//     psbc_len:   u32 LE
//     psbc_bytes: [u8; psbc_len]

const PSBP_MAGIC: &[u8; 4] = b"PSBP";
const PSBP_VERSION: u32 = 1;
/// Must stay in sync with `psbc_web::MAX_PACK_BYTES` (4 MiB) and `MAX_PACK_MODULES` (1,024).
const MAX_PACK_BYTES: usize = 4 * 1024 * 1024;
const MAX_PACK_MODULES: usize = 1024;

fn pack_wasm_plugin_psbc(id: &str, psbc_files: &[(&str, std::path::PathBuf)]) -> (Vec<u8>, String) {
    let mut sorted: Vec<(&str, &std::path::Path)> =
        psbc_files.iter().map(|(rel, path)| (*rel, path.as_path())).collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    assert!(
        sorted.len() <= MAX_PACK_MODULES,
        "plugin {id} has {} modules, exceeding MAX_PACK_MODULES ({MAX_PACK_MODULES})",
        sorted.len()
    );

    let count = u32::try_from(sorted.len())
        .unwrap_or_else(|_| panic!("plugin {id} exceeds u32 module count"));
    let mut pack = Vec::with_capacity(12 + sorted.len() * 64);
    pack.extend_from_slice(PSBP_MAGIC);
    pack.extend_from_slice(&PSBP_VERSION.to_le_bytes());
    pack.extend_from_slice(&count.to_le_bytes());

    for (rel, path) in sorted {
        let bytes = std::fs::read(path)
            .unwrap_or_else(|e| panic!("read precompiled plugin module {id}/{rel}: {e}"));
        let path_len = u32::try_from(rel.len())
            .unwrap_or_else(|_| panic!("plugin {id} module path exceeds u32: {rel}"));
        let psbc_len = u32::try_from(bytes.len())
            .unwrap_or_else(|_| panic!("plugin {id} module bytes exceed u32: {rel}"));
        pack.extend_from_slice(&path_len.to_le_bytes());
        pack.extend_from_slice(rel.as_bytes());
        pack.extend_from_slice(&psbc_len.to_le_bytes());
        pack.extend_from_slice(&bytes);
    }

    assert!(
        pack.len() <= MAX_PACK_BYTES,
        "plugin {id} pack is {} bytes, exceeding MAX_PACK_BYTES ({MAX_PACK_BYTES})",
        pack.len()
    );
    let hash = format!("{:016x}", fnv1a_64_update(FNV1A_64_OFFSET, &pack));
    (pack, hash)
}

fn write_wasm_psbc_packs(
    out: &std::path::Path,
    entries: &[(&str, &[(&str, std::path::PathBuf)])],
    code: &mut String,
) {
    use std::fmt::Write as _;
    let packs_dir = out.join("web-plugins");
    std::fs::create_dir_all(&packs_dir)
        .unwrap_or_else(|e| panic!("create {}: {e}", packs_dir.display()));

    let mut expected_files: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(entries.len() + 1);
    expected_files.insert("index.json".to_owned());

    let mut index: Vec<serde_json::Value> = Vec::with_capacity(entries.len());
    code.push_str("#[allow(dead_code)]\npub static PSBC_PACKS: &[(&str, &str)] = &[\n");

    for (id, psbc_files) in entries {
        if psbc_files.is_empty() {
            continue;
        }
        let (pack, hash) = pack_wasm_plugin_psbc(id, psbc_files);
        let file = format!("{id}.psbcpack");
        write_if_changed(&packs_dir.join(&file), &pack);
        expected_files.insert(file.clone());
        writeln!(code, "    ({id:?}, {hash:?}),").ok();
        index.push(serde_json::json!({
            "id": id,
            "hash": hash,
            "file": file,
        }));
    }
    code.push_str("];\n");

    let index_bytes = serde_json::to_vec_pretty(&index)
        .unwrap_or_else(|e| panic!("serialize web-plugins/index.json: {e}"));
    write_if_changed(&packs_dir.join("index.json"), &index_bytes);

    // Prune stale `.psbcpack` files left behind by removed or newly excluded plugins.
    for entry in std::fs::read_dir(&packs_dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !expected_files.contains(&name) {
            let path = entry.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path).ok();
            } else {
                std::fs::remove_file(&path).ok();
            }
        }
    }
}