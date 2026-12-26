#![cfg(unix)]

#[path = "support/resize_fixture.rs"]
mod resize_fixture;

use std::env;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use opencode_pty::protocol::{AttachmentRole, Response, write_frame};
use opencode_pty::service::{
    CreatePty, ProcessMode, StreamEvent, TerminalId, TerminalLifecycle, TerminalService,
};
use resize_fixture::ResizeFixture;

#[test]
fn resize_reports_reach_a_silent_child() {
    let mut fixture = ResizeFixture::new("resize_reports_reach_a_silent_child");
    fixture.service.resize(fixture.id, 100, 40).unwrap();
    fixture.expect_input(b"\x1b[48;40;100;0;0t");
}

#[test]
fn control_resize_reports_precede_user_input() {
    let mut fixture = ResizeFixture::new("control_resize_reports_precede_user_input");
    let _controller = fixture
        .service
        .attach(
            fixture.id,
            0,
            "controller".into(),
            AttachmentRole::Controller,
            false,
        )
        .unwrap();
    let _observer = fixture
        .service
        .attach(
            fixture.id,
            0,
            "observer".into(),
            AttachmentRole::Observer,
            false,
        )
        .unwrap();
    fixture
        .service
        .input(fixture.id, "observer".into(), 120, 50, b"typed".to_vec())
        .unwrap();
    fixture.expect_input(b"\x1b[48;50;120;0;0ttyped");
}

#[test]
fn repeated_resize_reports_are_delivered_once() {
    let mut fixture = ResizeFixture::new("repeated_resize_reports_are_delivered_once");
    for (cols, rows) in [(30, 10), (31, 11), (32, 12)] {
        fixture.service.resize(fixture.id, cols, rows).unwrap();
        fixture.expect_input(format!("\x1b[48;{rows};{cols};0;0t").as_bytes());
    }
    fixture.service.write(fixture.id, b"!".to_vec()).unwrap();
    fixture.expect_input(b"!\x1b[0n");
}

