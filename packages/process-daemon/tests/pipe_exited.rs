//! An exited pipe process stays registered for its output and exit status, but must not keep the pipes and threads
//! it ran with. Its own binary, so no other test opens descriptors while these are counted.
#![cfg(unix)]

use std::collections::HashMap;
use std::env;
use std::path::PathBuf;

use opencode_pty::service::{CreatePipe, PipeMetadata, ProcessMode, TerminalService};

fn open_descriptors() -> usize {
    std::fs::read_dir("/dev/fd").expect("/dev/fd").count()
}

fn exit_now(output: PathBuf) -> CreatePipe {
    CreatePipe {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "exit 0".to_string()],
        cwd: env::current_dir().expect("cwd"),
        env: HashMap::from([("PATH".to_string(), env::var("PATH").unwrap_or_default())]),
        group_id: "pipe".to_string(),
        output_path: output,
        metadata: PipeMetadata::new(),
        scope: Default::default(),
    }
}

#[test]
fn exited_pipe_processes_stay_listed_without_holding_their_pipes() {
    let directory = env::temp_dir().join(format!(
        "opencode-pty-exited-{:032x}",
        rand::random::<u128>()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let service = TerminalService::default();
    let run = |index: usize| {
        let info = service
            .create_pipe(exit_now(directory.join(format!("{index}.out"))))
            .unwrap();
        service.wait(info.id).unwrap().recv().unwrap();
    };
    // The first spawn sets up what every later one shares.
    run(0);
    let before = open_descriptors();
    for index in 1..=40 {
        run(index);
    }
    let after = open_descriptors();
    assert_eq!(
        service.list(ProcessMode::Pipe).unwrap().len(),
        41,
        "every exited process stays listed"
    );
    // The newest processes may still be finishing; the other 38 hold nothing.
    assert!(
        after <= before + 3,
        "{} descriptors grew to {after} after 40 exits",
        before
    );
    let _ = std::fs::remove_dir_all(&directory);
}
