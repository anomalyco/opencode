use opencode_api::generated::{SessionID, SessionUpdateInput};
use opencode_store::target::{self, Prepared, TargetInput};
use opencode_util::error;
use serde_json::json;
use std::cell::Cell;
use std::io::{IsTerminal, Read};
use std::rc::Rc;
use tokio::sync::watch;

use super::Context;
use super::client::{Connected, connect_without_autostart};
use crate::args::{OutputFormat, RunArgs};

#[path = "../run/files.rs"]
mod files;

#[path = "../run/prompt.rs"]
mod prompt;
#[path = "../run/ui.rs"]
mod ui;

const PIPED_INPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

pub fn run(context: &Context, args: &RunArgs) -> error::Result<()> {
    let json = args.format == OutputFormat::Json;
    let exit = Rc::new(Cell::new(0u8));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    tokio::task::LocalSet::new().block_on(&runtime, async {
        // A one-off run uses the background service when it is already up, but never leaves a new one running.
        let server = match connect_without_autostart(context).await {
            Ok(server) => server,
            Err(error) => {
                log::error!("run could not resolve its server: {error:#}");
                return report(json, &exit, &error.to_string(), None);
            }
        };
        // SIGINT and SIGTERM abort the run, which cancels its Session and jobs before the process exits.
        let (abort, signal) = watch::channel(false);
        let (finished, wait) = std::sync::mpsc::channel::<()>();
        let _cancel = crate::signals::on_shutdown("cancel the run", move || {
            abort.send_replace(true);
            let _ = wait.recv();
        });
        if let Err(failure) = execute(args, &server, json, &exit, signal).await {
            report(json, &exit, &failure.message, failure.session.as_deref());
        }
        drop(server);
        drop(finished);
    });
    crate::signals::park_during_shutdown();
    match exit.get() {
        0 => Ok(()),
        code => Err(crate::output::Exit(code).into()),
    }
}

struct Failure {
    message: String,
    session: Option<String>,
}

impl<T: std::fmt::Display> From<T> for Failure {
    fn from(error: T) -> Self {
        Self { message: error.to_string(), session: None }
    }
}

async fn execute(
    args: &RunArgs,
    server: &Connected,
    json: bool,
    exit: &Rc<Cell<u8>>,
    mut signal: watch::Receiver<bool>,
) -> Result<(), Failure> {
    if args.fork && !args.continue_ && args.session.is_none() {
        return Err("--fork requires --continue or --session".into());
    }
    if args.worktree.is_some() && (args.continue_ || args.session.is_some()) {
        return Err("--worktree starts a new session and cannot be combined with --continue or --session".into());
    }
    let root = opencode_local::paths::current_dir()?;
    let directory = root.to_string_lossy().into_owned();
    let argument = Some(args.message.join(" ")).filter(|message| !message.is_empty());
    // With a message argument, stdin is extra context: a shell pipe is read in full, but the open, silent
    // stdin that spawn's default stdio gives a child must not hold the run.
    let piped = if std::io::stdin().is_terminal() {
        None
    } else if argument.is_some() {
        read_stdin_async(&mut signal, || read_stdin_if_ready(PIPED_INPUT_GRACE)).await?
    } else {
        read_stdin_async(&mut signal, || read_stdin().map(Some)).await?
    };
    if *signal.borrow() {
        return Ok(());
    }
    let message = merge_input(argument, piped).unwrap_or_default();
    if message.trim_matches(opencode_api::js::is_whitespace).is_empty() {
        return Err("You must provide a message".into());
    }
    let files = args.file.iter().map(|file| files::prepare(file, &root)).collect::<Result<Vec<_>, _>>()?;
    if *signal.borrow() {
        return Ok(());
    }

    let client = &server.client;
    let explicit = target::parse_model(args.model.as_deref())?;
    let worktree = match args.worktree() {
        None => None,
        Some(name) => {
            Some(target::create_worktree_location(client, Some(directory.clone()), name.map(str::to_owned)).await?)
        }
    };
    if let Some(worktree) = &worktree {
        let root = opencode_tui_ui::terminal_text(&worktree.root);
        ui::println(&[&format!("{}worktree {root}{}", ui::TEXT_DIM, ui::TEXT_NORMAL)]);
    }
    let target = target::resolve_session_target(
        client,
        TargetInput {
            directory: Some(worktree.map(|worktree| worktree.directory).unwrap_or(directory)),
            continue_latest: args.continue_,
            session: args.session.clone().map(SessionID),
            fork: args.fork,
            model: explicit,
            agent: args.agent.clone(),
            environment: server.is_service().then(opencode_store::environment::session_environment),
        },
        |next| async move { Ok(Prepared { model: next.model, agent: next.agent }) },
    )
    .await?;
    let session = target.session.id.0.clone();
    let failed = |error: String| Failure { message: error, session: Some(session.clone()) };
    // A fork is a new session, so it takes an explicit title and archive flag; a plain resume keeps its own.
    let fresh = !target.resume || args.fork;
    let title = match &args.title {
        Some(title) if fresh => Some(if title.is_empty() { default_title(&message) } else { title.clone() }),
        _ => None,
    };
    // Archive before the first prompt is admitted, so the run never reaches an inbox as working or finished.
    let archived = args.archived && fresh;
    if title.is_some() || archived {
        client
            .session_update(&SessionUpdateInput {
                session_id: target.session.id.clone(),
                title,
                archived: archived.then_some(true),
                ..Default::default()
            })
            .await
            .map_err(|error| error.error_message())?;
    }
    prompt::run(prompt::Input {
        client: client.clone(),
        session_id: session.clone(),
        directory: target.location.directory.0.clone(),
        message,
        files,
        agent: target.agent,
        model: target.model,
        thinking: args.thinking,
        json,
        auto: args.permissions.auto(),
        standalone: server.is_standalone(),
        signal,
        exit: exit.clone(),
    })
    .await
    .map_err(failed)
}

