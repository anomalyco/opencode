//! The OSC 7577 reports as the terminal gets them. A headless app reports nothing, so the TUI runs in a child process on a
//! pseudo-terminal.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine;
use opencode_tui::app::{Launch, options, run, run_on};
use opencode_tui::{Args, Deps};
use opentui::pty::Pty;
use opentui::testing::TestApp;

use crate::support::{self, Fake, WAIT};

/// The route's command reaches the terminal, also when its first report was lost. The user's quit clears it before the
/// terminal is restored, and a signal does not.
#[test]
fn a_lost_report_is_made_again_and_only_the_users_quit_clears_it() {
    let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
    let argv = ["opencode-native", "--session", "ses_a"].map(encode).join(",");
    let report = format!("argv={argv}:cwd={}", encode("/start"));
    for (lost, quit) in [(false, false), (false, true), (true, false), (true, true)] {
        let app = TestApp::new(80, 24);
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "program_resume::show_a_session", "--ignored", "--nocapture"]);
        command.env_clear().env("TERM", "xterm-256color").env("LOST", lost.to_string());
        let (output, exited) = (Rc::new(RefCell::new(String::new())), Rc::new(Cell::new(false)));
        let (text, done) = (output.clone(), exited.clone());
        let pty = Pty::spawn(&app, command, 80, 24)
            .unwrap()
            .on_output(move |_, bytes| text.borrow_mut().push_str(&String::from_utf8_lossy(bytes)))
            .on_exit(move |_, _| done.set(true));
        assert!(app.wait_until(WAIT, || output.borrow().contains("\x1b[?1049h")), "{:?}", output.borrow());
        if quit { pty.write(b"\x04") } else { pty.signal(libc::SIGTERM) }.unwrap();
        assert!(app.wait_until(WAIT, || exited.get()), "{:?}", output.borrow());
        let output = output.borrow();
        let (running, _) = output.rsplit_once("\x1b[?1049l").expect("the terminal is restored");
        // `pid=…:time=…:<report>:mac=…`
        let reports = running.split("\x1b]7577;").skip(1).map(|sent| sent.split(":mac=").next().unwrap());
        let seen: Vec<&str> = reports.map(|sent| sent.splitn(3, ':').nth(2).unwrap()).collect();
        let expected: &[&str] = if quit { &[&report, "clear=1"] } else { &[&report] };
        assert_eq!(seen, expected, "first report lost: {lost}, quit by the user: {quit}");
    }
}

#[test]
#[ignore = "run by a_lost_report_is_made_again_and_only_the_users_quit_clears_it"]
fn show_a_session() {
    let token = "dummy-token-replace-me".to_owned();
    let lost = std::env::var("LOST").unwrap() == "true";
    let launch = Launch {
        deps: Deps {
            config: support::config(support::still()),
            ..support::deps(Arc::new(Fake::new(|seen| support::base(seen, "/work"))))
        },
        args: Args { local: true, cwd: Some("/start".to_owned()), ..Args::default() },
        keep: Box::new(()),
        plugins: None,
        resume_token: (!lost).then(|| token.clone()),
        updater: None,
    };
    if !lost {
        return run(launch).unwrap();
    }
    // The first route reports before the token, which loses the report.
    let again = |tui: &Rc<opencode_tui::Tui>| {
        tui.app.set_program_resume_token(token);
        tui.navigate(support::session_route("ses_a"));
        Ok(())
    };
    run_on(opentui::App::new(options()).unwrap(), launch, again).unwrap();
}
