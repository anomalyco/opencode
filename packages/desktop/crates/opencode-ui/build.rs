//! Strips insignificant whitespace from `apps/desktop/assets/theme.json` at build time so the
//! embedded default theme string carries only compact JSON without adding build dependencies.

#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

const THEME_SRC: &str = "../../apps/desktop/assets/theme.json";

enum State {
    Outside,
    InString,
    Escaped,
}

fn strip_json_whitespace(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut state = State::Outside;
    for &b in input {
        match state {
            State::Outside => match b {
                b' ' | b'\t' | b'\r' | b'\n' => {}
                b'"' => {
                    state = State::InString;
                    out.push(b);
                }
                _ => out.push(b),
            },
            State::InString => {
                state = match b {
                    b'\\' => State::Escaped,
                    b'"' => State::Outside,
                    _ => State::InString,
                };
                out.push(b);
            }
            State::Escaped => {
                state = State::InString;
                out.push(b);
            }
        }
    }
    out
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={THEME_SRC}");
    println!("cargo:rerun-if-changed=build.rs");
    let raw = fs::read(THEME_SRC)?;
    let minified = strip_json_whitespace(&raw);
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    fs::write(out_dir.join("theme.min.json"), minified)?;
    Ok(())
}
