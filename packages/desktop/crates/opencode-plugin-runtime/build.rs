//! Build-time `.psbc` precompilation of static host JS helper chunks in
//! `opencode-plugin-runtime` for `wasm32` targets so the browser Wasm module omits the
//! JavaScript compiler (`rune-psychoscript/compiler` and all `oxc_*` crates).

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

enum ChunkSource {
    Const(&'static str),
    Inline,
}

struct ChunkSpec {
    rel_path: &'static str,
    source: ChunkSource,
    name: &'static str,
    out_file: &'static str,
}

/// Static host JS helper chunks evaluated on `wasm32` inside `opencode-plugin-runtime`.
/// (`src/askpass.rs` is native-only and omitted from `wasm32`.)
const WASM_CHUNKS: &[ChunkSpec] = &[
    ChunkSpec {
        rel_path: "src/js.rs",
        source: ChunkSource::Const("ASYNC_TRACK_JS"),
        name: "=opencode.async_track",
        out_file: "async_track.psbc",
    },
    ChunkSpec {
        rel_path: "src/js_resource.rs",
        source: ChunkSource::Const("LAZY_RESOURCE_TEXT_JS"),
        name: "=opencode.resource_text",
        out_file: "resource_text.psbc",
    },
    ChunkSpec {
        rel_path: "src/contracts.rs",
        source: ChunkSource::Inline,
        name: "=@opencode/contracts",
        out_file: "contracts.psbc",
    },
    ChunkSpec {
        rel_path: "src/contribs.rs",
        source: ChunkSource::Const("PLUGIN_MODULE"),
        name: "=@opencode/plugin",
        out_file: "plugin_module.psbc",
    },
    ChunkSpec {
        rel_path: "src/i18n.rs",
        source: ChunkSource::Const("REMEMBERED"),
        name: "=I18n",
        out_file: "i18n.psbc",
    },
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = PathBuf::from(
        std::env::var_os("OUT_DIR").unwrap_or_else(|| panic!("OUT_DIR is not set")),
    );
    let wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").is_some_and(|arch| arch == "wasm32");
    if !wasm {
        write_if_changed(
            &out_dir.join("host_chunks.rs"),
            b"pub const CHUNKS: &[(&str, u64, &[u8])] = &[];\n",
        );
        return;
    }

    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .unwrap_or_else(|| panic!("CARGO_MANIFEST_DIR is not set")),
    );
    let psbc_dir = out_dir.join("host_chunks_psbc");
    std::fs::create_dir_all(&psbc_dir)
        .unwrap_or_else(|e| panic!("create {}: {e}", psbc_dir.display()));

