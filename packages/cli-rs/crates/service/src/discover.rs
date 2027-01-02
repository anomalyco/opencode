//! Looks first in `OPENCODE_CHANNEL`, then the client's default channel, then other registrations. Among scanned
//! services, prefer one owned by the resolved `opencode` binary; otherwise prefer the newest. Discovery never
//! modifies a registration or stops a service.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::join_all;
use opencode_api::transport::Transport;
use opencode_local::channel;
use opencode_local::paths::Paths;
use opencode_local::registration;
use opencode_util::path::realpath;

use crate::probe::{self, Decision, LocalService, REQUEST_TIMEOUT, State};
use crate::stop;
use crate::ts_command::TsCommand;

/// A service discovery found, and where it was registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub service: LocalService,
    pub file: PathBuf,
    /// The channel the file name stands for: `latest` for `service.json`, else the part after
    /// `service-` (a legacy file shows its hash).
    pub channel: String,
}

/// The live state of the service registered for a channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Running(String),
    Starting(u32),
    Unresponsive(u32),
    Failed(u32),
    Stopped,
}

impl fmt::Display for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Running(url) => formatter.write_str(url),
            Self::Starting(pid) => write!(formatter, "starting (pid {pid})"),
            Self::Unresponsive(pid) => write!(formatter, "unresponsive (pid {pid})"),
            Self::Failed(pid) => write!(formatter, "failed (pid {pid})"),
            Self::Stopped => formatter.write_str("stopped"),
        }
    }
}

/// Why no candidate was usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// Why the first registration that answered or timed out could not be used, if any (such as
    /// "Background service failed to start").
    pub reason: Option<String>,
    /// The first registration of a live service that is not ready yet: it answered that it is
    /// starting, or it did not answer in time. A client waits on it instead of starting a service
    /// beside it. When this is `None`, a `reason` is final: the service failed or is incompatible.
    pub pending: Option<PathBuf>,
}

/// Discovers a ready, compatible service. `env_channel` is `OPENCODE_CHANNEL`. Among the scanned
/// registrations it prefers the service of the TypeScript binary [`TsCommand::from_env`] resolves.
pub async fn discover(transport: &dyn Transport, paths: &Paths, env_channel: Option<&str>) -> Result<Found, Missing> {
    discover_with(transport, paths, env_channel, &Owner::optional(TsCommand::from_env().ok())).await
}

/// [`discover`], preferring the service `owner` runs among the scanned registrations.
pub async fn discover_with(
    transport: &dyn Transport,
    paths: &Paths,
    env_channel: Option<&str>,
    owner: &Owner,
) -> Result<Found, Missing> {
    let preferred = preferred(paths, env_channel);
    let mut missing = Missing { reason: None, pending: None };
    for file in &preferred {
        match usable(transport, file).await {
            Ok(found) => return Ok(found),
            Err(unusable) => missing.add(file, unusable),
        }
    }
    let scanned = scan(&paths.state, &preferred);
    // Probes run together so that unresponsive registrations cost one timeout, not one each.
    let results = join_all(scanned.iter().map(|file| usable(transport, file))).await;
    let mut ready = Vec::new();
    for (file, result) in scanned.iter().zip(results) {
        match result {
            Ok(found) => ready.push(found),
            Err(unusable) => missing.add(file, unusable),
        }
    }
    if ready.len() < 2 {
        return ready.pop().ok_or(missing);
    }
    Ok(owner.pick(ready).await)
}

/// Reports the state of the service registered in `file` without starting one.
pub async fn status(transport: &dyn Transport, file: &Path, timeout: Duration) -> Status {
    let Some(registration) = registration::read(file) else { return Status::Stopped };
    let probe = probe::probe(transport, &registration, timeout).await;
    let service = probe.service.as_ref();
    if let Some(service) = service {
        if service.state == State::Ready && service.compatible {
            return Status::Running(service.endpoint.url.clone());
        }
        if service.state == State::Waiting && service.compatible {
            return Status::Starting(registration.pid);
        }
    }
    if probe.timed_out && stop::running(registration.pid) {
        return Status::Unresponsive(registration.pid);
    }
    if service.is_some_and(|service| service.state == State::Failed || !service.compatible) {
        return Status::Failed(registration.pid);
    }
    Status::Stopped
}

