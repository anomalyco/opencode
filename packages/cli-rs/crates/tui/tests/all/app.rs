//! Replay recorded app scenarios against the full TUI and compare checkpoints and requests. `PARITY_SCENARIO` selects
//! one recording.

use crate::support::{self, ide};

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use opencode_api::generated::SessionID;
use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_api::pty;
use opencode_local::cli_config;
use opencode_parity::Fixture;
use opencode_parity::app::{self, Recording, Sent, Step};
use opencode_plugin::abi::{self, Node, Placement, Render, Span};
use opencode_plugin::slot;
use opencode_tui::{Args, Deps, Route};
use opentui::prelude::*;
use opentui::testing::TestApp;

/// Maximum wait for checkpoint readiness text.
const UNTIL: Duration = Duration::from_secs(2);
/// How long a checkpoint waits for the client to go idle and the frame to settle on the recorded cells. Only a frame
/// that never matches waits this long.
const SETTLE: Duration = Duration::from_secs(10);

#[test]
fn scenarios() {
    if !support::in_utc() {
        return;
    }
    let only = std::env::var("PARITY_SCENARIO").ok();
    let recordings = Recording::all(only.as_deref()).unwrap_or_else(|error| panic!("{error}"));
    assert!(!recordings.is_empty(), "no P-APP recording matches {only:?}");
    let mut failed = Vec::new();
    for recording in &recordings {
        // An npm scenario runs its packages on the JS host, so without bun it is skipped, as the JS host's own rows are
        // (`OPENCODE_RS_REQUIRE_TS=1` makes a missing bun fail instead).
        let npm = recording.env.get("OPENCODE_PARITY_PLUGIN").is_some_and(|plugin| plugin == "npm");
        #[cfg(feature = "ts")]
        if npm && crate::plugin_pipe::bun().is_none() {
            eprintln!("skip {} (no bun)", recording.scenario);
            continue;
        }
        // A build without the `ts` feature has no JS host to run them on (ts-feature).
        #[cfg(not(feature = "ts"))]
        if npm {
            eprintln!("skip {} (built without the ts feature)", recording.scenario);
            continue;
        }
        let (passed, report) = run(recording);
        eprintln!("{} {}\n{report}", if passed { "ok  " } else { "FAIL" }, recording.scenario);
        if !passed {
            failed.push(recording.scenario.clone());
        }
    }
    assert!(failed.is_empty(), "P-APP scenarios failed: {failed:?} (reports above)");
}

