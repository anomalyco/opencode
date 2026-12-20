//! Native `RUSTC_WRAPPER` for Windows release builds (`apps/desktop/scripts/release.ps1`).
//!
//! Passes `-Zshare-generics=yes` on Cargo's non-fat-LTO, non-incremental compile units so
//! downstream crates reuse upstream monomorphizations instead of emitting duplicate copies,
//! matching the share-generics gate in `apps/desktop/scripts/rustc-compact-unwind.sh`.
//!
//! Implemented as a tiny zero-dependency binary (invoked via `std::process::Command` /
//! `CreateProcessW`) rather than a `.cmd` batch wrapper so Windows' 8,191-character `cmd.exe`
//! limit does not truncate long `rustc` invocations and non-UTF-8 `OsString` paths (as well as
//! `@response` files) forward without loss.
//!
//! `RUSTC_BOOTSTRAP=1` is never set globally; it is attached strictly to the child `rustc`
//! process when `-Zshare-generics=yes` is injected, never for build-script compiler probes or
//! `--print` / `--version` queries.
//!
//! Opt-out: `OPENCODE_RUNE_SHARE_GENERICS=0`. Also passes through when
//! `RUSTC_WORKSPACE_WRAPPER` or `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` is non-empty.

#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::process::{self, Command};

#[derive(Clone, Copy)]
enum Pending {
    None,
    Codegen,
    Unstable,
    CrateType,
    SkipNext,
}

#[derive(Default)]
struct ScanState {
    has_metadata: bool,
    fat_lto: bool,
    has_share_generics: bool,
    has_incremental: bool,
    is_proc_macro: bool,
    is_probe: bool,
    unreadable_argfile: bool,
    end_of_options: bool,
}

impl ScanState {
    fn should_inject(&self) -> bool {
        self.has_metadata
            && !self.fat_lto
            && !self.has_share_generics
            && !self.has_incremental
            && !self.is_proc_macro
            && !self.is_probe
            && !self.unreadable_argfile
    }
}

fn inspect_codegen(val: &str, state: &mut ScanState) {
    if val.starts_with("metadata=") {
        state.has_metadata = true;
    } else if matches!(val, "lto" | "lto=fat" | "lto=yes" | "lto=y" | "lto=true" | "lto=on") {
        state.fat_lto = true;
    } else if val.starts_with("lto=") {
        state.fat_lto = false;
    } else if val.starts_with("incremental=") {
        state.has_incremental = true;
    }
}

fn inspect_unstable(val: &str, state: &mut ScanState) {
    if val == "share-generics" || val.starts_with("share-generics=") {
        state.has_share_generics = true;
    }
}

fn inspect_crate_type(val: &str, state: &mut ScanState) {
    if val.split(',').any(|kind| kind == "proc-macro") {
        state.is_proc_macro = true;
    }
}

fn takes_separate_value(arg: &str) -> bool {
    matches!(
        arg,
        "--target"
            | "--out-dir"
            | "-o"
            | "-L"
            | "-l"
            | "--extern"
            | "--crate-name"
            | "--cfg"
            | "--check-cfg"
            | "--emit"
            | "--remap-path-prefix"
            | "--sysroot"
            | "--cap-lints"
            | "--edition"
            | "--error-format"
            | "--json"
            | "--color"
            | "--explain"
            | "--force-warn"
            | "-A"
            | "-W"
            | "-D"
            | "-F"
            | "--allow"
            | "--warn"
            | "--deny"
            | "--forbid"
    )
}

fn inspect_argfile(path: &str, pending: &mut Pending, state: &mut ScanState) {
    let contents = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => {
            state.unreadable_argfile = true;
            return;
        }
    };
    let body = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    for line in body.lines() {
        inspect_str(line, false, pending, state);
    }
}

fn inspect_str(arg: &str, allow_argfile: bool, pending: &mut Pending, state: &mut ScanState) {
    if state.end_of_options {
        return;
    }
    // Expand top-level `@response` files before consuming pending option values so
    // forms such as `-C @flags` inspect the expanded argument (no nested `@`).
    if let Some(path) = arg.strip_prefix('@') {
        if allow_argfile && !path.is_empty() {
            inspect_argfile(path, pending, state);
            return;
        }
    }
    let prev = *pending;
    *pending = Pending::None;
    match prev {
        Pending::Codegen => {
            inspect_codegen(arg, state);
            return;
        }
        Pending::Unstable => {
            inspect_unstable(arg, state);
            return;
        }
        Pending::CrateType => {
            inspect_crate_type(arg, state);
            return;
        }
        Pending::SkipNext => return,
        Pending::None => {}
    }

    if arg == "--" {
        state.end_of_options = true;
    } else if arg == "-C" || arg == "--codegen" {
        *pending = Pending::Codegen;
    } else if let Some(val) = arg.strip_prefix("-C").or_else(|| arg.strip_prefix("--codegen=")) {
        inspect_codegen(val, state);
    } else if arg == "-Z" {
        *pending = Pending::Unstable;
    } else if let Some(val) = arg.strip_prefix("-Z") {
        inspect_unstable(val, state);
    } else if arg == "--crate-type" {
        *pending = Pending::CrateType;
    } else if let Some(val) = arg.strip_prefix("--crate-type=") {
        inspect_crate_type(val, state);
    } else if arg == "--print" {
        state.is_probe = true;
        *pending = Pending::SkipNext;
    } else if arg.starts_with("--print=") || matches!(arg, "--version" | "-V" | "-vV" | "-Vv") {
        state.is_probe = true;
    } else if takes_separate_value(arg) {
        *pending = Pending::SkipNext;
    }
}

fn inspect_args(args: &[OsString]) -> bool {
    let mut pending = Pending::None;
    let mut state = ScanState::default();
    for arg in args {
        match arg.to_str() {
            Some(text) => inspect_str(text, true, &mut pending, &mut state),
            None => {
                let bytes = arg.as_encoded_bytes();
                if !state.end_of_options && bytes.starts_with(b"@") && bytes.len() > 1 {
                    state.unreadable_argfile = true;
                }
                pending = Pending::None;
            }
        }
    }
    state.should_inject()
}

fn env_non_empty(name: &str) -> bool {
    match env::var_os(name) {
        Some(val) => !val.is_empty(),
        None => false,
    }
}

fn main() {
    let mut args_iter = env::args_os().skip(1);
    let Some(rustc) = args_iter.next() else {
        eprintln!("usage: rustc-share-generics <rustc> [args...]");
        process::exit(2);
    };
    let args: Vec<OsString> = args_iter.collect();
    let disabled = env::var_os("OPENCODE_RUNE_SHARE_GENERICS").as_deref() == Some(OsStr::new("0"))
        || env_non_empty("RUSTC_WORKSPACE_WRAPPER")
        || env_non_empty("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER");
    let should_inject = !disabled && inspect_args(&args);

    let mut cmd = Command::new(&rustc);
    if should_inject {
        cmd.arg("-Zshare-generics=yes");
        cmd.env("RUSTC_BOOTSTRAP", "1");
    }
    cmd.args(&args);

    match cmd.status() {
        Ok(status) => process::exit(status.code().unwrap_or(1)),
        Err(err) => {
            eprintln!(
                "rustc-share-generics: failed to spawn {}: {err}",
                rustc.to_string_lossy()
            );
            process::exit(1);
        }
    }
}