fn command(script: &str) -> CreatePty {
    CreatePty {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        cwd: env::current_dir().expect("cwd"),
        title: "test".to_string(),
        group_id: "test".to_string(),
        env: std::collections::HashMap::new(),
        cols: 80,
        rows: 24,
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("condition did not become true");
}

#[test]
fn read_rows_snapshots_live_state_without_taking_control() {
    let service = TerminalService::default();
    let mut request =
        command(r"printf '\033]2;rows-title\007one\ntwo\nthree\nfour\nfive'; sleep 1");
    request.cols = 10;
    request.rows = 3;
    let terminal = service.create_pty(request).expect("terminal created");
    wait_for(|| {
        service
            .read_rows(terminal.id, None)
            .is_ok_and(|rows| rows.lines == ["three", "four", "five"])
    });
    let controller = service
        .attach(
            terminal.id,
            0,
            "controller".to_string(),
            AttachmentRole::Controller,
            false,
        )
        .unwrap();
    let snapshot = service.snapshot(terminal.id).unwrap();
    let replay = service.replay(terminal.id, 0).unwrap();
    let rows = service.read_rows(terminal.id, Some(u16::MAX)).unwrap();
    assert_eq!(rows.lines, ["one", "two", "three", "four", "five"]);
    assert_eq!(rows.process.id, terminal.id);
    assert_eq!(rows.process.pty.as_ref().unwrap().title, "rows-title");
    assert_eq!(
        (
            rows.process.pty.as_ref().unwrap().cols,
            rows.process.pty.as_ref().unwrap().rows
        ),
        (10, 3)
    );
    assert_eq!((rows.cursor_x, rows.cursor_y), (4, 2));
    assert_eq!(rows.process.output_tail, replay.end_offset);
    assert_eq!(
        service.snapshot(terminal.id).unwrap().checkpoint,
        snapshot.checkpoint
    );
    assert_eq!(service.replay(terminal.id, 0).unwrap().bytes, replay.bytes);
    assert!(service.resize(terminal.id, 12, 4).is_err());
    service
        .resize_for(terminal.id, Some("controller".to_string()), 12, 4)
        .unwrap();
    let rows = service.read_rows(terminal.id, None).unwrap();
    assert_eq!(rows.lines, ["two", "three", "four", "five"]);
    assert_eq!(
        (
            rows.process.pty.as_ref().unwrap().cols,
            rows.process.pty.as_ref().unwrap().rows
        ),
        (12, 4)
    );
    assert_eq!((rows.cursor_x, rows.cursor_y), (4, 3));
    assert!(
        service
            .read_rows(terminal.id, Some(0))
            .unwrap_err()
            .to_string()
            .contains("positive")
    );
    drop(controller);
    service.terminate(terminal.id).unwrap();
    assert!(service.read_rows(terminal.id, None).is_err());
}

#[test]
fn terminals_run_independently_and_one_exit_does_not_stop_service() {
    let service = TerminalService::new(64 * 1024);
    let alpha = service
        .create_pty(command("printf 'alpha\\n'; sleep 0.05"))
        .expect("alpha created");
    let beta = service
        .create_pty(command("printf 'beta\\n'; sleep 0.2"))
        .expect("beta created");

    wait_for(|| {
        service
            .snapshot(alpha.id)
            .is_ok_and(|snapshot| snapshot.text.contains("alpha"))
            && service
                .snapshot(beta.id)
                .is_ok_and(|snapshot| snapshot.text.contains("beta"))
    });
    wait_for(|| {
        service.list(ProcessMode::Pty).is_ok_and(|terminals| {
            terminals.iter().any(|terminal| {
                terminal.id == alpha.id
                    && matches!(terminal.lifecycle, TerminalLifecycle::Exited { .. })
            })
        })
    });

    let gamma = service
        .create_pty(command("printf 'gamma\\n'; sleep 0.05"))
        .expect("service creates terminal after child exit");
    wait_for(|| {
        service
            .snapshot(gamma.id)
            .is_ok_and(|snapshot| snapshot.text.contains("gamma"))
    });

    service.terminate(alpha.id).expect("alpha removed");
    service.terminate(beta.id).expect("beta removed");
    service.terminate(gamma.id).expect("gamma removed");
}

#[test]
fn hidden_terminal_output_uses_bounded_replay() {
    let service = TerminalService::new(32);
    let terminal = service
        .create_pty(command("printf '0123456789abcdefghijklmnopqrstuvwxyz'"))
        .expect("terminal created");

    wait_for(|| {
        service.list(ProcessMode::Pty).is_ok_and(|items| {
            items
                .iter()
                .any(|item| item.id == terminal.id && item.output_tail >= 36)
        })
    });
    let replay = service.replay(terminal.id, 0).expect("replay");
    assert!(replay.truncated);
    assert_eq!(replay.bytes.len(), 32);
    assert_eq!(replay.end_offset - replay.available_offset, 32);

    service.terminate(terminal.id).expect("terminal removed");
}

#[test]
fn title_changes_update_metadata_and_notify_subscribers() {
    let service = TerminalService::new(64 * 1024);
    let terminal = service
        .create_pty(command(
            r"sleep 0.05; printf '\033]2;dynamic-title\007'; sleep 0.2",
        ))
        .expect("terminal created");
    let observer = service
        .attach(
            terminal.id,
            0,
            "observer".to_string(),
            AttachmentRole::Observer,
            false,
        )
        .expect("observer attached");

    let deadline = Instant::now() + Duration::from_secs(2);
    let title = loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for title change"
        );
        match observer.events.recv_timeout(Duration::from_millis(50)) {
            Ok(StreamEvent::TitleChanged { title }) => break title,
            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                panic!("observer disconnected before title change")
            }
        }
    };

    assert_eq!(title, "dynamic-title");
    assert!(service.list(ProcessMode::Pty).is_ok_and(|items| {
        items.iter().any(|item| {
            item.id == terminal.id && item.pty.as_ref().unwrap().title == "dynamic-title"
        })
    }));

    service.terminate(terminal.id).expect("terminal removed");
}

