//! The daemon's own terminal identity must not leak into the PTYs it starts.
//! This is its own test binary because it changes the process environment.

// This binary uses only part of the shared fixture.
#[allow(dead_code)]
#[path = "support/terminal_fixture.rs"]
mod terminal_fixture;

use opencode_pty::service::TerminalService;
use terminal_fixture::{Command, Deadline, Fixture};

#[test]
fn inherited_terminal_identity_is_not_passed_to_pty() {
    // SAFETY: this binary's only other test is the fixture child, run in a separate process.
    unsafe {
        std::env::set_var("TERM_PROGRAM", "WarpTerminal");
        std::env::set_var("TERM_PROGRAM_VERSION", "v0.test");
        std::env::set_var("WARP_IS_LOCAL_SHELL_SESSION", "1");
        std::env::set_var("LC_TERMINAL", "iTerm2");
        std::env::set_var("KITTY_WINDOW_ID", "1");
        std::env::set_var("VTE_VERSION", "8401");
        std::env::set_var("VSCODE_INJECTION", "1");
        std::env::set_var("VSCODE_GIT_IPC_HANDLE", "/tmp/vscode-git.sock");
    }
    let _deadline = Deadline::new();
    let fixture = Fixture::new();
    let service = TerminalService::default();
    let info = service.create_pty(fixture.request()).unwrap();
    let mut child = fixture.connect();
    let context = child.command(Command::Context);
    assert_eq!(context["term_program"], serde_json::Value::Null);
    assert_eq!(context["term_program_version"], serde_json::Value::Null);
    assert_eq!(context["warp"], false);
    assert_eq!(context["lc_terminal"], serde_json::Value::Null);
    assert_eq!(context["kitty_window_id"], serde_json::Value::Null);
    assert_eq!(context["vte_version"], serde_json::Value::Null);
    assert_eq!(context["vscode_injection"], serde_json::Value::Null);
    // VS Code's git askpass needs this, so it must still be inherited.
    assert_eq!(context["vscode_git_ipc_handle"], "/tmp/vscode-git.sock");
    assert_eq!(context["term"], "xterm-256color");
    service.terminate(info.id).unwrap();
}
