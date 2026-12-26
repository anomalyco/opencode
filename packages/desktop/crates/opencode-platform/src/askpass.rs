//! The app's executable as `SSH_ASKPASS` for the SSH plugin, as Desktop's CLI is: `ssh` runs it
//! with the prompt as its argument and `OPENCODE_SSH_ASKPASS_PORT` and `_TOKEN` set; it hands the
//! prompt to the plugin over that loopback port, prints the answer the user gave in the app's
//! dialog, and exits, without opening a window.

#[cfg(not(target_arch = "wasm32"))]
use std::io::{BufRead, BufReader, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::net::TcpStream;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

/// Answers `ssh`'s prompt and exits, when this run is an askpass one.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_if_asked() {
    let Some(port) = std::env::var_os("OPENCODE_SSH_ASKPASS_PORT") else { return };
    let token = std::env::var_os("OPENCODE_SSH_ASKPASS_TOKEN").unwrap_or_default();
    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    // OpenSSH sets `SSH_ASKPASS_PROMPT=confirm` for a yes/no question, as a host's key is.
    let confirm = std::env::var_os("SSH_ASKPASS_PROMPT").is_some_and(|p| p == "confirm") || text.contains("(yes/no");
    let answer = ask(&port.to_string_lossy(), &token.to_string_lossy(), &text, confirm);
    match answer {
        Some(value) => {
            let mut stdout = std::io::stdout();
            Write::write_fmt(&mut stdout, format_args!("{value}\n")).ok();
            Write::flush(&mut stdout).ok();
            std::process::exit(0);
        }
        None => std::process::exit(1),
    }
}

/// No-op on `wasm32`, where the app is never launched as an `SSH_ASKPASS` subprocess.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn run_if_asked() {}

#[cfg(not(target_arch = "wasm32"))]
fn ask(port: &str, token: &str, text: &str, confirm: bool) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().ok()?)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(300))).ok()?;
    let request = serde_json::json!({ "token": token, "text": text, "confirm": confirm });
    stream.write_all(format!("{request}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    v["value"].as_str().map(str::to_owned)
}
