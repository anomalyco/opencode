// Build-time `.psbc` precompilation of static host JS helper chunks in
// `apps/desktop/src/plugin_host/` and `crates/opencode-plugin-runtime/src/`, included by
// `apps/desktop/build.rs`.

enum HostChunkSource {
    Const(&'static str),
    Inline,
}

struct HostChunkSpec {
    rel_path: &'static str,
    source: HostChunkSource,
    name: &'static str,
    out_file: &'static str,
}

/// Static host JS helper chunks shared by both native and `wasm32` builds inside
/// `apps/desktop/src/plugin_host/` and `crates/opencode-plugin-runtime/src/`.
const SHARED_HOST_CHUNKS: &[HostChunkSpec] = &[
    HostChunkSpec {
        rel_path: "src/plugin_host/runtime/vm.rs",
        source: HostChunkSource::Const("MARKDOWN_COMPONENTS"),
        name: "=opencode.markdown",
        out_file: "markdown.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/runtime/vm.rs",
        source: HostChunkSource::Inline,
        name: "=opencode.fire",
        out_file: "fire.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/server_sources.rs",
        source: HostChunkSource::Const("SOURCE_RUN_JS"),
        name: "=opencode.server_source",
        out_file: "server_source.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/ctx.rs",
        source: HostChunkSource::Const("FREEZE_OPTIONS_JS"),
        name: "=ctx.options",
        out_file: "ctx_options.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/ctx.rs",
        source: HostChunkSource::Const("LAZY_SERVICES_JS"),
        name: "=ctx.services",
        out_file: "ctx_services.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/ctx.rs",
        source: HostChunkSource::Const("CREATE_SIGNAL_WRAP"),
        name: "=ctx.CreateSignal",
        out_file: "ctx_create_signal.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/ctx.rs",
        source: HostChunkSource::Const("ADD_METHODS_JS"),
        name: "=ctx.Add",
        out_file: "ctx_add.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/commands.rs",
        source: HostChunkSource::Const("COMMAND_JS"),
        name: "=opencode.command",
        out_file: "command.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/bridge/commands.rs",
        source: HostChunkSource::Const("TOOL_JS"),
        name: "=opencode.tool",
        out_file: "tool.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/services/mod.rs",
        source: HostChunkSource::Const("LAZY_SIGNALS_JS"),
        name: "=lazy_signals",
        out_file: "lazy_signals.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/services/mod.rs",
        source: HostChunkSource::Const("TRACK_SIGNAL_JS"),
        name: "=track_signal",
        out_file: "track_signal.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/services/audio.rs",
        source: HostChunkSource::Const("START_CAPTURE_JS"),
        name: "=Audio.StartCaptureAsync",
        out_file: "audio_start_capture.psbc",
    },
    // Static host JS helper chunks shared across targets inside `crates/opencode-plugin-runtime/src/`.
    // (`askpass.rs` is native-only and listed in `NATIVE_HOST_CHUNKS` below.)
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/js.rs",
        source: HostChunkSource::Const("ASYNC_TRACK_JS"),
        name: "=opencode.async_track",
        out_file: "async_track.psbc",
    },
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/js_resource.rs",
        source: HostChunkSource::Const("LAZY_RESOURCE_TEXT_JS"),
        name: "=opencode.resource_text",
        out_file: "resource_text.psbc",
    },
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/contracts.rs",
        source: HostChunkSource::Const("ARRAY_SET_JS"),
        name: "=@opencode/contracts",
        out_file: "contracts.psbc",
    },
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/contribs.rs",
        source: HostChunkSource::Const("PLUGIN_MODULE"),
        name: "=@opencode/plugin",
        out_file: "plugin_module.psbc",
    },
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/i18n.rs",
        source: HostChunkSource::Const("REMEMBERED"),
        name: "=I18n",
        out_file: "i18n.psbc",
    },
];

/// Native-only static host JS helper chunks (compiled out on `wasm32`) embedded only for native
/// `embed-plugins` builds so mounting native services such as `Browser` avoids synchronous runtime
/// JS compilation on the UI thread.
const NATIVE_HOST_CHUNKS: &[HostChunkSpec] = &[
    HostChunkSpec {
        rel_path: "src/plugin_host/native/browser.rs",
        source: HostChunkSource::Const("OPEN_ASYNC_WRAPPER"),
        name: "=Browser.OpenAsync",
        out_file: "browser_open_async.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/native/browser/chrome.rs",
        source: HostChunkSource::Const("OPEN_OR_REUSE_WRAPPER"),
        name: "=Browser.OpenOrReuseAgentTabAsync",
        out_file: "browser_open_or_reuse.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/native/browser/history.rs",
        source: HostChunkSource::Const("HISTORY_IMPORT_ASYNC_WRAPPER"),
        name: "=Browser.HistoryImportProfileAsync",
        out_file: "browser_history_import.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/native/browser/tab.rs",
        source: HostChunkSource::Const("TAB_ASYNCS_WRAPPER"),
        name: "=BrowserTab.asyncs",
        out_file: "browser_tab_asyncs.psbc",
    },
    HostChunkSpec {
        rel_path: "src/plugin_host/native/embeds/bridge.rs",
        source: HostChunkSource::Const("EMBED_MESSAGE_PROXY_JS"),
        name: "=Embeds.Message",
        out_file: "embeds_message.psbc",
    },
    HostChunkSpec {
        rel_path: "../../crates/opencode-plugin-runtime/src/askpass.rs",
        source: HostChunkSource::Const("LISTENER"),
        name: "=@opencode/askpass",
        out_file: "askpass.psbc",
    },
];

struct HostChunkMiss<'a> {
    spec: &'a HostChunkSpec,
    js: String,
    out_path: std::path::PathBuf,
    atomic_cache: bool,
}