/// Runs one recording; returns whether it passed and its report.
fn run(recording: &Recording) -> (bool, String) {
    let memory = Memory::new(routes(recording));
    let app = TestApp::new(recording.width, recording.height);
    #[cfg(feature = "ts")]
    let npm = recording.env.get("OPENCODE_PARITY_PLUGIN").is_some_and(|plugin| plugin == "npm");
    #[cfg(feature = "ts")]
    let config_text = match npm {
        true => npm_config(&recording.config),
        false => recording.config.to_string(),
    };
    // An npm scenario is skipped before it runs in such a build.
    #[cfg(not(feature = "ts"))]
    let config_text = recording.config.to_string();
    let mut config = cli_config::decode_text(&config_text).unwrap_or_default();
    // P-APP fixtures were recorded on TypeScript before Quiet shifted verbosity one step (X06-quiet-transcript):
    // map TS Low (default) -> Rust Medium and TS Medium -> Rust High so transcript checkpoints stay compared.
    let session_cfg = config.session.get_or_insert_with(cli_config::Session::default);
    session_cfg.verbosity = Some(match session_cfg.verbosity.unwrap_or(cli_config::Verbosity::Low) {
        cli_config::Verbosity::Low => cli_config::Verbosity::Medium,
        cli_config::Verbosity::Medium | cli_config::Verbosity::High => cli_config::Verbosity::High,
    });
    let args = &recording.args;
    let session = args.session_id.clone().map(SessionID);
    let tui = opencode_tui::mount_with(
        &app,
        Deps {
            directory: recording.directory.clone(),
            config: support::config(config),
            route: match &session {
                Some(id) if !args.fork => Route::Session { id: id.clone() },
                _ => recording
                    .env
                    .get("OPENCODE_ROUTE")
                    .and_then(|value| opencode_tui::features::startup::env_route(value))
                    .unwrap_or(Route::Home),
            },
            continue_: args.continue_,
            events: true,
            ..support::deps(Arc::new(memory.clone()))
        },
        Args {
            version: "test".to_owned(),
            prompt: args.prompt.clone(),
            new_session_id: args.new_session_id.clone().map(SessionID),
            session,
            fork: args.fork,
            agent: args.agent.clone(),
            model: args.model.clone(),
            auto: args.auto,
            ..Args::default()
        },
    );
    // TypeScript keeps a blank row under the footers of a session, its sidebar and the home screen (Q01-quiet-chrome).
    // Keeping it under the route lays every route out as TypeScript's does at the recorded height; dialogs, toasts
    // and the rail still take the whole screen.
    // A plugin route fills the screen in TypeScript too, so the row goes while one shows.
    let (padded, allowed) = fit(&recording.scenario);
    let pad = || {
        let plugin = matches!(*tui.route(), Route::Plugin { .. });
        tui.frame.main().padding_edge(Edge::Bottom, u16::from(padded && !plugin));
    };
    pad();
    let still = std::time::Instant::now();
    tui.plugins.monitor().set_clock(move || still);
    match recording.env.get("OPENCODE_PARITY_PLUGIN").map(String::as_str) {
        Some("slot") => opencode_tui::plugins::host::add(&tui, slot_plugin().into()),
        Some("app") => opencode_tui::plugins::host::add(&tui, app_plugin().into()),
        Some("p0a") => opencode_tui::plugins::host::add(&tui, p0a_plugin().into()),
        Some("p0b") => opencode_tui::plugins::host::add(&tui, p0b_plugin().into()),
        Some("fence-margin") => opencode_tui::plugins::host::add(&tui, fence_margin_plugin().into()),
        Some("fence") => opencode_tui::plugins::host::add(&tui, fence_plugin().into()),
        _ => {}
    }
    #[cfg(feature = "ts")]
    let _plugins = npm.then(|| {
        let bun = crate::plugin_pipe::bun().expect("an npm scenario needs bun (OPENCODE_BUN or bun on the path)");
        let config = opencode_plugin::pipe::Config {
            version: "test".to_owned(),
            channel: "test".to_owned(),
            // Match the recorder's UTC time zone for plugin-local timestamps.
            env: vec![("TZ".to_owned(), "UTC".to_owned())],
            ..opencode_plugin::pipe::Config::new(bun)
        };
        let root = opencode_util::temp::tempdir().expect("plugin root");
        let external = opencode_tui::plugins::host::External {
            config_dir: root.path().join("config"),
            cwd: root.path().to_path_buf(),
        };
        opencode_tui::plugins::host::external_with(&tui, external, Some(config));
        root
    });
    let ide = recording.ide.as_ref().map(|_| ide::Ide::start());
    let zed = recording.zed.as_ref().map(|zed| {
        let directory = opencode_util::temp::tempdir().expect("zed directory");
        let db = directory.path().join("db.sqlite");
        opencode_tui::prompt::editor_context::zed::exec(&db, &zed.sql).expect("zed database");
        (directory, db)
    });
    if ide.is_some() || zed.is_some() {
        opencode_tui::prompt::editor_context::start(
            &tui,
            opencode_tui::prompt::editor_context::Source {
                port: ide.as_ref().map(|ide| ide.port),
                zed_terminal: zed.is_some(),
                zed_db: zed.iter().map(|(_, db)| db.clone()).collect(),
                ..Default::default()
            },
        );
    }
    let sockets = Arc::new(Sockets::new(recording));
    tui.terminals.set_connector(sockets.clone());

    // Wait for plugin registration before replaying keys. The recorder's first frame already has the plugin's commands.
    let starting = || {
        tui.plugins.entries().iter().any(|entry| match &entry.status {
            opencode_plugin::Status::Skipped(reason) => {
                #[cfg(script)]
                let script = reason == opencode_plugin::script::STARTING;
                #[cfg(not(script))]
                let script = false;
                script || reason == opencode_plugin::loader::STARTING
            }
            _ => false,
        })
    };
    app.wait_until(Duration::from_secs(20), || !starting());
    #[cfg(feature = "ts")]
    if let Some(scripts) = tui.plugins.scripts.borrow().clone() {
        crate::plugin_pipe::settle_app(&app, &tui, &scripts);
    }
    let mut passed = true;
    let mut report = String::new();
    for (index, step) in recording.steps.iter().enumerate() {
        sockets.step.store(index, Ordering::SeqCst);
        match step {
            Step::Keys { keys } => keys.iter().for_each(|key| app.press(key)),
            Step::Type { text } => app.type_text(text),
            Step::Paste { paste } => app.paste(paste),
            Step::Click { click } => app.click(click[0], click[1]),
            Step::RightClick { right_click: [x, y] } => {
                app.mouse(MouseEventKind::Down(MouseButton::Right), *x, *y);
                app.mouse(MouseEventKind::Up(MouseButton::Right), *x, *y);
            }
            Step::Hover { hover: [x, y] } => {
                app.render();
                app.hover(*x, *y);
            }
            Step::Event { event } => memory.emit(event),
            Step::Release { release } => memory.release(release),
            Step::Wait { wait } => {
                app.wait_until(Duration::from_millis(*wait), || false);
                app.advance(Duration::from_millis(*wait));
            }
            Step::Drag { drag: [from, to] } => {
                app.render();
                app.drag((from[0], from[1]), (to[0], to[1]));
            }
            Step::Ide { ide: message } => {
                let ide = ide.as_ref().expect("an ide step needs `ide` in the scenario");
                app.wait_until(UNTIL, || ide.initialized());
                ide.send(message);
            }
            Step::Pty { .. } => {}
            Step::Checkpoint(checkpoint) => {
                pad();
                let checkpoint = &with_allowance(checkpoint, allowed);
                let compare = |capture: Fixture| {
                    app::compare_checkpoint(&footer_masked(checkpoint, &recording.scenario, &tui, &capture), capture)
                };
                let capture = settle(&app, &|| memory.in_flight(), checkpoint.until.as_deref(), |capture| {
                    compare(capture.clone()).is_ok_and(|result| {
                        result.comparison.is_equal() || app::allows(&checkpoint.deviation, &result.comparison)
                    })
                });
                let result = match compare(capture) {
                    Ok(result) => result,
                    Err(error) => {
                        passed = false;
                        let _ = writeln!(report, "  {}: {error}", checkpoint.checkpoint);
                        continue;
                    }
                };
                let files: Vec<String> = checkpoint.deviation.iter().map(|entry| entry.file.clone()).collect();
                let allowed = app::allows(&checkpoint.deviation, &result.comparison);
                let (ok, line) = verdict(result.comparison.is_equal(), allowed, &files);
                passed &= ok;
                if result.comparison.is_equal() {
                    let _ = writeln!(report, "  checkpoint {}: {line}", checkpoint.checkpoint);
                    continue;
                }
                let path = std::env::temp_dir().join("opencode-parity").join(format!("{}.json", checkpoint.fixture));
                let written = path
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| std::fs::write(&path, &result.actual));
                let full = result.comparison.to_string();
                let summary = full.lines().next().unwrap_or_default();
                let _ = writeln!(report, "  checkpoint {}: {summary}; {line}", checkpoint.checkpoint);
                // An allowed difference prints its summary only, unless PARITY_VERBOSE is set.
                if !ok || std::env::var_os("PARITY_VERBOSE").is_some() {
                    let _ = writeln!(report, "{}", indent(&full));
                }
                if written.is_ok() {
                    let _ = writeln!(report, "    actual cells: {}", path.display());
                }
            }
        }
    }

    // A key can start a write after its last checkpoint. Wait for the recorded number of writes before comparing.
    let writes = || memory.requests().iter().filter(|logged| !app::is_read(&logged.method, &logged.path)).count();
    let deadline = Instant::now() + SETTLE;
    while !(memory.in_flight() == 0 && writes() >= recording.requests.writes.len()) && Instant::now() < deadline {
        app.wait_until(Duration::from_millis(25), || false);
        app.advance(Duration::from_millis(25));
    }
    let log = memory.requests();
    let all: Vec<Sent> = log.iter().map(sent).collect();
    let unmatched: Vec<Sent> = log.iter().filter(|logged| logged.unmatched).map(sent).collect();
    let requests = app::compare_requests(recording, &all, &unmatched);
    let deviation: Vec<String> = recording.deviation.iter().cloned().collect();
    let (ok, line) = verdict(requests.is_equal(), !deviation.is_empty(), &deviation);
    passed &= ok;
    let _ = writeln!(report, "  requests: {line}");
    if let Some(writes) = &requests.writes_differ {
        let _ = writeln!(report, "{}", indent(writes));
    }
    for request in &requests.unmatched {
        let _ = writeln!(report, "    missing from the recording: {request}");
    }
    if !requests.not_sent.is_empty() {
        let _ = writeln!(
            report,
            "    TS reads the Rust TUI does not send ({}): {}",
            requests.not_sent.len(),
            requests.not_sent.join(", ")
        );
    }
    if let (Some(expected), Some(ide)) = (&recording.ide, &ide) {
        let (ok, line) = verdict(handshake(expected) == handshake(&ide.received.lock().unwrap()), false, &[]);
        passed &= ok;
        let _ = writeln!(report, "  ide: {line}");
    }
    if !recording.sockets.is_empty() {
        let opened = sockets.opened.lock().unwrap().clone();
        let sent: Vec<Vec<Vec<u8>>> = sockets.sent.iter().map(|frames| frames.lock().unwrap().clone()).collect();
        match app::compare_sockets(recording, &opened, &sent) {
            Ok(()) => {
                let _ = writeln!(report, "  sockets: equal");
            }
            Err(differences) => {
                passed = false;
                let _ = writeln!(report, "  sockets: differ\n{}", indent(&differences));
            }
        }
    }
    // A plugin that failed says why, which the frames only show as its toast.
    for entry in tui.plugins.entries() {
        if let opencode_plugin::Status::Failed(error) = &entry.status {
            let _ = writeln!(report, "  plugin {} failed: {error}", entry.id);
        }
    }
    drop(tui);
    (passed, report)
}

