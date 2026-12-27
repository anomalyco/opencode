//! A client draws its screen from the checkpoint and the output after it. It
//! must then show what the terminal itself holds.
#![cfg(unix)]

use std::time::{Duration, Instant};

use opencode_pty::protocol::AttachmentRole;
use opencode_pty::service::{CreatePty, TerminalService};

fn start(service: &TerminalService, script: &str) -> u64 {
    let terminal = service.create_pty(CreatePty {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), format!("stty raw -echo; {script}; exec cat")],
        cwd: std::env::temp_dir(),
        title: "test".into(),
        group_id: "test".into(),
        env: [("PATH".into(), std::env::var("PATH").unwrap())].into(),
        cols: 20,
        rows: 6,
    });
    terminal.unwrap().id
}

/// The terminal's rows, once one of them has `text`.
fn rows_with(service: &TerminalService, id: u64, text: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = service.read_rows(id, None).unwrap().lines;
        if rows.iter().any(|row| row.contains(text)) {
            return rows;
        }
        assert!(Instant::now() < deadline, "{text:?} never showed: {rows:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn a_client_shows_what_the_terminal_holds(first: &str, shown: &str, then: &str) {
    let service = TerminalService::default();
    let id = start(&service, &format!("printf '{first}'"));
    rows_with(&service, id, shown);
    let _screen = service
        .attach(id, 0, "screen".into(), AttachmentRole::Controller, true)
        .unwrap();

    // The client: the checkpoint, then what the program writes after it.
    let mut client = service.snapshot(id).unwrap().checkpoint.to_vec();
    client.extend(then.as_bytes());
    let file =
        std::env::temp_dir().join(format!("client-{}-{id}-{}", std::process::id(), then.len()));
    std::fs::write(&file, client).unwrap();
    let copy = start(&service, &format!("cat '{}'", file.display()));

    service
        .write_for(id, Some("screen".into()), then.as_bytes().to_vec())
        .unwrap();
    let terminal = rows_with(&service, id, "fter");
    let client = rows_with(&service, copy, "fter");
    std::fs::remove_file(&file).unwrap();
    assert_eq!(client, terminal);
}

#[test]
fn output_after_a_full_line_starts_on_the_next_one() {
    a_client_shows_what_the_terminal_holds("12345678901234567890", "12345678901234567890", "after");
}
