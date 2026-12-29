#![cfg(script)]
//! Tests for `opencode-native plugin types` and `opencode-native plugin check` on script plugins.

use std::path::{Path, PathBuf};
use std::process::Command;

fn cli_rs_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

fn hello_example() -> PathBuf {
    cli_rs_root().join("crates").join("plugin").join("examples").join("script").join("hello")
}

/// The client with the repository's `node_modules/.bin` first on `PATH`, so it finds `tsc` there as on a user's machine.
fn cli() -> Command {
    let root = cli_rs_root();
    let bins =
        [root.as_path(), root.parent().unwrap().parent().unwrap()].map(|base| base.join("node_modules").join(".bin"));
    let client = Path::new(env!("CARGO_BIN_EXE_opencode-native"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Without the build directories cargo adds: on Windows they make `PATH` longer than `cmd.exe` reads, and `tsc.cmd`
    // then finds no `node`.
    let dirs = std::env::split_paths(&path).filter(|dir| !dir.starts_with(client.parent().unwrap()));
    let mut command = Command::new(client);
    command.env_remove("OPENCODE_TSC").env("PATH", std::env::join_paths(bins.into_iter().chain(dirs)).unwrap());
    command
}

fn run_cli(args: &[&str]) -> std::process::Output {
    cli().args(args).output().unwrap()
}

#[test]
fn plugin_types_prints_writes_and_rejects_missing_dir() {
    let output = run_cli(&["plugin", "types"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout, opencode_plugin::SCRIPT_TYPES);

    let dir = opencode_util::temp::tempdir().unwrap();
    let output = run_cli(&["plugin", "types", dir.path().to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("opencode-plugin.d.ts")).unwrap(),
        opencode_plugin::SCRIPT_TYPES
    );
    assert_eq!(std::fs::read_to_string(dir.path().join("psychoscript.d.ts")).unwrap(), opencode_plugin::SCRIPT_GLOBALS);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("opencode-plugin.d.ts") && stdout.contains("psychoscript.d.ts"), "{stdout}");

    let missing = dir.path().join("does-not-exist");
    let output = run_cli(&["plugin", "types", missing.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not a directory"));
}

#[test]
fn plugin_check_passes_on_hello_example() {
    let hello = hello_example();
    let output = run_cli(&["plugin", "check", hello.to_str().unwrap()]);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ok: example.script-hello (1 file(s))"), "{stdout}");
}

#[test]
fn plugin_check_reports_errors_with_relative_paths() {
    let dir = opencode_util::temp::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("plugin.toml"), "id = \"test.paths\"\ncontract = \"2.0\"\n").unwrap();
    std::fs::write(
        dir.path().join("sub").join("helper.js"),
        "/** @type {number} */\nexport const bad = \"not a number\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("init.js"),
        "import { client, define } from \"opencode:plugin\"\n\
         import { bad } from \"./sub/helper.js\"\n\
         export default define((setup) => {\n\
           setup.command({ name: \"bad.run\" }, async () => {\n\
             void bad; void new Intl.NumberFormat(\"en-US\")\n\
             await client.session.inbox.list({ sesionID: \"abc\" })\n\
           })\n\
         })\n",
    )
    .unwrap();

    // Run from an unrelated directory so `tsc` would otherwise print `../../../../tmp/.../init.js`.
    let caller = opencode_util::temp::tempdir().unwrap();
    let output =
        cli().current_dir(caller.path()).args(["plugin", "check", dir.path().to_str().unwrap()]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in ["sub/helper.js(2,14): error TS2322", "init.js(6,35): error TS2561", "'Intl'", "sesionID"] {
        assert!(stderr.contains(expected), "missing {expected} in:\n{stderr}");
    }
    assert!(!stderr.contains("../"), "unexpected relative traversal in diagnostic:\n{stderr}");
    let dir_str = dir.path().to_string_lossy();
    assert!(!stderr.contains(&*dir_str), "unexpected absolute plugin temp dir in diagnostic:\n{stderr}");
}

#[test]
fn plugin_check_reports_manifest_and_entry_errors() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();
    for (manifest, expected) in [
        ("id = \"test.noentry\"\ncontract = \"2.0\"\n", "the plugin has no init.js"),
        ("contract = \"2.0\"\n", "plugin.toml names no id"),
        ("id = \"test.dts\"\ncontract = \"2.0\"\nentry = \"types.d.ts\"\n", "declaration file"),
    ] {
        std::fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
        let output = run_cli(&["plugin", "check", target]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "missing {expected:?} in:\n{stderr}");
    }
}

#[test]
fn plugin_check_checks_a_typescript_plugin() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("plugin.toml"), "id = \"test.ts\"\ncontract = \"2.0\"\n").unwrap();
    std::fs::write(
        dir.path().join("init.ts"),
        "import { define } from \"opencode:plugin\"\n\
         import { x } from \"./lib/x.ts\"\n\
         export default define((setup) => {\n\
           setup.command({ name: \"ts.hi\" }, (host) => {\n\
             host.toast({ variant: \"info\", message: String(x) })\n\
           })\n\
         })\n",
    )
    .unwrap();
    let x = dir.path().join("lib").join("x.ts");
    std::fs::write(&x, "export const x: number = 1\n").unwrap();
    let output = run_cli(&["plugin", "check", target]);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("ok: test.ts (2 file(s))"));

    // A type error is tsc's; an enum is the loader's refusal, before tsc runs.
    for (code, expected) in [
        ("export const x: number = \"one\"\n", "lib/x.ts(1,14): error TS2322"),
        ("enum E { A }\nexport const x = E.A\n", "lib/x.ts:1:1: SyntaxError: TypeScript enums are not supported"),
    ] {
        std::fs::write(&x, code).unwrap();
        let output = run_cli(&["plugin", "check", target]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "missing {expected:?} in:\n{stderr}");
    }
}