/// Whether a recording keeps the row under the route, and the cells each of its checkpoints may differ by
/// (Q01-quiet-chrome), for the screens that row does not fit.
fn fit(scenario: &str) -> (bool, usize) {
    match scenario {
        // Below 44 columns TypeScript hides the home footer and its blank row too (home/footer.tsx).
        "E.1/home-narrow" => (false, 0),
        // The terminal's PTY gets the whole height; the session's prompt sits a row lower (`footer_masked`).
        "E.13a/terminal" => (false, 0),
        // A plugin's line under the home footer keeps its place, and the footer's row sits a row lower.
        "P.1/slot" | "P.1/p0a-composer" | "P.1/p0a-dialogs" | "P.8/select-search" => (false, 8),
        // The fullscreen diff viewer fills the screen in TypeScript; in the shorter route its help sits a row higher.
        "E.15a/viewer" => (true, 12),
        _ => (true, 0),
    }
}

fn with_allowance(checkpoint: &app::Checkpoint, cells: usize) -> app::Checkpoint {
    let mut checkpoint = checkpoint.clone();
    if cells > 0 {
        let file = "Q01-quiet-chrome".to_owned();
        checkpoint.deviation.push(app::Deviation { file, cells, style_only: false });
    }
    checkpoint
}

/// In a session, the checkpoint without the footer's row, which differs by design, and the row under it
/// (Q01-quiet-chrome). E.13a/terminal runs without the row under the route, so its prompt's five rows sit a row lower
/// too: it leaves those out as well, over the session column only, the whole width or the half the terminal leaves.
fn footer_masked(
    checkpoint: &app::Checkpoint,
    scenario: &str,
    tui: &opencode_tui::Tui,
    capture: &Fixture,
) -> app::Checkpoint {
    let mut checkpoint = checkpoint.clone();
    if matches!(*tui.route(), Route::Session { .. }) {
        let (width, height) = match (scenario, checkpoint.checkpoint.as_str()) {
            ("E.13a/terminal", "session" | "closed") => (capture.width, 7),
            ("E.13a/terminal", _) => (50, 7),
            _ => (capture.width, 2),
        };
        checkpoint.masks.push(app::Mask::Rect {
            x: 0,
            y: capture.height.saturating_sub(height),
            width,
            height,
            reason: "the footer differs by design (Q01-quiet-chrome)".to_owned(),
        });
    }
    checkpoint
}