async fn read_stdin_async(
    signal: &mut watch::Receiver<bool>,
    read: impl FnOnce() -> std::io::Result<Option<String>> + Send + 'static,
) -> std::io::Result<Option<String>> {
    if *signal.borrow() {
        return Ok(None);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Plain OS thread rather than Tokio's blocking pool so runtime drop never stalls on an open stdin.
    std::thread::Builder::new().name("opencode-stdin".into()).spawn(move || {
        let _ = tx.send(read());
    })?;
    let aborted = async {
        if signal.wait_for(|aborted| *aborted).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        biased;
        _ = aborted => Ok(None),
        result = rx => match result {
            Ok(result) if !*signal.borrow() => result,
            _ => Ok(None),
        },
    }
}

fn read_stdin() -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `readStdinIfReady`: a shell pipe or redirected file is read in full, however slow its producer. Any other
/// stdin (the socket that spawn's default stdio gives a child) is read only if it has data or ends within
/// `grace`; otherwise it is left unread.
fn read_stdin_if_ready(grace: std::time::Duration) -> std::io::Result<Option<String>> {
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        use rustix::fs::{FileType, fstat};
        use rustix::io::Errno;
        let stdin = std::io::stdin();
        let kind = FileType::from_raw_mode(fstat(&stdin)?.st_mode);
        if !matches!(kind, FileType::Fifo | FileType::RegularFile) {
            let deadline = std::time::Instant::now() + grace;
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let timeout = Timespec { tv_sec: remaining.as_secs() as _, tv_nsec: remaining.subsec_nanos() as _ };
                match poll(&mut [PollFd::new(&stdin, PollFlags::IN)], Some(&timeout)) {
                    Ok(0) => return Ok(None),
                    Ok(_) => break,
                    Err(Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = grace;
    read_stdin().map(Some)
}

fn merge_input(message: Option<String>, piped: Option<String>) -> Option<String> {
    let piped = piped.filter(|piped| !piped.is_empty());
    match (message, piped) {
        (None, piped) => piped,
        (Some(message), None) => Some(message),
        (Some(message), Some(piped)) => Some(format!("{message}\n{piped}")),
    }
}

/// `--title ""`: the first 50 UTF-16 units of the message, and `...` when it is longer.
fn default_title(message: &str) -> String {
    let units: Vec<u16> = message.encode_utf16().collect();
    let head = String::from_utf16_lossy(&units[..units.len().min(50)]);
    if units.len() > 50 {
        return head + "...";
    }
    head
}

/// `reportRunError`: exit code 1, and the error as a line on stderr or a JSON event on stdout.
fn report(json: bool, exit: &Cell<u8>, message: &str, session: Option<&str>) {
    exit.set(1);
    if json {
        let line = json!({
            "type": "error",
            "timestamp": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as u64),
            "sessionID": session.unwrap_or_default(),
            "error": { "type": "unknown", "message": message },
        });
        let _ = crate::output::print(&(line.to_string() + "\n"));
        return;
    }
    ui::error(message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_stdin_async_cancels_when_aborted() {
        let (abort, mut signal) = watch::channel(false);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let reader = read_stdin_async(&mut signal, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            Ok(Some("late".into()))
        });
        let (result, _) = tokio::join!(reader, async {
            let _ = started_rx.await;
            abort.send_replace(true);
        });
        assert_eq!(result.unwrap(), None);
        drop(release_tx);

        // An already-aborted signal returns without invoking the reader.
        assert_eq!(read_stdin_async(&mut signal, || panic!("should not read")).await.unwrap(), None);

        let (_keep, mut active) = watch::channel(false);
        assert_eq!(read_stdin_async(&mut active, || Ok(Some("piped".into()))).await.unwrap().as_deref(), Some("piped"));
    }
}
