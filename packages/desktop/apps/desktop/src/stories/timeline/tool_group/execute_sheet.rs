use super::{App, Message, Part, ToolPayload, ToolStatus, tour};

pub(super) fn execute_sheet_variant(s: &mut App, variant: usize) {
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    let open = format!("execute-details:{sid}:call_execute_tour");
    tour(s, Some("c-call_shell_tour"), &[&open]);
    if variant == 0 {
        return;
    }
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    for m in &mut t.messages {
        let Message::Assistant(a) = m else { continue };
        a.parts.update_each(|_, part| {
            let Part::Tool(t) = part else { return false };
            if &*t.id != "call_execute_tour" {
                return false;
            }
            let (next_status, input, metadata) = match variant {
                1 => (
                    ToolStatus::Completed,
                    json!({ "code": "const res = await fetch(\"https://kiln.example.com/health\");\nreturn res.status;" }),
                    json!({ "output": "200" }),
                ),
                2 => (
                    ToolStatus::Completed,
                    json!({
                        "code": "const r = await tools.shell({ workdir: \"/workspace/kiln\", command: `curl -s -o /dev/null -w \"%{http_code}\\\\n\" https://kiln.example.com/health; curl -s -o /dev/null -w \"%{http_code}\\\\n\" https://kiln.example.com/v1/artifacts/latest` });\nreturn r.output;"
                    }),
                    json!({ "output": "200\n200" }),
                ),
                3 => {
                    let mut code_lines = vec![
                        "const env = await tools.read({ path: \"ci/toolchain.env\" });".to_owned(),
                        "const crates = await tools.read({ path: \"crates\" });".to_owned(),
                        "const targets = [".to_owned(),
                    ];
                    for target in [
                        "aarch64-apple-darwin",
                        "x86_64-apple-darwin",
                        "x86_64-unknown-linux-gnu",
                        "aarch64-unknown-linux-gnu",
                        "x86_64-pc-windows-msvc",
                        "aarch64-pc-windows-msvc",
                        "wasm32-unknown-unknown",
                        "wasm32-wasip2",
                    ] {
                        code_lines.push(format!("  \"{target}\","));
                    }
                    code_lines.extend([
                        "];".to_owned(),
                        "const report = targets.map((triple, idx) => ({".to_owned(),
                        "  triple,".to_owned(),
                        "  tier: idx < 5 ? 1 : 2,".to_owned(),
                        "  cached: true,".to_owned(),
                        "}));".to_owned(),
                        "return { toolchain: \"2026.1\", crates: crates.entries, report };".to_owned(),
                    ]);
                    let out = serde_json::to_string_pretty(&json!({
                        "toolchain": "2026.1",
                        "ok": true,
                        "crates": [
                            "kiln-core", "kiln-graph", "kiln-cache", "kiln-cli", "kiln-plugin-rust",
                            "kiln-plugin-go", "kiln-plugin-swift", "kiln-plugin-node", "kiln-plugin-python", "kiln-plugin-zig"
                        ],
                        "checks": { "arch": "ok", "dialogSize": "ok", "cursorAllow": "ok", "locales": 62 }
                    }))
                    .unwrap_or_default();
                    (ToolStatus::Completed, json!({ "code": code_lines.join("\n") }), json!({ "output": out }))
                }
                4 => (
                    ToolStatus::Error,
                    json!({ "code": "const manifest = JSON.parse(await Bun.file(\"ci/release-manifest.json\").text());\nreturn manifest.artifacts.map((a) => a.sha256);" }),
                    json!({
                        "error": true,
                        "output": "Error: ENOENT: no such file or directory, open 'ci/release-manifest.json'\n    at async <anonymous> (codemode.js:1:29)"
                    }),
                ),
                _ => (
                    ToolStatus::Running,
                    json!({ "code": "const check = await tools.shell({ command: \"./scripts/release.sh --verify-signatures\" });\nreturn { exitCode: check.exitCode, seconds: check.wallTimeSeconds };" }),
                    json!({}),
                ),
            };
            t.status = next_status;
            t.payload = ToolPayload::new(&t.name, input, metadata);
            true
        });
    }
}