#[test]
fn rename_updates_metadata_and_notifies_subscribers_once() {
    let service = TerminalService::new(64 * 1024);
    let terminal = service
        .create_pty(command("exec cat"))
        .expect("terminal created");
    let observer = service
        .attach(
            terminal.id,
            0,
            "observer".to_string(),
            AttachmentRole::Observer,
            false,
        )
        .expect("observer attached");

    service
        .rename(terminal.id, Some("renamed".to_string()))
        .unwrap();
    service
        .rename(terminal.id, Some("renamed".to_string()))
        .unwrap();
    let snapshot = service.snapshot(terminal.id).unwrap();
    assert_eq!(snapshot.info.pty.as_ref().unwrap().title, "renamed");
    assert_eq!(
        snapshot.info.pty.as_ref().unwrap().user_title.as_deref(),
        Some("renamed")
    );
    assert!(service.list(ProcessMode::Pty).is_ok_and(|items| {
        items.iter().any(|item| {
            item.id == terminal.id
                && item.pty.as_ref().unwrap().title == "renamed"
                && item.pty.as_ref().unwrap().user_title.as_deref() == Some("renamed")
        })
    }));
    service.terminate(terminal.id).expect("terminal removed");

    let titles = observer
        .events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::TitleChanged { title } => Some(title),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(titles, ["renamed"]);
    assert!(service.rename(terminal.id, None).is_err());
}

#[test]
fn list_returns_terminals_in_creation_order() {
    let service = TerminalService::new(64 * 1024);
    let created = (0..6)
        .map(|_| service.create_pty(command("exec cat")).unwrap().id)
        .collect::<Vec<_>>();
    let listed = service
        .list(ProcessMode::Pty)
        .unwrap()
        .into_iter()
        .map(|terminal| terminal.id)
        .collect::<Vec<_>>();
    assert_eq!(listed, created);
    service.terminate(created[2]).unwrap();
    let id = service.create_pty(command("exec cat")).unwrap().id;
    let listed = service
        .list(ProcessMode::Pty)
        .unwrap()
        .into_iter()
        .map(|terminal| terminal.id)
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            created[0], created[1], created[3], created[4], created[5], id
        ]
    );
    for id in listed {
        service.terminate(id).unwrap();
    }
}

#[test]
#[cfg(target_os = "linux")]
fn foreground_process_tracks_deepest_tty_attached_job() {
    let service = TerminalService::new(64 * 1024);
    let terminal = service
        .create_pty(command("exec /bin/sh"))
        .expect("terminal created");
    let controller = service
        .attach(
            terminal.id,
            0,
            "controller".to_string(),
            AttachmentRole::Controller,
            false,
        )
        .expect("controller attached");
    service
        .input(
            terminal.id,
            "controller".to_string(),
            80,
            24,
            b"tail --pid=$$ -f /dev/null & sleep 5\n".to_vec(),
        )
        .expect("sleep submitted");

    let deadline = Instant::now() + Duration::from_secs(2);
    let process = loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for foreground process"
        );
        // `get` refreshes the foreground process like `list` does.
        let info = service
            .get(terminal.id)
            .expect("foreground process refreshed");
        assert_eq!(info.mode, ProcessMode::Pty);
        assert!(info.pipe.is_none());
        match controller.events.recv_timeout(Duration::from_millis(50)) {
            Ok(StreamEvent::ForegroundProcessChanged {
                process: Some(process),
            }) if process == "sleep" => break process,
            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                panic!("controller disconnected before foreground process change")
            }
        }
    };

    assert_eq!(process, "sleep");
    assert!(service.list(ProcessMode::Pty).is_ok_and(|items| {
        items.iter().any(|item| {
            item.id == terminal.id
                && item.pty.as_ref().unwrap().foreground_process.as_deref() == Some("sleep")
        })
    }));

    service.terminate(terminal.id).expect("terminal removed");
}

