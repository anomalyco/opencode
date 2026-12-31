//! Opening a terminal and closing it again should leave the daemon as large as it was.
#![cfg(target_os = "linux")]

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use opencode_pty::daemon::Registration;
use opencode_pty::protocol::{
    AttachmentRole, Envelope, Request, Response, read_frame, write_frame,
};
use opencode_pty::service::ProcessMode;

const TERMINALS: usize = 4;
/// 3 MB on one row, so that the replay is full and the scrollback is empty.
const PRINTS: &str =
    "i=0; while [ $i -lt 30000 ]; do i=$((i+1)); printf '\\r%0100d' $i; done; exec sleep 1000";
const PRINTED: u64 = 30_000 * 101;

struct Daemon {
    child: Child,
    root: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Daemon {
    fn registration(&self) -> Option<Registration> {
        let data = std::fs::read(self.root.join("test/service.json")).ok()?;
        serde_json::from_slice(&data).ok()
    }

    fn send(&self, request: Request) -> UnixStream {
        let Registration { socket, token, .. } = self.registration().unwrap();
        let mut stream = UnixStream::connect(socket).unwrap();
        write_frame(&mut stream, &Envelope { token, request }).unwrap();
        stream
    }

    fn ask(&self, request: Request) -> Response {
        read_frame(&mut self.send(request)).unwrap()
    }

    fn memory_kb(&self) -> u64 {
        let path = format!("/proc/{}/status", self.child.id());
        let status = std::fs::read_to_string(path).unwrap();
        let line = status.lines().find(|line| line.starts_with("RssAnon:"));
        let number = line.and_then(|line| line.split_whitespace().nth(1));
        number.unwrap().parse().unwrap()
    }
}

#[test]
fn opening_a_terminal_leaves_no_memory_behind() {
    let root = std::env::temp_dir().join(format!("attach-{:016x}", rand::random::<u64>()));
    let child = Command::new(env!("CARGO_BIN_EXE_opencode-pty"))
        .args(["daemon", "--name", "test", "--runtime-dir"])
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let daemon = Daemon { child, root };
    let deadline = Instant::now() + Duration::from_secs(60);
    let wait = || {
        assert!(Instant::now() < deadline, "timed out");
        sleep(Duration::from_millis(20));
    };
    while daemon.registration().is_none() {
        wait();
    }
    let mut owner = daemon.send(Request::Own {
        instance_id: daemon.registration().unwrap().instance_id,
        ticket: None,
    });
    let _: Response = read_frame(&mut owner).unwrap();

    let ids: Vec<_> = (0..TERMINALS)
        .map(|_| {
            let response = daemon.ask(Request::CreatePty {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), PRINTS.into()],
                cwd: "/".into(),
                env: [("PATH".into(), "/usr/bin:/bin".into())].into(),
                group_id: "test".into(),
                title: "test".into(),
                cols: 120,
                rows: 40,
            });
            let Response::Created { process } = response else {
                panic!("{response:?}");
            };
            process.id
        })
        .collect();
    loop {
        let mode = ProcessMode::Pty;
        let Response::Processes { processes } = daemon.ask(Request::List { mode }) else {
            panic!("no list");
        };
        if processes
            .iter()
            .all(|process| process.output_tail >= PRINTED)
        {
            break;
        }
        wait();
    }

    let before = daemon.memory_kb();
    for i in 0..40 {
        let mut stream = daemon.send(Request::Subscribe {
            id: ids[i % TERMINALS],
            offset: 0,
            attachment_id: format!("attachment-{i}"),
            role: AttachmentRole::Observer,
            takeover: false,
        });
        let mut length = [0; 4];
        stream.read_exact(&mut length).unwrap();
        let mut attached = vec![0; u32::from_be_bytes(length) as usize];
        stream.read_exact(&mut attached).unwrap();
        assert!(attached.len() > 2 * 1024 * 1024);
    }
    sleep(Duration::from_secs(1));
    let after = daemon.memory_kb();
    println!("{before} kB before, {after} kB after");
    assert!(
        after < before + 4096,
        "{before} kB before, {after} kB after"
    );
}
