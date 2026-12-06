#![cfg(unix)]

//! In its own test binary: it counts the process's open descriptors, which
//! tests running in parallel would change.

use std::collections::HashMap;
use std::env;
use std::time::{Duration, Instant};

use opencode_pty::service::{CreatePipe, PipeMetadata, TerminalService};

fn open_fds() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn an_exited_pipe_process_holds_no_descriptors() {
    let service = TerminalService::default();
    let dir = env::temp_dir().join(format!(
        "opencode-pty-release-{:032x}",
        rand::random::<u128>()
    ));
    std::fs::create_dir(&dir).unwrap();
    let before = open_fds();
    for index in 0..20 {
        let info = service
            .create_pipe(CreatePipe {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "echo done".to_string()],
                cwd: env::current_dir().unwrap(),
                env: HashMap::new(),
                group_id: "release".to_string(),
                output_path: dir.join(format!("{index}.out")),
                metadata: PipeMetadata::new(),
            })
            .unwrap();
        service.wait(info.id).unwrap().recv().unwrap();
    }
    // The reader closes its handles just after it reports the end.
    let deadline = Instant::now() + Duration::from_secs(5);
    while open_fds() > before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(open_fds(), before);
    std::fs::remove_dir_all(&dir).unwrap();
}
