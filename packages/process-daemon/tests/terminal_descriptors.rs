//! A command must not get the descriptors of a terminal that opens meanwhile.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use opencode_pty::service::{CreatePipe, CreatePty, TerminalService};

#[test]
fn a_command_gets_no_descriptor_of_a_terminal() {
    let service = Arc::new(TerminalService::default());
    let env: HashMap<String, String> = [("PATH".into(), std::env::var("PATH").unwrap())].into();
    let stop = Arc::new(AtomicBool::new(false));
    let terminals = (0..2).map(|_| {
        let (service, env, stop) = (Arc::clone(&service), env.clone(), Arc::clone(&stop));
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let terminal = service.create_pty(CreatePty {
                    program: "true".into(),
                    args: Vec::new(),
                    cwd: std::env::temp_dir(),
                    title: "test".into(),
                    group_id: "test".into(),
                    env: env.clone(),
                    cols: 80,
                    rows: 24,
                });
                service.terminate(terminal.unwrap().id).unwrap();
            }
        })
    });
    let terminals = terminals.collect::<Vec<_>>();

    let output = std::env::temp_dir().join(format!("descriptors-{}", std::process::id()));
    let mut leaked = Vec::new();
    for _ in 0..1000 {
        let command = service.create_pipe(CreatePipe {
            program: "ls".into(),
            args: vec!["-l".into(), "/proc/self/fd".into()],
            cwd: std::env::temp_dir(),
            env: env.clone(),
            group_id: "test".into(),
            output_path: output.clone(),
            metadata: Default::default(),
        });
        let id = command.unwrap().id;
        service.wait(id).unwrap().exit.recv().unwrap();
        service.terminate(id).unwrap();
        let listed = std::fs::read_to_string(&output).unwrap();
        let held = listed.lines().filter(|line| line.contains("/dev/pt"));
        leaked.extend(held.map(|line| line[line.rfind(' ').unwrap() + 1..].to_string()));
    }
    stop.store(true, Ordering::Relaxed);
    for terminal in terminals {
        terminal.join().unwrap();
    }
    std::fs::remove_file(&output).unwrap();
    assert!(leaked.is_empty(), "{} leaked: {leaked:?}", leaked.len());
}
