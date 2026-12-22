#![forbid(unsafe_code)]

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    emit_shim_parts();
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    if let Ok(cef_dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") {
        println!("cargo::rustc-env=OPENCODE_CEF_DIR={cef_dir}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        // Both the engine and its renderer helper load the libcef shipped beside them.
        println!("cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // `mt.exe` refuses a `\\?\` prefix when Cargo canonicalizes the workspace path.
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let manifest = std::path::Path::new(dir.trim_start_matches(r"\\?\")).join("win").join("engine.exe.manifest");
        println!("cargo::rerun-if-changed={}", manifest.display());
        println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo::rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
        // Match Chromium's 8 MiB Windows stack reserve (`chrome.exe`) so V8 compiling large MV3
        // service workers (Bitwarden 3.5 MB, 1Password 3.0 MB) never overflows the default 1 MiB stack.
        println!("cargo::rustc-link-arg-bins=/STACK:8388608");

        // Windows sandboxed client DLL (`opencode-browser-engine.dll`, loaded by CEF's `bootstrap.exe`):
        // delay-load CEF and browser-only Win32 DLLs (`cmake/cef_variables.cmake` `CEF_DELAYLOAD_FLAGS`)
        // so sandboxed renderer/GPU/utility subprocesses never eagerly load forbidden libraries before
        // `TargetServices::LowerToken()`. `delayimp.lib` is already linked by `cef-dll-sys`.
        println!("cargo::rustc-link-arg-cdylib=/IGNORE:4199");
        for dll in [
            "libcef.dll",
            "advapi32.dll",
            "comctl32.dll",
            "crypt32.dll",
            "d3d11.dll",
            "dwmapi.dll",
            "dxgi.dll",
            "gdi32.dll",
            "hid.dll",
            "iphlpapi.dll",
            "ole32.dll",
            "oleaut32.dll",
            "powrprof.dll",
            "propsys.dll",
            "rpcrt4.dll",
            "secur32.dll",
            "setupapi.dll",
            "shell32.dll",
            "shlwapi.dll",
            "user32.dll",
            "userenv.dll",
            "winhttp.dll",
            "winmm.dll",
            "wintrust.dll",
            "ws2_32.dll",
        ] {
            println!("cargo::rustc-link-arg-cdylib=/DELAYLOAD:{dll}");
        }
    }
}

fn emit_shim_parts() {
    println!("cargo::rerun-if-changed=src/extensions/shim.js");
    let manifest_dir =
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| panic!("CARGO_MANIFEST_DIR is not set"));
    let out_dir = std::env::var_os("OUT_DIR").unwrap_or_else(|| panic!("OUT_DIR is not set"));
    let shim_path = Path::new(&manifest_dir).join("src").join("extensions").join("shim.js");
    let raw = std::fs::read_to_string(&shim_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", shim_path.display()));
    let minified = minify_js(&raw);
    let (part0, rest) = split_once_exact(&minified, "__IS_POPUP__");
    assert!(
        !part0.contains("__DECLARED_PERMS__"),
        "src/extensions/shim.js must place __IS_POPUP__ before __DECLARED_PERMS__"
    );
    let (part1, part2) = split_once_exact(rest, "__DECLARED_PERMS__");
    let generated = format!(
        "const SHIM_PART_0: &str = {part0:?};\nconst SHIM_PART_1: &str = {part1:?};\nconst SHIM_PART_2: &str = {part2:?};\n"
    );
    let out_path = Path::new(&out_dir).join("shim_parts.rs");
    if std::fs::read(&out_path).ok().as_deref() == Some(generated.as_bytes()) {
        return;
    }
    std::fs::write(&out_path, generated.as_bytes())
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", out_path.display()));
}

fn split_once_exact<'a>(src: &'a str, marker: &str) -> (&'a str, &'a str) {
    let Some((before, after)) = src.split_once(marker) else {
        panic!("src/extensions/shim.js is missing required placeholder {marker}");
    };
    assert!(!after.contains(marker), "src/extensions/shim.js contains duplicate placeholder {marker}");
    (before, after)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsMode {
    Code,
    Quote { delim: u8, escaped: bool },
    Template { escaped: bool },
    Regex { escaped: bool, in_class: bool },
}

/// Strips JS comments, blank lines, and leading/trailing horizontal line whitespace outside
/// string, template, and regex literals while keeping newlines (ASI) and template text intact.
fn minify_js(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut mode = JsMode::Code;
    let mut expr_braces: Vec<usize> = Vec::new();
    let mut paren_is_stmt: Vec<bool> = Vec::new();
    let mut at_line_start = true;
    let mut pending_sep = false;
    let mut regex_allowed = true;
    let mut after_dot = false;
    let mut last_kw_takes_paren = false;
    let mut i = 0;

    while i < bytes.len() {
        let c = bytes[i];
        match mode {
            JsMode::Quote { delim, escaped } => {
                out.push(c);
                i += 1;
                if escaped {
                    mode = JsMode::Quote { delim, escaped: false };
                } else if c == b'\\' {
                    mode = JsMode::Quote { delim, escaped: true };
                } else if c == delim {
                    mode = JsMode::Code;
                    regex_allowed = false;
                    after_dot = false;
                    last_kw_takes_paren = false;
                }
            }
            JsMode::Template { escaped } => {
                if !escaped && c == b'$' && bytes.get(i + 1).copied() == Some(b'{') {
                    out.extend_from_slice(b"${");
                    i += 2;
                    expr_braces.push(0);
                    mode = JsMode::Code;
                    at_line_start = false;
                    regex_allowed = true;
                    after_dot = false;
                    last_kw_takes_paren = false;
                    continue;
                }
                out.push(c);
                i += 1;
                if escaped {
                    mode = JsMode::Template { escaped: false };
                } else if c == b'\\' {
                    mode = JsMode::Template { escaped: true };
                } else if c == b'`' {
                    mode = JsMode::Code;
                    regex_allowed = false;
                    after_dot = false;
                    last_kw_takes_paren = false;
                }
            }
            JsMode::Regex { escaped, in_class } => {
                assert!(c != b'\n' && c != b'\r', "unterminated regex literal in src/extensions/shim.js");
                out.push(c);
                i += 1;
                if escaped {
                    mode = JsMode::Regex { escaped: false, in_class };
                } else if c == b'\\' {
                    mode = JsMode::Regex { escaped: true, in_class };
                } else if c == b'[' {
                    mode = JsMode::Regex { escaped: false, in_class: true };
                } else if c == b']' && in_class {
                    mode = JsMode::Regex { escaped: false, in_class: false };
                } else if c == b'/' && !in_class {
                    mode = JsMode::Code;
                    regex_allowed = false;
                    after_dot = false;
                    last_kw_takes_paren = false;
                }
            }
            JsMode::Code => {
                if c == b' ' || c == b'\t' {
                    pending_sep = false;
                    if !at_line_start {
                        out.push(c);
                    }
                    i += 1;
                    continue;
                }
                if c == b'\r' && bytes.get(i + 1).copied() == Some(b'\n') {
                    i += 1;
                    continue;
                }
                if c == b'\n' || c == b'\r' {
                    pending_sep = false;
                    if !at_line_start {
                        trim_line_tail(&mut out);
                        out.push(b'\n');
                        at_line_start = true;
                    }
                    i += 1;
                    continue;
                }
                if c == b'/' && bytes.get(i + 1).copied() == Some(b'/') {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                        i += 1;
                    }
                    continue;
                }
                if c == b'/' && bytes.get(i + 1).copied() == Some(b'*') {
                    i += 2;
                    let mut saw_newline = false;
                    let mut closed = false;
                    while i + 1 < bytes.len() {
                        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            i += 2;
                            closed = true;
                            break;
                        }
                        if bytes[i] == b'\n' || bytes[i] == b'\r' {
                            saw_newline = true;
                        }
                        i += 1;
                    }
                    assert!(closed, "unterminated block comment in src/extensions/shim.js");
                    if saw_newline {
                        pending_sep = false;
                        if !at_line_start {
                            trim_line_tail(&mut out);
                            out.push(b'\n');
                            at_line_start = true;
                        }
                    } else if !at_line_start {
                        pending_sep = true;
                    }
                    continue;
                }
                if pending_sep {
                    pending_sep = false;
                    if out.last().copied().is_some_and(|prev| needs_comment_space(prev, c)) {
                        out.push(b' ');
                    }
                }
                if c == b'\'' || c == b'"' {
                    out.push(c);
                    i += 1;
                    at_line_start = false;
                    mode = JsMode::Quote { delim: c, escaped: false };
                    continue;
                }
                if c == b'`' {
                    out.push(c);
                    i += 1;
                    at_line_start = false;
                    mode = JsMode::Template { escaped: false };
                    continue;
                }
                if c == b'/' && regex_allowed {
                    out.push(b'/');
                    i += 1;
                    at_line_start = false;
                    mode = JsMode::Regex { escaped: false, in_class: false };
                    continue;
                }
                if is_js_ident(c) {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && is_js_ident(bytes[i]) {
                        i += 1;
                    }
                    let word = &bytes[start..i];
                    out.extend_from_slice(word);
                    at_line_start = false;
                    regex_allowed = !after_dot && is_regex_keyword(word);
                    last_kw_takes_paren = !after_dot
                        && (matches!(word, b"if" | b"while" | b"for" | b"with")
                            || (last_kw_takes_paren && word == b"await"));
                    after_dot = false;
                    continue;
                }
                if (c == b'+' || c == b'-') && bytes.get(i + 1).copied() == Some(c) {
                    out.push(c);
                    out.push(c);
                    i += 2;
                    at_line_start = false;
                    after_dot = false;
                    last_kw_takes_paren = false;
                    continue;
                }
                out.push(c);
                i += 1;
                at_line_start = false;
                after_dot = c == b'.' || c == b'#';
                let prev_kw_paren = last_kw_takes_paren;
                last_kw_takes_paren = false;
                match c {
                    b'(' => {
                        paren_is_stmt.push(prev_kw_paren);
                        regex_allowed = true;
                    }
                    b')' => regex_allowed = paren_is_stmt.pop().unwrap_or(false),
                    b'{' => {
                        if let Some(depth) = expr_braces.last_mut() {
                            *depth += 1;
                        }
                        regex_allowed = true;
                    }
                    b'}' => {
                        if expr_braces.last().copied() == Some(0) {
                            expr_braces.pop();
                            mode = JsMode::Template { escaped: false };
                        } else {
                            if let Some(depth) = expr_braces.last_mut() {
                                *depth -= 1;
                            }
                            regex_allowed = true;
                        }
                    }
                    b']' | b'.' => regex_allowed = false,
                    _ => regex_allowed = true,
                }
            }
        }
    }

    assert!(mode == JsMode::Code && expr_braces.is_empty(), "unterminated JS literal in src/extensions/shim.js");
    trim_line_tail(&mut out);
    String::from_utf8(out).unwrap_or_else(|err| panic!("minified shim.js is not valid UTF-8: {err}"))
}

fn trim_line_tail(out: &mut Vec<u8>) {
    while matches!(out.last().copied(), Some(b' ' | b'\t')) {
        out.pop();
    }
}

fn is_js_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || !b.is_ascii()
}

fn needs_comment_space(prev: u8, next: u8) -> bool {
    (is_js_ident(prev) && is_js_ident(next))
        || (prev == b'+' && next == b'+')
        || (prev == b'-' && next == b'-')
        || (prev == b'/' && (next == b'/' || next == b'*'))
        || (prev.is_ascii_digit() && next == b'.')
}

fn is_regex_keyword(word: &[u8]) -> bool {
    matches!(
        word,
        b"return"
            | b"case"
            | b"throw"
            | b"delete"
            | b"void"
            | b"typeof"
            | b"yield"
            | b"await"
            | b"in"
            | b"instanceof"
            | b"of"
            | b"new"
            | b"else"
            | b"do"
            | b"export"
            | b"default"
    )
}
