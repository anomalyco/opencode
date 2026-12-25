//! A terminal whose program has ended signals no one when it is terminated,
//! although its process ID may belong to another program by then.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use opencode_pty::service::{CreatePty, TerminalService};

const LAST_PID: &str = "/proc/sys/kernel/ns_last_pid";

fn unshare() -> Command {
    let mut command = Command::new("unshare");
    command.args([
        "--user",
        "--map-root-user",
        "--pid",
        "--fork",
        "--mount-proc",
    ]);
    command
}

#[test]
fn a_finished_terminal_signals_no_one_who_has_its_programs_old_id() {
    let can = unshare()
        .args(["sh", "-c", "echo 100 > /proc/sys/kernel/ns_last_pid"])
        .stderr(Stdio::null())
        .status();
    if !can.is_ok_and(|status| status.success()) {
        eprintln!("skipped: no process namespace of one's own here");
        return;
    }
    let status = unshare()
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "in_its_own_namespace",
            "--ignored",
            "--nocapture",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

fn program_with(pid: u32) -> Child {
    for _ in 0..200 {
        std::fs::write(LAST_PID, (pid - 1).to_string()).unwrap();
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        if child.id() == pid {
            return child;
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
    panic!("no program got the ID {pid}");
}

#[test]
#[ignore = "run by the test above, in a process namespace of its own"]
fn in_its_own_namespace() {
    let service = TerminalService::default();
    for _ in 0..5 {
        let terminal = service
            .create_pty(CreatePty {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exit 0".into()],
                cwd: std::env::temp_dir(),
                title: "test".into(),
                group_id: "test".into(),
                env: Default::default(),
                cols: 80,
                rows: 24,
            })
            .unwrap();
        let pid = terminal.pid.unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Path::new(&format!("/proc/{pid}")).exists() {
            assert!(Instant::now() < deadline, "the program did not end");
            thread::sleep(Duration::from_millis(5));
        }
        let mut other = program_with(pid);
        service.terminate(terminal.id).unwrap();
        thread::sleep(Duration::from_millis(100));
        let ended = other.try_wait().unwrap();
        let _ = other.kill();
        let _ = other.wait();
        assert_eq!(ended, None, "another program was ended");
    }
}
