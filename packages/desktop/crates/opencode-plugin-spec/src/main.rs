//! `cargo run -p opencode-plugin-spec -- --write` regenerates every artifact from contract.json;
//! `-- --check` exits 1 when any of them has drifted from it.

#![forbid(unsafe_code)]

mod codegen;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode != "--write" && mode != "--check" {
        eprintln!("usage: opencode-plugin-spec --write | --check");
        return ExitCode::from(2);
    }
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = crate_dir.join("../..");
    let contract = match std::fs::read_to_string(crate_dir.join("contract.json"))
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str::<codegen::model::Contract>(&text).map_err(|e| format!("contract.json: {e}")))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let include_plugin_pkg = root.join("../plugin/package.json").is_file();
    let files = match codegen::render(&contract, include_plugin_pkg) {
        Ok(files) => files,
        Err(errors) => {
            for e in errors {
                eprintln!("contract.json: {e}");
            }
            return ExitCode::FAILURE;
        }
    };
    let expected: std::collections::HashSet<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
    let stale = stale_generated(&root, "crates/opencode-plugin-runtime/src/generated", &expected);
    let drifted: Vec<&str> = files
        .iter()
        .filter(|(path, content)| std::fs::read_to_string(root.join(path)).map(|old| old.replace("\r\n", "\n")).ok().as_deref() != Some(content.as_str()))
        .map(|(path, _)| path.as_str())
        .collect();
    if mode == "--check" {
        if drifted.is_empty() && stale.is_empty() {
            println!("{} generated files match contract.json {}", files.len(), contract.contract);
            return ExitCode::SUCCESS;
        }
        for path in drifted {
            eprintln!("drifted: {path}");
        }
        for path in stale {
            eprintln!("stale: {path}");
        }
        eprintln!("run `cargo run -p opencode-plugin-spec -- --write`");
        return ExitCode::FAILURE;
    }
    for path in stale {
        if let Err(e) = std::fs::remove_file(root.join(&path)) {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
        println!("removed {path}");
    }
    for (path, content) in files.iter().filter(|(path, _)| drifted.contains(&path.as_str())) {
        let target: PathBuf = root.join(path);
        if let Some(dir) = target.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
        if let Err(e) = std::fs::write(&target, content) {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
        println!("wrote {path}");
    }
    println!("{} generated files match contract.json {}", files.len(), contract.contract);
    ExitCode::SUCCESS
}

fn stale_generated(root: &Path, rel_dir: &str, expected: &std::collections::HashSet<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![rel_dir.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&dir)) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let rel = format!("{dir}/{name}");
            let path = entry.path();
            if path.is_dir() {
                stack.push(rel);
            } else if name.ends_with(".rs") && !expected.contains(rel.as_str()) {
                out.push(rel);
            }
        }
    }
    out.sort_unstable();
    out
}