#[test]
fn bursty_output_does_not_disconnect_a_healthy_observer() {
    let service = TerminalService::new(2 * 1024 * 1024);
    let terminal = service
        .create_pty(command("sleep 0.05; head -c 1048576 /dev/zero; sleep 0.2"))
        .expect("terminal created");
    let observer = service
        .attach(
            terminal.id,
            0,
            "observer".to_string(),
            AttachmentRole::Observer,
            false,
        )
        .expect("observer attached");

    wait_for(|| {
        service.list(ProcessMode::Pty).is_ok_and(|items| {
            items
                .iter()
                .any(|item| item.id == terminal.id && item.output_tail >= 1024 * 1024)
        })
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut received = 0;
    let mut output_events = 0;
    while received < 1024 * 1024 && Instant::now() < deadline {
        match observer.events.recv_timeout(Duration::from_millis(50)) {
            Ok(StreamEvent::Output { bytes, .. }) => {
                received += bytes.len();
                output_events += 1;
            }
            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert_eq!(received, 1024 * 1024);
    assert!(
        output_events <= 256,
        "received {output_events} output events"
    );

    service.terminate(terminal.id).expect("terminal removed");
}

#[test]
fn controller_switches_without_disconnecting_observers() {
    let service = TerminalService::new(64 * 1024);
    let terminal = service
        .create_pty(command("cat"))
        .expect("terminal created");
    let controller = service
        .attach(
            terminal.id,
            0,
            "controller-a".to_string(),
            AttachmentRole::Controller,
            false,
        )
        .expect("controller attached");
    let observer = service
        .attach(
            terminal.id,
            0,
            "observer".to_string(),
            AttachmentRole::Observer,
            false,
        )
        .expect("observer attached");
    assert!(
        service
            .attach(
                terminal.id,
                0,
                "controller-b".to_string(),
                AttachmentRole::Controller,
                false,
            )
            .is_err()
    );
    assert!(
        service
            .write_for(
                terminal.id,
                Some("observer".to_string()),
                b"not allowed".to_vec(),
            )
            .is_err()
    );
    assert!(service.write(terminal.id, b"not allowed".to_vec()).is_err());
    assert!(service.resize(terminal.id, 90, 25).is_err());
    service
        .resize_for(terminal.id, Some("controller-a".to_string()), 90, 25)
        .expect("controller resizes");

    let saw_reclaimed = |events: &crossbeam_channel::Receiver<StreamEvent>| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match events.recv_timeout(Duration::from_millis(50)) {
                Ok(StreamEvent::Output { bytes, .. })
                    if bytes.windows(9).any(|value| value == b"reclaimed") =>
                {
                    return true;
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        false
    };

    let takeover = service
        .attach(
            terminal.id,
            0,
            "controller-b".to_string(),
            AttachmentRole::Controller,
            true,
        )
        .expect("controller takeover");
    assert!(takeover.generation > controller.generation);
    assert!(
        service
            .write_for(
                terminal.id,
                Some("controller-a".to_string()),
                b"not allowed".to_vec(),
            )
            .is_err()
    );
    service
        .input(
            terminal.id,
            "controller-a".to_string(),
            91,
            26,
            b"reclaimed\n".to_vec(),
        )
        .expect("former controller reclaims control and writes");
    assert!(saw_reclaimed(&controller.events));
    assert!(saw_reclaimed(&observer.events));
    assert!(
        service
            .write_for(
                terminal.id,
                Some("controller-b".to_string()),
                b"not allowed".to_vec(),
            )
            .is_err()
    );
    service
        .control(terminal.id, "observer".to_string(), 92, 27)
        .expect("observer claims control");
    service
        .control(terminal.id, "controller-b".to_string(), 93, 28)
        .expect("takeover controller remains subscribed");
    drop(takeover);
    service
        .write_for(
            terminal.id,
            Some("observer".to_string()),
            b"fallback\n".to_vec(),
        )
        .expect("latest remaining controller is promoted on detach");
    service.terminate(terminal.id).expect("terminal removed");
}

fn is_running(pid: i32) -> bool {
    // SAFETY: signal zero only checks whether the PID still exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // Containers whose PID 1 does not reap orphans leave a killed child as a
    // zombie, which still answers kill(pid, 0).
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some((_, rest)) = stat.rsplit_once(") ")
        && rest.starts_with(['Z', 'X'])
    {
        return false;
    }
    true
}

#[test]
fn terminate_kills_a_program_that_ignores_sighup() {
    let service = std::sync::Arc::new(TerminalService::default());
    // Non-interactive sh keeps the backgrounded sleep in its own process group,
    // and sleep inherits the ignored SIGHUP.
    let mut request = command("trap '' HUP; sleep 30 & printf 'child:%s\\nready\\n' \"$!\"; wait");
    request
        .env
        .insert("PATH".into(), env::var("PATH").unwrap_or_default());
    let terminal = service.create_pty(request).expect("create terminal");
    let pid = terminal.pid.expect("pid") as i32;
    let mut child_pid = None;
    wait_for(|| {
        let Ok(rows) = service.read_rows(terminal.id, None) else {
            return false;
        };
        if !rows.lines.iter().any(|line| line == "ready") {
            return false;
        }
        child_pid = rows
            .lines
            .iter()
            .find_map(|line| line.strip_prefix("child:")?.parse::<i32>().ok());
        child_pid.is_some()
    });
    let child_pid = child_pid.expect("child pid");

    let (done, terminated) = std::sync::mpsc::channel();
    let terminating = std::sync::Arc::clone(&service);
    thread::spawn(move || done.send(terminating.terminate(terminal.id).is_ok()));
    let answer = terminated.recv_timeout(Duration::from_secs(10));
    if answer.is_err() {
        // SAFETY: kill has no memory preconditions; terminate has not reaped the child.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert_eq!(answer, Ok(true), "terminate did not return");
    wait_for(|| !is_running(child_pid));
}

/// Prints 1,500 lines of a two-color half-block picture, too much for one frame.
fn dense_history(service: &TerminalService) -> TerminalId {
    let mut request = command(
        r#"awk 'BEGIN { for (y = 0; y < 1500; y++) {
            s = ""
            for (x = 0; x < 200; x++) {
                c = (x * 7 + y * 13) % 256
                s = s sprintf("\033[38;2;%d;%d;200;48;2;%d;100;%dm\342\226\200", c, 255 - c, 255 - c, c)
            }
            printf "%s\033[0m\r\n", s
        } printf "the end" }'; exec cat"#,
    );
    // The process info shares the frame, so make it large enough to matter.
    request.args.push("x".repeat(64 * 1024));
    request.cols = 200;
    request.rows = 50;
    let id = service.create_pty(request).unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(60);
    while service.read_rows(id, None).unwrap().lines.last().unwrap() != "the end" {
        assert!(Instant::now() < deadline, "the picture never ended");
        thread::sleep(Duration::from_millis(50));
    }
    id
}

#[test]
fn snapshot_of_a_dense_history_fits_one_frame() {
    let service = TerminalService::default();
    let id = dense_history(&service);
    let snapshot = service.snapshot(id).unwrap();
    assert!(snapshot.text.ends_with("the end"));
    let response = Response::Snapshot {
        process: snapshot.info,
        text: snapshot.text,
        checkpoint_base64: base64::engine::general_purpose::STANDARD.encode(snapshot.checkpoint),
        cursor_x: snapshot.cursor_x,
        cursor_y: snapshot.cursor_y,
    };
    write_frame(std::io::sink(), &response).unwrap();
    service.terminate(id).unwrap();
}

#[test]
fn resizes_of_a_dense_history_fit_one_frame() {
    let service = TerminalService::default();
    let id = dense_history(&service);
    let name = "controller".to_string();
    let controller = service
        .attach(id, 0, name.clone(), AttachmentRole::Controller, false)
        .unwrap();
    service.resize_for(id, Some(name.clone()), 200, 40).unwrap();
    service.control(id, name, 200, 45).unwrap();
    for expected in [40, 45] {
        let response = loop {
            let event = controller.events.recv_timeout(Duration::from_secs(30));
            if let StreamEvent::Resized {
                cols,
                rows,
                generation,
                checkpoint,
            } = event.unwrap()
            {
                assert_eq!(rows, expected);
                break Response::Resized {
                    cols,
                    rows,
                    generation,
                    checkpoint_base64: base64::engine::general_purpose::STANDARD.encode(checkpoint),
                };
            }
        };
        write_frame(std::io::sink(), &response).unwrap();
    }
    service.terminate(id).unwrap();
}