/// Deduplicate IDE messages and omit request IDs: reconnects can repeat the handshake.
fn handshake(messages: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut unique: Vec<serde_json::Value> = Vec::new();
    for message in messages {
        let mut message = message.clone();
        if let Some(object) = message.as_object_mut() {
            object.remove("id");
        }
        if !unique.contains(&message) {
            unique.push(message);
        }
    }
    unique
}

/// Replay PTY socket messages at their recorded steps once the client connects.
struct Sockets {
    recorded: Vec<app::SocketRecording>,
    step: Arc<AtomicUsize>,
    opened: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    sent: Vec<Arc<Mutex<Vec<Vec<u8>>>>>,
}

impl Sockets {
    fn new(recording: &Recording) -> Self {
        Self {
            recorded: recording.sockets.clone(),
            step: Arc::default(),
            opened: Mutex::default(),
            sent: recording.sockets.iter().map(|_| Arc::default()).collect(),
        }
    }
}

impl pty::Connector for Sockets {
    fn open(&self, url: url::Url) -> pty::BoxFuture<Result<pty::Socket, String>> {
        let query = url
            .query_pairs()
            .map(|(key, value)| {
                let value = if key == "attachment_id" { "<attachment>".to_owned() } else { value.into_owned() };
                (key.into_owned(), value)
            })
            .collect();
        let index = {
            let mut opened = self.opened.lock().unwrap();
            opened.push((url.path().to_owned(), query));
            opened.len() - 1
        };
        let Some(recorded) = self.recorded.get(index).cloned() else {
            return Box::pin(async { Err("no recorded socket".to_owned()) });
        };
        let (socket, mut remote) = pty::pair();
        let step = self.step.clone();
        let sent = self.sent[index].clone();
        Box::pin(async move {
            tokio::spawn(async move {
                for received in recorded.received {
                    while sent.lock().unwrap().len() < received.after {
                        let Some(frame) = remote.sent.recv().await else { return };
                        sent.lock().unwrap().push(frame);
                    }
                    while step.load(Ordering::SeqCst) < received.step {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    let message = match received.message {
                        app::SocketMessage::Text { text } => pty::Incoming::Text(text),
                        app::SocketMessage::Binary { binary } => pty::Incoming::Binary(
                            base64::engine::general_purpose::STANDARD.decode(binary).unwrap_or_default(),
                        ),
                        app::SocketMessage::Close { .. } => pty::Incoming::Closed,
                    };
                    if remote.deliver.send(message).await.is_err() {
                        return;
                    }
                }
                while let Some(frame) = remote.sent.recv().await {
                    sent.lock().unwrap().push(frame);
                }
            });
            Ok(socket)
        })
    }
}

fn slot_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        for path in [slot::HOME_FOOTER, slot::SESSION_COMPOSER_TOP] {
            let node = Node::column(vec![Node::text([Span::new(format!("slot plugin: {path}"))]).fg("text.muted")]);
            setup.slot(Placement::append(path), move |_, _, _| Render::Show(node.clone().padding(2, 0)));
        }
        Ok(())
    }
    abi::Plugin { id: "parity.slot", setup }
}