/// Identifies the server binary by executable path, falling back to its reported version when no process matches.
pub struct Owner {
    command: Option<TsCommand>,
    process_executable: Box<dyn Fn(u32) -> Option<PathBuf> + Send + Sync>,
}

impl Owner {
    pub fn new(command: TsCommand) -> Self {
        Self::with_lookup(command, process_executable)
    }

    /// Like [`Owner::new`], leaving no preferred owner when no companion binary could be resolved.
    pub fn optional(command: Option<TsCommand>) -> Self {
        Self { command, process_executable: Box::new(process_executable) }
    }

    /// `lookup` gives the executable a process runs, as [`process_executable`] does.
    pub fn with_lookup(command: TsCommand, lookup: impl Fn(u32) -> Option<PathBuf> + Send + Sync + 'static) -> Self {
        Self { command: Some(command), process_executable: Box::new(lookup) }
    }

    // The first of `ready` (newest first, at least two) that this binary runs, else the newest.
    async fn pick(&self, mut ready: Vec<Found>) -> Found {
        let index = match self.position_by_executable(&ready) {
            Some(index) => Some(index),
            None => self.position_by_version(&ready).await,
        };
        if let (Some(index), Some(command)) = (index, &self.command) {
            log::info!("service discovery prefers {} run by {:?}", ready[index].file.display(), command.program);
        }
        ready.swap_remove(index.unwrap_or(0))
    }

    fn position_by_executable(&self, ready: &[Found]) -> Option<usize> {
        let executable = resolve(&self.command.as_ref()?.program)?;
        ready.iter().position(|found| {
            (self.process_executable)(found.service.registration.pid).is_some_and(|path| path == executable)
        })
    }

    async fn position_by_version(&self, ready: &[Found]) -> Option<usize> {
        let version = binary_version(self.command.as_ref()?).await?;
        ready.iter().position(|found| found.service.version.as_deref() == Some(version.as_str()))
    }
}

/// Whether process `pid` runs the executable `command` starts. `false` when either is unknown, when `command` passes
/// leading arguments to an interpreter, which runs other programs too, or when the file at that path has been replaced
/// since the process started it (an upgrade).
pub fn runs(command: &TsCommand, pid: u32) -> bool {
    command.args.is_empty()
        && resolve(&command.program).is_some_and(|executable| {
            process_executable(pid).as_ref() == Some(&executable) && same_file(pid, &executable)
        })
}

// Whether process `pid` still runs the file at `executable`: Linux's `/proc/<pid>/exe` keeps the path of a replaced
// file, and opens the file the process runs.
#[cfg(target_os = "linux")]
fn same_file(pid: u32, executable: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(running), Ok(file)) = (std::fs::metadata(format!("/proc/{pid}/exe")), std::fs::metadata(executable)) else {
        return false;
    };
    (running.dev(), running.ino()) == (file.dev(), file.ino())
}

#[cfg(not(target_os = "linux"))]
fn same_file(_: u32, _: &Path) -> bool {
    true
}

/// Whether a service of version `running` is older than the server binary's `bundled`. Releases order by
/// `major.minor.patch`, and `0.0.0-dev-<n>[.<m>]` builds order numerically by run and attempt. Other builds (such as
/// `local`) and cross-kind pairs have no order: neither is older.
pub fn older(running: &str, bundled: &str) -> bool {
    let release = |version: &str| {
        let mut parts = version.split(['-', '+']).next()?.split('.').map(|part| part.parse::<u64>().ok());
        let release = [parts.next()??, parts.next()??, parts.next()??];
        (parts.next().is_none() && release != [0, 0, 0]).then_some(release)
    };
    let dev = |version: &str| {
        let rest = version.strip_prefix("0.0.0-dev-")?;
        let digits = |part: &str| {
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse::<u64>().ok()).flatten()
        };
        match rest.split_once('.') {
            Some((run, attempt)) => Some((digits(run)?, digits(attempt)?)),
            None => Some((digits(rest)?, 0)),
        }
    };
    matches!((release(running), release(bundled)), (Some(running), Some(bundled)) if running < bundled)
        || matches!((dev(running), dev(bundled)), (Some(running), Some(bundled)) if running < bundled)
}

/// The version in the `opencode.version` a release archive ships beside its server, which spares starting the server to
/// ask, as Desktop's `opencode-cli.version` does.
pub fn shipped_version(ts: &TsCommand) -> Option<String> {
    let program = Path::new(&ts.program);
    let file = (ts.args.is_empty() && program.is_absolute()).then(|| program.with_file_name("opencode.version"))?;
    Some(std::fs::read_to_string(file).ok()?.trim().to_owned()).filter(|version| !version.is_empty())
}

