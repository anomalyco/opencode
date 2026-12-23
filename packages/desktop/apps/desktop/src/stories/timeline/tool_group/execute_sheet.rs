use super::{App, Message, Part, ToolPayload, ToolStatus, tour};

pub(super) fn execute_sheet_variant(s: &mut App, variant: usize) {
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    let open = format!("execute-details:{sid}:call_execute_tour");
    let code = format!("execute-details-code:{sid}:call_execute_tour");
    let calls = format!("execute-details-calls:{sid}:call_execute_tour");
    let call_1 = format!("execute-details-call:{sid}:call_execute_tour:1");
    let folds: &[&str] = match variant {
        7 => &[&code],
        9 => &[&calls, &call_1],
        _ => &[],
    };
    tour(s, Some("c-call_shell_tour"), &[&[open.as_str()], folds].concat());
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
                6 => {
                    let code = [
                        "const bloodThread={channel_id:'C0BE69AHCQP',message_ts:'1796855762.538819'},bloodOrigin={channel_id:'C0BE69AHCQP',message_ts:'1796851234.000100'},since=Date.now()-6*3600e3",
                        "const [wa,sl,cp,me]=await Promise.allSettled([tools.console_watch.watches(),tools.anomaly_slack.get_thread({...bloodThread,limit:40}),tools.shell({command:'git log --oneline -8 -- packages/desktop',workdir:'/workspace/kiln'}),tools.read({path:'/workspace/notes/mind-meld.md'})])",
                        "return [wa,JSON.stringify(sl).slice(-6000),cp,me.value?.slice(0,1700),new Date(1796855762538).toISOString()]",
                    ]
                    .join("\n");
                    let slack_tail = "ted field to public `struct CanonArm`: `9,281 ms` (2.42 GiB peak; `5,519 ms` with the warm cache). Rows stay cold at `< 32` ready or `0` finished, and never spawns cross-phase `Waiting` providers, so the gate is the compile, not the kiln.\",\"ts\":\"1796855901.004200\"}],\"has_more\":false}";
                    let shell_out = " data-component=\"content\" id=\"content\" tabindex=\"-1\"> Compacting 12 of 14 crates\\nb58bfdc5f7 chore(desktop): bump rune pin to 116a53ace931 (#70777)\\n2f1c0a9e11 fix(desktop): keep sticky gutter opaque under copy backdrop (#70761)\\n9ad44c0b32 feat(desktop): execute sheet oversized preview (#70702)";
                    let notes = "# Blood #core mind meld — Dec 12, 2026\n\n- Thread https://anoma-ly.slack.com/archives/C0BE69AHCQP/p1796855762538819\n- Goal: decide whether `CanonArm` goes public before the kiln cache lands.\n- Open question from Kit: who owns the cross-phase `Waiting` provider?";
                    let out = serde_json::to_string(&json!([
                        { "status": "fulfilled", "value": { "watches": [] } },
                        slack_tail,
                        { "status": "fulfilled", "value": shell_out },
                        notes,
                        "2026-12-14T09:07:18.390Z"
                    ]))
                    .unwrap_or_default();
                    let calls = json!([
                        { "tool": "console_watch.watches", "status": "completed", "input": {} },
                        { "tool": "anomaly_slack.get_thread", "status": "completed", "input": { "channel_id": "C0BE69AHCQP", "message_ts": "1796855762.538819", "limit": 40 } },
                        { "tool": "shell", "status": "completed", "input": { "command": "git log --oneline -8 -- packages/desktop", "workdir": "/workspace/kiln" } },
                        { "tool": "read", "status": "completed", "input": { "path": "/workspace/notes/mind-meld.md" } }
                    ]);
                    (ToolStatus::Completed, json!({ "code": code }), json!({ "output": out, "toolCalls": calls }))
                }
                7 => {
                    let out = "running 126 tests\ntest cache::tests::evicts_oldest ... ok\ntest graph::tests::cycles_are_errors ... ok\ntest kiln::tests::warm_cache_hits ... FAILED\n\nfailures:\n\n---- kiln::tests::warm_cache_hits stdout ----\nthread 'kiln::tests::warm_cache_hits' panicked at crates/kiln/src/cache.rs:212:9:\nassertion `left == right` failed\n  left: 5519\n right: 9281\n\ntest result: FAILED. 125 passed; 1 failed; 0 ignored";
                    let calls = json!([{ "tool": "shell", "status": "completed", "input": { "command": "kiln test --all", "workdir": "/workspace/kiln" } }]);
                    (
                        ToolStatus::Completed,
                        json!({ "code": "const r = await tools.shell({ command: \"kiln test --all\", workdir: \"/workspace/kiln\" });\nreturn r.output;" }),
                        json!({ "output": out, "toolCalls": calls }),
                    )
                }
                8 => {
                    let calls = json!([{ "tool": "read", "status": "completed", "input": { "path": "/workspace/kiln/Cargo.toml" } }]);
                    (
                        ToolStatus::Completed,
                        json!({ "code": "const toml = await tools.read({ path: \"/workspace/kiln/Cargo.toml\" });\nconsole.log(\"members:\", toml.content.match(/^members = \\[([^\\]]*)\\]/m)?.[1].trim());\nconsole.log(\"edition:\", toml.content.match(/^edition = \"(\\d+)\"/m)?.[1]);" }),
                        json!({ "output": "Logs:\nmembers: \"crates/*\", \"apps/*\"\nedition: 2024", "toolCalls": calls }),
                    )
                }
                9 => {
                    let calls = json!([
                        { "tool": "read", "status": "completed", "input": { "path": "/workspace/kiln/Cargo.toml" } },
                        { "tool": "shell", "status": "error", "input": { "command": "cargo publish --dry-run -p kiln-cache", "workdir": "/workspace/kiln" } }
                    ]);
                    (
                        ToolStatus::Error,
                        json!({ "code": "const toml = await tools.read({ path: \"/workspace/kiln/Cargo.toml\" });\nconst r = await tools.shell({ command: \"cargo publish --dry-run -p kiln-cache\", workdir: \"/workspace/kiln\" });\nreturn r.output;" }),
                        json!({ "error": true, "output": "Error: shell: command exited with code 101\n    error: failed to verify package tarball\n    at async <anonymous> (codemode.js:2:11)", "toolCalls": calls }),
                    )
                }
                10 => {
                    let files = (0..400)
                        .map(|n| json!({ "path": format!("crates/kiln/src/phase_{n:03}.rs"), "head": format!("//! Phase {n}: the kiln's stage {n} of the compile, run once the previous stage's rows are warm.\nuse crate::cache::CanonArm;\n\npub fn run(arm: &CanonArm) -> usize {{ arm.rows({n}) }}") }))
                        .collect::<Vec<_>>();
                    let calls = json!([{ "tool": "shell", "status": "completed", "input": { "command": "ls crates/kiln/src", "workdir": "/workspace/kiln" } }]);
                    (
                        ToolStatus::Completed,
                        json!({ "code": "const ls = await tools.shell({ command: \"ls crates/kiln/src\", workdir: \"/workspace/kiln\" });\nreturn Promise.all(ls.output.trim().split(\"\\n\").map(async (f) => ({ path: `crates/kiln/src/${f}`, head: (await Bun.file(`/workspace/kiln/crates/kiln/src/${f}`).text()).split(\"\\n\").slice(0, 4).join(\"\\n\") })));" }),
                        json!({ "output": serde_json::to_string(&files).unwrap_or_default(), "toolCalls": calls }),
                    )
                }
                11 => {
                    let log = (0..300)
                        .map(|n| format!("[{:02}:{:02}:{:02}.{:03}] kiln::phase_{n:03} warm rows={} cold={} — recompiled crates/kiln/src/phase_{n:03}.rs because the previous stage's CanonArm rows changed shape (peak {:.2} GiB)", 9 + n / 3600, (n / 60) % 60, n % 60, (n * 7) % 1000, 32 + n * 3, n % 5, 1.2 + (n % 17) as f64 / 10.0))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let calls = json!([{ "tool": "shell", "status": "completed", "input": { "command": "kiln build --all --verbose", "workdir": "/workspace/kiln" } }]);
                    (
                        ToolStatus::Completed,
                        json!({ "code": "const r = await tools.shell({ command: \"kiln build --all --verbose\", workdir: \"/workspace/kiln\" });\nreturn r.output;" }),
                        json!({ "output": log, "toolCalls": calls }),
                    )
                }
                12 => {
                    // PowerShell on Windows ends its lines with CRLF; a script returning that
                    // output inside an object leaves the `\r` in the JSON string.
                    let res = "OC pid=12528 hwnd=0xDB0786 FG_start=hwnd=0x104AC pid=10696(Slack) cls='Chrome_WidgetWin_1' title='releases (Channel) - Kiln - Slack'\r\nNotepad hwnd=0x1EE0824\r\n\r\nFG_after_switch np=hwnd=0x104AC pid=10696(Slack) cls='Chrome_WidgetWin_1' title='media (Channel) - Kiln - Slack' OC_iconic=False\r\n\r\nNotifier.Setting = Enabled\r\nShown!\r\nNOT FOUND\r\nclick_toast exit=1 at 5615ms";
                    let calls = json!([
                        { "tool": "shell", "status": "completed", "input": { "command": "$ErrorActionPreference = \"Stop\"; .\\toast-repro.ps1", "workdir": "C:\\work\\kiln" } },
                        { "tool": "shell", "status": "completed", "input": { "command": "git show origin/dev:scripts/toast.ps1", "workdir": "C:\\work\\kiln" } }
                    ]);
                    (
                        ToolStatus::Completed,
                        json!({ "code": "const r = await tools.shell({ command: \"$ErrorActionPreference = 'Stop'; .\\\\toast-repro.ps1\", workdir: \"C:\\\\work\\\\kiln\" });\nreturn { res: r.output };" }),
                        json!({ "output": serde_json::to_string(&json!({ "res": res })).unwrap_or_default(), "toolCalls": calls }),
                    )
                }
                _ => (                    ToolStatus::Running,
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