fn app_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        let node = Node::column(vec![Node::text([Span::new("app plugin: app")]).fg("text.muted")]);
        setup.slot(Placement::append(slot::APP), move |_, _, _| Render::Show(node.clone().padding(2, 0)));
        Ok(())
    }
    abi::Plugin { id: "parity.app", setup }
}

/// Render a label and the lines of each claimed fence.
fn fence_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        setup.claim(abi::claim::Claim::fence("parity", |_, part| {
            let abi::claim::Part::Fence(fence) = part else { return None };
            let lines = fence.code.lines().filter(|line| !line.is_empty()).map(|line| format!("fence plugin: {line}"));
            Some(abi::v2::Node::text([Span::new(lines.collect::<Vec<_>>().join("\n"))]).fg("text.muted"))
        }));
        Ok(())
    }
    abi::Plugin { id: "parity.fence", setup }
}

fn p0a_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        let command = |name: &str, key: Option<&str>| abi::Command::new(name).maybe(key, abi::Command::keybind);
        let then = |name: &str| abi::Action::command(name);
        setup.command(command("parity.p0a.confirm", Some("f6")), move |host, _| {
            host.dialog(abi::Dialog::Confirm(abi::Confirm {
                size: None,
                centered: false,
                title: "Delete the draft?".to_owned(),
                message: "It cannot be undone.".to_owned(),
                label: abi::ConfirmLabel { confirm: Some("delete".to_owned()), cancel: Some("keep".to_owned()) },
                action: then("parity.p0a.answered"),
            }));
        });
        setup.command(command("parity.p0a.answered", None), |host, input| {
            host.toast(abi::Toast::new(abi::Variant::Info, format!("answered {}", input.unwrap_or_default())));
        });
        setup.command(command("parity.p0a.alert", Some("f7")), move |host, _| {
            host.dialog(abi::Dialog::Alert(abi::Alert {
                size: None,
                centered: false,
                title: "Heads up".to_owned(),
                message: "The plugin says hello.".to_owned(),
                action: Some(then("parity.p0a.closed")),
            }));
        });
        setup.command(command("parity.p0a.closed", None), |host, _| {
            host.toast(abi::Toast::new(abi::Variant::Info, "alert closed"));
        });
        setup.command(command("parity.p0a.insert", Some("f8")), |host, _| {
            host.edit_composer(abi::ComposerEdit::Insert { text: "inserted".to_owned() });
        });
        setup.command(command("parity.p0a.set", Some("f9")), |host, _| {
            host.edit_composer(abi::ComposerEdit::Set { text: "set by the plugin".to_owned() });
        });
        setup.slot(Placement::append(slot::HOME_FOOTER), |_, _, _| Render::Show(crate::plugin_p0a::probe::styled()));
        Ok(())
    }
    abi::Plugin { id: "parity.p0a", setup }
}