/// [`shipped_version`], else what `<binary> --version` prints: `opencode v1.2.3` gives `1.2.3`, as Desktop's
/// `parseCliVersion` reads it, and a bare version stays. `None` when it does not run or print within the probe timeout.
pub async fn binary_version(ts: &TsCommand) -> Option<String> {
    if let Some(version) = shipped_version(ts) {
        return Some(version);
    }
    let mut command = tokio::process::Command::new(&ts.program);
    command
        .args(&ts.args)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(REQUEST_TIMEOUT, command.output()).await.ok()?.ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    let version = text.rsplit_once(" v").map_or(text, |(_, version)| version);
    (output.status.success() && !version.is_empty()).then(|| version.to_owned())
}

/// The executable process `pid` runs, real as `resolve` makes it; the image path when it cannot be
/// canonicalized. `None` when the process cannot be opened.
#[cfg(windows)]
pub fn process_executable(pid: u32) -> Option<PathBuf> {
    let image = opencode_util::win::process_image(pid).ok()?;
    Some(realpath(&image).unwrap_or(image))
}

/// The executable process `pid` runs, with symlinks resolved. A binary replaced since it started
/// keeps its path. `None` where the platform does not tell (only Linux and Windows do here).
#[cfg(not(windows))]
pub fn process_executable(pid: u32) -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let text = link.to_str()?;
    Some(PathBuf::from(text.strip_suffix(" (deleted)").unwrap_or(text)))
}

// `program` as `Command` would find it (a path, else on `PATH`), with symlinks resolved.
fn resolve(program: &std::ffi::OsStr) -> Option<PathBuf> {
    let program = Path::new(program);
    if program.components().count() > 1 {
        return realpath(program);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| realpath(&candidate))
}

impl Missing {
    fn add(&mut self, file: &Path, unusable: Unusable) {
        let reason = match unusable {
            Unusable::Gone => return,
            Unusable::Pending(reason) => {
                self.pending.get_or_insert_with(|| file.to_owned());
                reason
            }
            Unusable::Failed(reason) => reason,
        };
        self.reason.get_or_insert(reason);
    }
}

/// The registration files of `OPENCODE_CHANNEL` and of the default channel, without duplicates.
pub fn preferred(paths: &Paths, env_channel: Option<&str>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = env_channel
        .filter(|channel| !channel.is_empty())
        .into_iter()
        .chain([channel::DEFAULT])
        .map(|channel| registration::Files::new(paths, channel).file)
        .collect();
    files.dedup();
    files
}

/// Every `service*.json` in `state` not in `skip`, newest first.
pub fn scan(state: &Path, skip: &[PathBuf]) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(state) else { return Vec::new() };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("service") && name.ends_with(".json")
        })
        .filter(|entry| !skip.contains(&entry.path()))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((metadata.modified().ok()?, entry.path()))
        })
        .collect();
    files.sort_by(|left, right| right.cmp(left));
    files.into_iter().map(|(_, file)| file).collect()
}

/// The channel a registration file name stands for.
pub fn channel_of(file: &Path) -> String {
    let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    match name.strip_prefix("service-").and_then(|rest| rest.strip_suffix(".json")) {
        Some(channel) => channel.to_owned(),
        None => "latest".to_owned(),
    }
}

// Why a registration is not usable.
enum Unusable {
    /// No registration, or no process answers for it.
    Gone,
    /// Starting, or registered and not answering in time.
    Pending(String),
    /// Failed to start, or incompatible.
    Failed(String),
}