fn host_chunk_cache_key(compiler_fp: &[u8], strip_source: bool, name: &str, src: &str) -> u128 {
    let mut h = FNV1A_128_OFFSET;
    let mode = if strip_source { "stripped" } else { "full" };
    for part in [b"host-chunk-psbc-v1".as_slice(), compiler_fp, mode.as_bytes(), name.as_bytes(), src.as_bytes()] {
        fnv1a_128_field(&mut h, part);
    }
    h
}

fn write_if_changed(path: &std::path::Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() != Some(bytes)
        && let Err(e) = std::fs::write(path, bytes)
    {
        panic!("write {}: {e}", path.display());
    }
}

/// Precompiles static host JS chunks in `apps/desktop/src/plugin_host/` and
/// `crates/opencode-plugin-runtime/src/` to `.psbc` bytecode, reusing content-hashed entries in
/// `OUT_DIR/psbc-cache/` so embedded builds decode them via `CompiledModule::from_bytes` without
/// compiling JavaScript at runtime. On `wasm32`, only `SHARED_HOST_CHUNKS` are emitted and source
/// text is stripped (`to_bytes_stripped`); on native, `NATIVE_HOST_CHUNKS` are included and full
/// source metadata (`to_bytes`) is kept to match `embed_plugins.rs` and preserve line/column
/// stack traces and `Function.prototype.toString`.
fn emit_host_chunks(
    manifest_dir: &std::path::Path,
    out: &std::path::Path,
    cache_dir: &std::path::Path,
    compiler_fp: Option<&[u8]>,
    wasm: bool,
    code: &mut String,
) {
    use std::fmt::Write as _;
    let strip_source = wasm;
    let psbc_dir = out.join("host_chunks_psbc");
    let native_specs: &[HostChunkSpec] = if wasm { &[] } else { NATIVE_HOST_CHUNKS };

    let mut file_cache: std::collections::BTreeMap<&str, String> = std::collections::BTreeMap::new();
    let mut outputs: Vec<(&HostChunkSpec, std::path::PathBuf)> =
        Vec::with_capacity(SHARED_HOST_CHUNKS.len() + native_specs.len());
    let mut misses: Vec<HostChunkMiss<'_>> = Vec::new();
    for spec in SHARED_HOST_CHUNKS.iter().chain(native_specs) {
        let file_text = file_cache.entry(spec.rel_path).or_insert_with(|| {
            let src_path = manifest_dir.join(spec.rel_path);
            println!("cargo:rerun-if-changed={}", src_path.display());
            std::fs::read_to_string(&src_path)
                .unwrap_or_else(|e| panic!("read {}: {e}", src_path.display()))
        });
        let js = extract_host_chunk_source(file_text, spec);
        let (out_path, cached, atomic_cache) = if let Some(fp) = compiler_fp {
            let key = host_chunk_cache_key(fp, strip_source, spec.name, &js);
            let path = cache_dir.join(format!("host-{key:032x}.psbc"));
            let hit = cache_hit(&path);
            (path, hit, true)
        } else {
            (psbc_dir.join(spec.out_file), false, false)
        };
        if !cached {
            misses.push(HostChunkMiss {
                spec,
                js,
                out_path: out_path.clone(),
                atomic_cache,
            });
        }
        outputs.push((spec, out_path));
    }

    if !misses.is_empty() {
        if compiler_fp.is_none() {
            std::fs::create_dir_all(&psbc_dir)
                .unwrap_or_else(|e| panic!("create {}: {e}", psbc_dir.display()));
        }
        // Always compile on an 8 MiB stack thread (never the build script's 1 MiB Windows main stack).
        let compiled = std::thread::scope(|scope| {
            let handle = std::thread::Builder::new()
                .name("desktop-host-chunks-psbc".to_owned())
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    let rt = rune_psychoscript::psychoscript::Runtime::make();
                    misses
                        .iter()
                        .map(|miss| {
                            rt.compile_module(&miss.js, miss.spec.name)
                                .map(|m| if strip_source { m.to_bytes_stripped() } else { m.to_bytes() })
                                .unwrap_or_else(|diag| {
                                    panic!(
                                        "failed to precompile host chunk {} from {}: {}",
                                        miss.spec.name,
                                        miss.spec.rel_path,
                                        diag.message_lossy()
                                    )
                                })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|e| panic!("spawn desktop-host-chunks-psbc worker: {e}"));
            handle
                .join()
                .unwrap_or_else(|_| panic!("desktop-host-chunks-psbc worker panicked"))
        });
        for (idx, (miss, bytes)) in misses.iter().zip(compiled).enumerate() {
            if miss.atomic_cache {
                write_cache_atomic(&miss.out_path, &bytes, idx);
            } else {
                write_if_changed(&miss.out_path, &bytes);
            }
        }
    }

    code.push_str("#[allow(dead_code)]\npub static HOST_CHUNKS: &[(&str, &[u8])] = &[\n");
    for (spec, psbc_path) in outputs {
        writeln!(
            code,
            "    ({:?}, include_bytes!({:?})),",
            spec.name,
            psbc_path.display().to_string(),
        )
        .ok();
    }
    code.push_str("];\n");
}

fn extract_host_chunk_source(file_text: &str, spec: &HostChunkSpec) -> String {
    // Match rustc's CRLF -> LF normalization so hashes match compiled `&'static str` literals on all OSes.
    let normalized = file_text.replace("\r\n", "\n");
    let rest = match spec.source {
        HostChunkSource::Const(ident) => {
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
        HostChunkSource::Inline => {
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
    parse_rust_str_literal(rest.trim_start(), spec)
}

fn parse_rust_str_literal(s: &str, spec: &HostChunkSpec) -> String {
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