/// Append a line showing the plugin's host reads.
fn p0b_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        setup.slot(Placement::append(slot::APP), |read, input, _| {
            let line = [
                format!("p0b: w{}", input.width),
                format!("tabs {} {}", read.tabs_enabled(), read.tabs().len()),
                format!("keys {}", read.shortcuts("command.palette.show").join(",")),
                format!("variants {}", read.variants().len()),
                format!("pending {}", read.keymap_pending().len()),
            ]
            .join(" ");
            let node = Node::column(vec![Node::text([Span::new(line)]).fg("text.muted")]);
            Render::Show(node.padding(2, 0))
        });
        setup.sized(Placement::append(slot::APP));
        Ok(())
    }
    abi::Plugin { id: "parity.p0b", setup }
}

fn fence_margin_plugin() -> abi::Plugin {
    fn setup(setup: &mut abi::Setup) -> Result<(), String> {
        setup.code_block("parity", |_, fence| abi::Fenced::Lines {
            lines: vec![vec![Span::new(format!("fence: {}", fence.code))]],
            fg: Some(abi::Color::Rgba(abi::Rgba::new(255, 255, 255, 255))),
            drag: false,
        });
        Ok(())
    }
    abi::Plugin { id: "parity.fence-margin", setup }
}

/// The scenario's config with each local `./plugins/<dir>` entry made absolute, for the JS host.
#[cfg(feature = "ts")]
fn npm_config(config: &serde_json::Value) -> String {
    let parity = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("parity");
    let mut config = config.clone();
    let entries = config.get_mut("plugins").and_then(serde_json::Value::as_array_mut).into_iter().flatten();
    for entry in entries {
        let target = match entry {
            serde_json::Value::String(target) => target,
            serde_json::Value::Object(map) => match map.get_mut("package") {
                Some(serde_json::Value::String(target)) => target,
                _ => continue,
            },
            _ => continue,
        };
        if target.starts_with("./plugins/") {
            let local = target.split('/').skip(1).fold(parity.clone(), |path, part| path.join(part));
            *target = local.to_string_lossy().into_owned();
        }
    }
    config.to_string()
}