// The service registered in `file` when it is ready and compatible.
async fn usable(transport: &dyn Transport, file: &Path) -> Result<Found, Unusable> {
    let registration = registration::read(file).ok_or(Unusable::Gone)?;
    let probe = probe::probe(transport, &registration, REQUEST_TIMEOUT).await;
    if probe.timed_out {
        return Err(Unusable::Pending(format!("Background service at {} is not responding", registration.url)));
    }
    let service = probe.service.ok_or(Unusable::Gone)?;
    match probe::decide(&service, None) {
        Decision::Reuse => Ok(Found { service, file: file.to_owned(), channel: channel_of(file) }),
        Decision::Wait => {
            Err(Unusable::Pending(format!("Background service at {} is still starting", service.endpoint.url)))
        }
        Decision::Fail(reason) => Err(Unusable::Failed(reason)),
        Decision::Replace { .. } => unreachable!("no version requirement"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Reply, Server};
    use std::ffi::OsString;
    use std::time::{Duration, SystemTime};

    fn paths(root: &Path) -> Paths {
        let state = root.join("state").into_os_string();
        let paths = Paths::from_vars(|name| match name {
            "HOME" => Some(OsString::from(root)),
            "XDG_STATE_HOME" => Some(state.clone()),
            _ => None,
        })
        .unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        paths
    }

    // Releases are in order by number, a prerelease with its release; any other build is in no order with anything.
    #[test]
    fn older_orders_releases_and_nothing_else() {
        let releases = ["1.18.35", "2.4.5", "2.4.10", "2.10.0"];
        for (i, a) in releases.iter().enumerate() {
            for (j, b) in releases.iter().enumerate() {
                assert_eq!(older(a, b), i < j, "{a} {b}");
            }
            for other in ["local", "", "2.4", "0.0.0-dev-1413", "0.0.0-beta-19507"] {
                assert!(!older(a, other) && !older(other, a), "{a} {other}");
            }
        }
        assert!(!older("2.4.5-next.1", "2.4.5") && older("2.4.4", "2.4.5-next.1"));
    }

    // Writes a registration for `port` with pid `port`, `age` seconds old.
    fn register(paths: &Paths, name: &str, port: u16, age: u64) {
        let file = paths.state.join(name);
        std::fs::write(&file, format!(r#"{{"url":"http://127.0.0.1:{port}","pid":{port},"password":"p"}}"#)).unwrap();
        let time = SystemTime::now() - Duration::from_secs(age);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
    }

    fn ready(port: u16) -> (String, Reply) {
        let body = format!(r#"{{"version":"1.0.0","pid":{port}}}"#).leak();
        (format!("http://127.0.0.1:{port}/api/info"), Reply::json(200, body))
    }

    #[cfg(windows)]
    #[test]
    fn process_executable_matches_resolve() {
        let exe = std::env::current_exe().unwrap();
        let found = process_executable(std::process::id()).unwrap();
        assert_eq!(Some(&found), resolve(exe.as_os_str()).as_ref());
        assert!(!found.to_string_lossy().starts_with(r"\\?\"), "{}", found.display());
        assert_eq!(process_executable(u32::MAX - 2), None);
    }

    fn server(replies: impl IntoIterator<Item = (String, Reply)>) -> Server {
        replies.into_iter().fold(Server::default(), |server, (url, reply)| server.reply(&url, reply))
    }

    // No TypeScript binary: the newest answering registration wins.
    async fn found(server: &Server, paths: &Paths, env: Option<&str>) -> Result<String, Missing> {
        let owner = Owner::new(TsCommand::new("/nonexistent/opencode"));
        discover_with(server, paths, env, &owner).await.map(|found| found.channel)
    }

    // Every process runs some other binary.
    #[cfg(unix)]
    fn fake_proc(_: u32) -> Option<PathBuf> {
        Some(PathBuf::from("/other/opencode2"))
    }

    #[cfg(unix)]
    fn versioned(port: u16, version: &'static str) -> (String, Reply) {
        let body = format!(r#"{{"version":"{version}","pid":{port}}}"#).leak();
        (format!("http://127.0.0.1:{port}/api/info"), Reply::json(200, body))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prefers_the_service_the_typescript_binary_runs() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        // The TS binary is reached through a symlink, as `~/.local/bin/opencode` may be.
        let ts = dir.path().join("ts-real");
        std::fs::write(&ts, "").unwrap();
        std::os::unix::fs::symlink(&ts, dir.path().join("opencode")).unwrap();
        register(&paths, "service-v2.json", 1001, 0);
        register(&paths, "service-oc-next.json", 2002, 100);
        register(&paths, "service-oc-old.json", 2003, 200);
        let live = server([ready(1001), ready(2002), ready(2003)]);
        let real = std::fs::canonicalize(&ts).unwrap();
        let lookup = move |pid| (pid >= 2000).then(|| real.clone());
        let owner = Owner::with_lookup(TsCommand::new(dir.path().join("opencode")), lookup);
        let found = discover_with(&live, &paths, None, &owner).await.unwrap();
        assert_eq!(found.channel, "oc-next");
        // A preferred channel still wins over the TS binary's service.
        let default = channel::filename(channel::DEFAULT);
        register(&paths, &default, 1004, 300);
        let live = server([ready(1001), ready(2002), ready(1004)]);
        assert_eq!(discover_with(&live, &paths, None, &owner).await.unwrap().channel, channel_of(Path::new(&default)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_match_takes_the_newest_and_a_version_match_decides_without_an_executable() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        register(&paths, "service-v2.json", 1001, 0);
        register(&paths, "service-oc-next.json", 1002, 100);
        let live = server([versioned(1001, "0.0.0-v2"), versioned(1002, "1.2.3")]);
        // A binary that prints `version` for `--version`.
        let printing = |version: &str| {
            let mut command = TsCommand::new("sh");
            command.args = vec!["-c".into(), format!("echo {version}").into(), "sh".into()];
            command
        };
        let owner = Owner::with_lookup(printing("9.9.9"), fake_proc);
        assert_eq!(discover_with(&live, &paths, None, &owner).await.unwrap().channel, "v2");
        let owner = Owner::with_lookup(printing("1.2.3"), fake_proc);
        assert_eq!(discover_with(&live, &paths, None, &owner).await.unwrap().channel, "oc-next");
        // As the TS binary prints it (the bundled binary on macOS, whose executable is unknown).
        let owner = Owner::with_lookup(printing("opencode v1.2.3"), fake_proc);
        assert_eq!(discover_with(&live, &paths, None, &owner).await.unwrap().channel, "oc-next");
        // One answering registration is taken without asking the binary.
        let owner = Owner::with_lookup(TsCommand::new("sh"), |_| panic!("looked up"));
        let one = server([versioned(1002, "1.2.3")]);
        assert_eq!(discover_with(&one, &paths, None, &owner).await.unwrap().channel, "oc-next");
    }

    #[tokio::test]
    async fn prefers_the_env_channel_then_the_default_channel() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let default = channel::filename(channel::DEFAULT);
        register(&paths, &default, 1001, 50);
        register(&paths, "service-oc-x.json", 1002, 100);
        register(&paths, "service-oc-new.json", 1003, 0);
        if default != "service.json" {
            register(&paths, "service.json", 1004, 50);
        }
        let all = server([ready(1001), ready(1002), ready(1003), ready(1004)]);
        assert_eq!(found(&all, &paths, Some("oc-x")).await.unwrap(), "oc-x");
        assert_eq!(found(&all, &paths, None).await.unwrap(), channel_of(Path::new(&default)));
        // `dev` shares `service.json`.
        assert_eq!(found(&all, &paths, Some("dev")).await.unwrap(), "latest");
    }

    #[tokio::test]
    async fn falls_back_to_the_newest_answering_registration() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        register(&paths, "service.json", 1001, 0);
        register(&paths, "service-oc-old.json", 1002, 200);
        register(&paths, "service-oc-dead.json", 1003, 10);
        register(&paths, "service-oc-mid.json", 1004, 100);
        std::fs::write(paths.state.join("service.json.identity"), "{}").unwrap();
        std::fs::write(paths.state.join("service-oc-bad.json"), "{").unwrap();
        let live = server([ready(1002), ready(1004)]);
        assert_eq!(found(&live, &paths, Some("oc-gone")).await.unwrap(), "oc-mid");
        // The scan probes the dead and newer registration too, but takes the newest that answered.
        let probed: Vec<String> = live.requests().into_iter().map(|(url, _)| url).collect();
        assert!(probed.contains(&"http://127.0.0.1:1003/api/info".to_owned()));
    }

    #[tokio::test]
    async fn reports_why_an_answering_service_was_not_used() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        assert_eq!(found(&Server::default(), &paths, None).await, Err(Missing { reason: None, pending: None }));
        register(&paths, "service.json", 1001, 0);
        let failed = server([(
            "http://127.0.0.1:1001/api/info".to_owned(),
            Reply::json(500, r#"{"version":"1.0.0","pid":1001}"#),
        )]);
        assert_eq!(
            found(&failed, &paths, None).await,
            Err(Missing { reason: Some("Background service failed to start".to_owned()), pending: None })
        );
    }

    // Paused time: the hanging probe times out without waiting.
    #[tokio::test(start_paused = true)]
    async fn a_starting_or_unresponsive_registration_is_pending() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        register(&paths, "service-oc-x.json", 1002, 0);
        let starting = server([(
            "http://127.0.0.1:1002/api/info".to_owned(),
            Reply::json(503, r#"{"version":"1.0.0","pid":1002}"#),
        )]);
        assert_eq!(
            found(&starting, &paths, None).await,
            Err(Missing {
                reason: Some("Background service at http://127.0.0.1:1002 is still starting".to_owned()),
                pending: Some(paths.state.join("service-oc-x.json"))
            })
        );
        let hanging = server([("http://127.0.0.1:1002/api/info".to_owned(), Reply::Hang)]);
        assert_eq!(
            found(&hanging, &paths, None).await,
            Err(Missing {
                reason: Some("Background service at http://127.0.0.1:1002 is not responding".to_owned()),
                pending: Some(paths.state.join("service-oc-x.json"))
            })
        );
        // A starting service anywhere wins over a failed one in a preferred registration.
        register(&paths, "service.json", 1001, 0);
        let both = server([
            ("http://127.0.0.1:1001/api/info".to_owned(), Reply::json(500, r#"{"version":"1.0.0","pid":1001}"#)),
            ("http://127.0.0.1:1002/api/info".to_owned(), Reply::json(503, r#"{"version":"1.0.0","pid":1002}"#)),
        ]);
        let missing = found(&both, &paths, None).await.unwrap_err();
        assert_eq!(missing.pending, Some(paths.state.join("service-oc-x.json")));
    }

    #[tokio::test]
    async fn status_classifies_ready_starting_failed_and_incompatible_services() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let file = paths.state.join("service.json");
        let url = "http://127.0.0.1:1001";
        let info = r#"{"version":"1.0.0","pid":1001}"#;
        let cases = [
            (Reply::json(200, info), Status::Running(url.to_owned())),
            (Reply::json(503, info), Status::Starting(1001)),
            (Reply::json(500, info), Status::Failed(1001)),
            (Reply::json(404, "not json"), Status::Failed(1001)),
            (Reply::Refused, Status::Stopped),
        ];
        for (reply, expected) in cases {
            std::fs::write(
                &file,
                r#"{"id":"owner","version":"1.0.0","url":"http://127.0.0.1:1001","pid":1001,"password":"p"}"#,
            )
            .unwrap();
            let server = Server::default().reply("http://127.0.0.1:1001/api/info", reply);
            assert_eq!(status(&server, &file, Duration::from_millis(50)).await, expected);
        }
    }

    #[tokio::test]
    async fn status_reports_unresponsive_only_for_a_live_process_and_stopped_when_gone() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let file = paths.state.join("service.json");
        let hanging = Server::default().reply("http://127.0.0.1:1001/api/info", Reply::Hang);
        let live = std::process::id();
        std::fs::write(&file, format!(r#"{{"version":"1.0.0","url":"http://127.0.0.1:1001","pid":{live}}}"#)).unwrap();
        assert_eq!(status(&hanging, &file, Duration::from_millis(10)).await, Status::Unresponsive(live));

        let dead = u32::MAX - 1;
        std::fs::write(&file, format!(r#"{{"version":"1.0.0","url":"http://127.0.0.1:1001","pid":{dead}}}"#)).unwrap();
        assert_eq!(status(&hanging, &file, Duration::from_millis(10)).await, Status::Stopped);

        std::fs::write(&file, "{").unwrap();
        assert_eq!(status(&hanging, &file, Duration::from_millis(10)).await, Status::Stopped);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(status(&hanging, &file, Duration::from_millis(10)).await, Status::Stopped);
    }

    #[test]
    fn status_formats_each_live_state() {
        assert_eq!(Status::Running("http://127.0.0.1:4096".to_owned()).to_string(), "http://127.0.0.1:4096");
        assert_eq!(Status::Starting(7).to_string(), "starting (pid 7)");
        assert_eq!(Status::Unresponsive(7).to_string(), "unresponsive (pid 7)");
        assert_eq!(Status::Failed(7).to_string(), "failed (pid 7)");
        assert_eq!(Status::Stopped.to_string(), "stopped");
    }

    #[test]
    fn channel_names() {
        assert_eq!(channel_of(Path::new("/s/service.json")), "latest");
        assert_eq!(channel_of(Path::new("/s/service-oc-x.json")), "oc-x");
    }
}