#[test]
fn plugin_check_accepts_init_js_and_custom_entry() {
    let dir = opencode_util::temp::tempdir().unwrap();
    std::fs::write(dir.path().join("plugin.toml"), "id = \"test.js\"\ncontract = \"2.0\"\n").unwrap();
    std::fs::write(
        dir.path().join("init.js"),
        "import { define } from \"opencode:plugin\"\n\
         export default define((setup) => {\n\
           setup.command({ name: \"js.hi\" }, (host) => {\n\
             host.toast({ variant: \"info\", message: \"hi\" })\n\
           })\n\
         })\n",
    )
    .unwrap();
    let output = run_cli(&["plugin", "check", dir.path().to_str().unwrap()]);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("ok: test.js"));

    // Custom entry with a relative module import and `.d.ts` stubs written beside it.
    let custom = opencode_util::temp::tempdir().unwrap();
    std::fs::write(
        custom.path().join("plugin.toml"),
        "id = \"test.custom\"\ncontract = \"2.0\"\nentry = \"main.js\"\n",
    )
    .unwrap();
    std::fs::write(custom.path().join("helper.js"), "export const greeting = \"hi\"\n").unwrap();
    std::fs::write(
        custom.path().join("main.js"),
        "import { define } from \"opencode:plugin\"\n\
         import { greeting } from \"./helper.js\"\n\
         export default define((setup) => {\n\
           setup.command({ name: \"custom.hi\" }, (host) => {\n\
             host.toast({ variant: \"info\", message: greeting })\n\
           })\n\
         })\n",
    )
    .unwrap();
    let target = custom.path().to_str().unwrap();
    assert!(run_cli(&["plugin", "types", target]).status.success());
    let output = run_cli(&["plugin", "check", target]);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("ok: test.custom (2 file(s))"));
}

#[test]
fn plugin_check_reports_missing_tsc() {
    let hello = hello_example();
    let missing_tsc = if cfg!(windows) { r"C:\nonexistent\tsc" } else { "/nonexistent/tsc" };
    let output = Command::new(env!("CARGO_BIN_EXE_opencode-native"))
        .args(["plugin", "check", hello.to_str().unwrap()])
        .env("OPENCODE_TSC", missing_tsc)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("install TypeScript"), "{stderr}");
}