/// The scenario routes first, then each recorded read by its exact query, then by path alone. TS never reads what waits
/// at a location (O93-asks-by-location); nothing does unless the scenario says so.
fn routes(recording: &Recording) -> Vec<MemoryRoute> {
    let scenario = recording.routes.iter().map(|route| {
        let method = route.method.as_deref().unwrap_or("GET");
        let status = route
            .status
            .unwrap_or(if route.json.is_some() || route.body.is_some() || route.base64.is_some() { 200 } else { 204 });
        let served = match (&route.json, &route.body) {
            (Some(json), _) => MemoryRoute::json(method, &route.path, status, json),
            (None, None) if let Some(bytes) = &route.base64 => MemoryRoute::body(
                method,
                &route.path,
                status,
                Some(route.headers.get("content-type").map_or("application/octet-stream", String::as_str)),
                base64::engine::general_purpose::STANDARD.decode(bytes).expect("a base64 route body"),
            ),
            (None, Some(body)) => MemoryRoute::body(
                method,
                &route.path,
                status,
                Some(route.headers.get("content-type").map_or("text/plain", String::as_str)),
                body.clone(),
            ),
            (None, None) => MemoryRoute::body(method, &route.path, status, None, ""),
        };
        let served = match &route.query {
            Some(query) => served.with_query(query.clone()),
            None => served,
        };
        if route.hold { served.held() } else { served }
    });
    let recorded = |entry: &app::Exchange| match (&entry.json, &entry.text) {
        (Some(json), _) => MemoryRoute::json(&entry.method, &entry.path, entry.status, json),
        (None, text) => MemoryRoute::body(
            &entry.method,
            &entry.path,
            entry.status,
            entry.content_type.as_deref(),
            text.clone().unwrap_or_default(),
        ),
    };
    let exchanges = || recording.requests.reads.iter().chain(&recording.requests.writes);
    scenario
        .chain(exchanges().map(|entry| recorded(entry).with_query(entry.query.clone())))
        .chain(exchanges().map(recorded))
        .chain([MemoryRoute::json(
            "GET",
            "/api/permission/request",
            200,
            &support::list(&recording.directory, serde_json::json!([])),
        )])
        .collect()
}

/// Wait for readiness, idle requests, and matching cells across two renders. Retry with a bounded deadline.
pub(crate) fn settle(
    app: &TestApp,
    in_flight: &dyn Fn() -> usize,
    until: Option<&str>,
    expected: impl Fn(&Fixture) -> bool,
) -> Fixture {
    if let Some(until) = until {
        app.wait_until(UNTIL, || in_flight() == 0 && app.text().contains(until));
    }
    let deadline = Instant::now() + SETTLE;
    let mut previous = None;
    loop {
        app.wait_until(Duration::from_millis(25), || false);
        app.advance(Duration::from_millis(25));
        let capture = Fixture::from_capture(&app.render());
        let still = in_flight() == 0 && previous.as_ref() == Some(&capture);
        if still && expected(&capture) || Instant::now() >= deadline {
            return capture;
        }
        previous = Some(capture);
    }
}

fn verdict(equal: bool, allowed: bool, deviation: &[String]) -> (bool, String) {
    let missing: Vec<&String> = deviation.iter().filter(|name| !app::deviation_exists(name)).collect();
    if !missing.is_empty() {
        return (false, format!("deviation files missing: {missing:?}"));
    }
    match (equal, deviation.is_empty(), allowed) {
        (true, true, _) => (true, "equal".to_owned()),
        (true, false, _) => (true, format!("equal; remove the deviations {deviation:?}")),
        (false, true, _) => (false, "differs".to_owned()),
        (false, false, true) => (true, format!("differs, allowed by {deviation:?}")),
        (false, false, false) => (false, format!("differs beyond {deviation:?}")),
    }
}

fn sent(logged: &opencode_api::memory::Logged) -> Sent {
    Sent {
        method: logged.method.clone(),
        path: logged.path.clone(),
        query: logged.query.clone(),
        body: logged.body.clone(),
    }
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}