    let mut extracted: Vec<(&ChunkSpec, String, u64)> = Vec::with_capacity(WASM_CHUNKS.len());
    for spec in WASM_CHUNKS {
        let src_path = manifest_dir.join(spec.rel_path);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let file_text = std::fs::read_to_string(&src_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", src_path.display()));
        let js = extract_chunk_source(&file_text, spec);
        let hash = fnv1a64(js.as_bytes());
        extracted.push((spec, js, hash));
    }

    // Compile on an 8 MiB stack thread (never the build script's 1 MiB Windows main stack).
    let compiled = std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("runtime-host-chunks-psbc".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || {
                let rt = rune_psychoscript::psychoscript::Runtime::make();
                extracted
                    .iter()
                    .map(|(spec, js, _)| {
                        rt.compile_module(js, spec.name)
                            .map(|m| m.to_bytes_stripped())
                            .unwrap_or_else(|diag| {
                                panic!(
                                    "failed to precompile host chunk {} from {}: {}",
                                    spec.name,
                                    spec.rel_path,
                                    diag.message_lossy()
                                )
                            })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|e| panic!("spawn runtime-host-chunks-psbc worker: {e}"));
        handle
            .join()
            .unwrap_or_else(|_| panic!("runtime-host-chunks-psbc worker panicked"))
    });

    let mut code = String::from("pub const CHUNKS: &[(&str, u64, &[u8])] = &[\n");
    for ((spec, _, hash), bytes) in extracted.iter().zip(compiled) {
        let psbc_path = psbc_dir.join(spec.out_file);
        write_if_changed(&psbc_path, &bytes);
        writeln!(
            code,
            "    ({:?}, {}, include_bytes!({:?})),",
            spec.name,
            fmt_u64_hex(*hash),
            psbc_path.display().to_string(),
        )
        .ok();
    }
    code.push_str("];\n");
    write_if_changed(&out_dir.join("host_chunks.rs"), code.as_bytes());
}

fn extract_chunk_source(file_text: &str, spec: &ChunkSpec) -> String {
    // Match rustc's CRLF -> LF normalization so hashes match compiled `&'static str` literals on all OSes.
    let normalized = file_text.replace("\r\n", "\n");
    let rest = match spec.source {
        ChunkSource::Const(ident) => {
            let needle = format!("const {ident}: &str =");
            let Some(pos) = normalized.find(&needle) else {
                panic!("{}: missing `{needle}` for host chunk {}", spec.rel_path, spec.name);
            };
            let after = &normalized[pos + needle.len()..];
            if after.contains(&needle) {
                panic!("{}: duplicate `{needle}` for host chunk {}", spec.rel_path, spec.name);
            }
            after
        }
        ChunkSource::Inline => {
            let needle = format!("{:?}", spec.name);
            let Some(pos) = normalized.find(&needle) else {
                panic!("{}: missing chunk name {needle}", spec.rel_path);
            };
            let after_name = &normalized[pos + needle.len()..];
            if after_name.contains(&needle) {
                panic!("{}: duplicate chunk name {needle}", spec.rel_path);
            }
            let Some(comma) = after_name.find(',') else {
                panic!("{}: missing comma after chunk name {needle}", spec.rel_path);
            };
            &after_name[comma + 1..]
        }
    };
    parse_rust_str(rest.trim_start(), spec)
}

fn parse_rust_str(s: &str, spec: &ChunkSpec) -> String {
    if let Some(after_r) = s.strip_prefix('r') {
        let hashes = after_r.bytes().take_while(|&b| b == b'#').count();
        let Some(body) = after_r[hashes..].strip_prefix('"') else {
            panic!("{}: expected raw string literal for {}", spec.rel_path, spec.name);
        };
        let mut end_delim = String::with_capacity(1 + hashes);
        end_delim.push('"');
        for _ in 0..hashes {
            end_delim.push('#');
        }
        let Some(end) = body.find(&end_delim) else {
            panic!("{}: unterminated raw string literal for {}", spec.rel_path, spec.name);
        };
        return body[..end].to_owned();
    }
    let Some(body) = s.strip_prefix('"') else {
        panic!("{}: expected string literal for {}", spec.rel_path, spec.name);
    };
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return out,
            '\\' => {
                let Some(esc) = chars.next() else {
                    panic!("{}: unterminated escape in {}", spec.rel_path, spec.name);
                };
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '0' => out.push('\0'),
                    '\n' => {
                        let rem = chars.as_str().trim_start_matches([' ', '\t']);
                        chars = rem.chars();
                    }
                    other => panic!(
                        "{}: unsupported string escape \\{other} in {}",
                        spec.rel_path, spec.name
                    ),
                }
            }
            other => out.push(other),
        }
    }
    panic!("{}: unterminated string literal for {}", spec.rel_path, spec.name);
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn fmt_u64_hex(v: u64) -> String {
    format!(
        "0x{:04x}_{:04x}_{:04x}_{:04x}u64",
        (v >> 48) & 0xffff,
        (v >> 32) & 0xffff,
        (v >> 16) & 0xffff,
        v & 0xffff,
    )
}

fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() != Some(bytes)
        && let Err(e) = std::fs::write(path, bytes)
    {
        panic!("write {}: {e}", path.display());
    }
}
