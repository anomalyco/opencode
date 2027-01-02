//! Resolves an explicit server, standalone process, or shared service. Only the client's own channel is eligible for
//! version replacement.

use opencode_api::error::Error as ApiError;
use opencode_api::transport::Transport;
use opencode_local::channel::Channels;
use opencode_local::paths::Paths;
use opencode_local::registration;
use opencode_local::service_config::{self, ServiceConfig};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::discover;
use crate::ensure;
use crate::probe::Endpoint;
use crate::standalone;
use crate::stop;
use crate::ts_command::TsCommand;

pub use crate::ensure::Reason;

pub const SERVER_TIMEOUT: Duration = Duration::from_secs(5);

/// What the command line asked for.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub server: Option<String>,
    pub standalone: bool,
    /// This client's version, for the mismatch warning.
    pub client_version: String,
    /// Use a standalone server instead of starting the service when none runs (`autostart: false`,
    /// which `run` uses so a one-off run leaves no service behind).
    pub standalone_fallback: bool,
    /// Restart a service older than the resolved TypeScript binary, in the client's own channel. Otherwise accept any
    /// version.
    pub replace: bool,
    /// Runs once before the service is started or restarted, for "Starting background server..." and "Restarting
    /// background server (version mismatch)...".
    pub on_start: Option<fn(&ensure::Reason)>,
}

/// The environment `resolve` reads.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Env {
    /// Falls back to `OPENCODE_SERVER_PASSWORD` when `OPENCODE_PASSWORD` is unset.
    pub password: Option<String>,
    /// `OPENCODE_CHANNEL`.
    pub channel: Option<String>,
    /// `OPENCODE_PRINT_LOGS=1`, which `--print-logs` sets.
    pub print_logs: bool,
    /// `OPENCODE_TS_BIN`, the TypeScript binary that serves.
    pub ts_bin: Option<String>,
}

impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Env")
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("channel", &self.channel)
            .field("print_logs", &self.print_logs)
            .field("ts_bin", &self.ts_bin)
            .finish()
    }
}

impl Env {
    pub fn from_env() -> Self {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        // Effect's `Config.Redacted` takes an empty value as set, so an empty password is sent.
        Self {
            password: var("OPENCODE_PASSWORD").or_else(|| var("OPENCODE_SERVER_PASSWORD")),
            channel: var("OPENCODE_CHANNEL").filter(|channel| !channel.is_empty()),
            print_logs: var("OPENCODE_PRINT_LOGS").as_deref() == Some("1"),
            ts_bin: var(TsCommand::VAR),
        }
    }

    fn ts(&self) -> Result<TsCommand, crate::ts_command::Error> {
        self.ts_with(|name| std::env::var_os(name), cfg!(windows), opencode_util::bundle::server())
    }

    /// `ts_bin` stands in for `OPENCODE_TS_BIN`; `PATH` and `PATHEXT` come from `var`; `bundled` is the binary
    /// beside this executable.
    fn ts_with(
        &self,
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
        windows: bool,
        bundled: Option<PathBuf>,
    ) -> Result<TsCommand, crate::ts_command::Error> {
        TsCommand::resolve(
            |name| if name == TsCommand::VAR { self.ts_bin.clone().map(Into::into) } else { var(name) },
            windows,
            bundled,
            opencode_util::bundle::executable(),
        )
    }
}

/// A server the client can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    pub endpoint: Endpoint,
    /// The version the server reported.
    pub version: String,
    pub source: Source,
    /// A warning already printed for an explicit server. A discovered service's version mismatch is only logged.
    pub warning: Option<String>,
}

/// Where the server came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// `--server`.
    Server,
    /// A registered background service, found or started, and the process it answered from.
    Service { channel: String, file: PathBuf, pid: u32 },
    /// A private server for this client; dropping the last handle stops it.
    Standalone(Arc<standalone::Server>),
}

impl Connection {
    /// The executable the server's process runs, for a service or a standalone server, which run on this machine; not
    /// for `--server`, which may be on another. `None` where the platform does not tell
    /// ([`discover::process_executable`]).
    pub fn executable(&self) -> Option<PathBuf> {
        match &self.source {
            Source::Server => None,
            Source::Service { pid, .. } => discover::process_executable(*pid),
            Source::Standalone(server) => discover::process_executable(server.pid),
        }
    }
}

/// A connection failure, with the TypeScript client's text.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub message: String,
    /// Set for tagged upstream errors such as `ServiceConfig.InvalidError` so the CLI prints their tag.
    pub tag: Option<&'static str>,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), tag: None }
    }

    fn config(error: service_config::Error) -> Self {
        match &error {
            service_config::Error::InvalidConfig { .. } => {
                Self { message: error.to_string(), tag: Some(service_config::INVALID_ERROR_TAG) }
            }
            _ => Self::new(format!("Failed to read the service config: {error}")),
        }
    }
}

/// Finds the server to use: `--server`, else standalone, else a registered service.
pub async fn resolve(
    transport: Arc<dyn Transport>,
    paths: &Paths,
    env: &Env,
    options: &Options,
) -> Result<Connection, Error> {
    if options.server.is_some() && options.standalone {
        return Err(Error::new("--server and --standalone cannot be combined"));
    }
    if let Some(url) = &options.server {
        let endpoint = Endpoint::new(url, env.password.clone());
        let version = server_version(transport, &endpoint).await?;
        let warning = mismatch(env, &endpoint, &version, options);
        if let Some(warning) = &warning {
            eprintln!("{warning}");
        }
        return Ok(Connection { endpoint, version, source: Source::Server, warning });
    }
    if options.standalone {
        return start_standalone(env).await;
    }
    let channels = Channels::from_vars(|name| match name {
        "OPENCODE_CHANNEL" => env.channel.clone().map(Into::into),
        _ => None,
    });
    let config = ServiceConfig::new(paths, &channels.channel).read().map_err(Error::config)?;
    if config.disabled == Some(true) {
        return start_standalone(env).await;
    }
    let own = registration::Files::new(paths, &channels.channel).file;
    let found = match discover::discover_with(
        transport.as_ref(),
        paths,
        env.channel.as_deref(),
        &discover::Owner::optional(env.ts().ok()),
    )
    .await
    {
        Ok(found) => found,
        Err(_) if options.standalone_fallback => return start_standalone(env).await,
        Err(missing) => {
            ensure_missing(transport.clone(), paths, env, &config, own.clone(), options.on_start, missing).await?
        }
    };
    // TS's `local` build registers in channel `local`, so it never restarts the shared service. This client's channel
    // defaults to `latest`, and no TS binary there reports `local`: a `local` build restarts only in channel `local`.
    let local = options.client_version == "local" && channels.channel != "local";
    let newer = match options.replace && !local && found.file == own {
        true => newer_binary(env, &found).await,
        false => None,
    };
    let found = match newer {
        Some(version) => {
            run_ensure(transport, paths, env, &config, found.file, Some(version), options.on_start).await?
        }
        None => found,
    };
    log::info!(
        "service connected channel={} file={} url={}",
        found.channel,
        found.file.display(),
        found.service.endpoint.url
    );
    let version = found.service.version.clone().unwrap_or_default();
    if let Some(warning) = mismatch(env, &found.service.endpoint, &version, options) {
        log::warn!("{warning}");
    }
    let pid = found.service.registration.pid;
    Ok(Connection {
        endpoint: found.service.endpoint,
        version,
        source: Source::Service { channel: found.channel, file: found.file, pid },
        warning: None,
    })
}

/// Rediscovers the registered service after disconnecting, starting one quietly if necessary.
pub async fn reconnect(transport: Arc<dyn Transport>, paths: &Paths, env: &Env) -> Result<discover::Found, Error> {
    match discover::discover_with(
        transport.as_ref(),
        paths,
        env.channel.as_deref(),
        &discover::Owner::optional(env.ts().ok()),
    )
    .await
    {
        Ok(found) => Ok(found),
        Err(missing) => {
            let channel = Channels::from_vars(|name| match name {
                "OPENCODE_CHANNEL" => env.channel.clone().map(Into::into),
                _ => None,
            })
            .channel;
            let config = ServiceConfig::new(paths, &channel).read().map_err(Error::config)?;
            let file = registration::Files::new(paths, &channel).file;
            ensure_missing(transport, paths, env, &config, file, None, missing).await
        }
    }
}

/// Stops the service registered in `file`, handing persistent terminals over when `pty` asks, and starts a
/// replacement at the same registration without a version check.
pub async fn restart(
    transport: Arc<dyn Transport>,
    paths: &Paths,
    env: &Env,
    file: &std::path::Path,
    pty: stop::Pty,
) -> Result<discover::Found, Error> {
    let channel = Channels::from_vars(|name| match name {
        "OPENCODE_CHANNEL" => env.channel.clone().map(Into::into),
        _ => None,
    })
    .channel;
    let config = ServiceConfig::new(paths, &channel).read().map_err(Error::config)?;
    // Snapshot other channels before stopping so restarting `file` does not adopt a service that predated it while
    // the replacement is still starting.
    let ignore = discover::scan(&paths.state, &[file.to_path_buf()])
        .into_iter()
        .filter_map(|other| registration::read(&other).map(|info| (other, info)))
        .collect();
    stop::stop(transport.clone(), file, pty, stop::Poll::default())
        .await
        .map_err(|error| Error::new(error.to_string()))?;
    let mut options = ensure_options(paths, env, &config, file.to_path_buf())?;
    options.ignore = ignore;
    run_ensure_with(transport, &options, None).await
}

// Never start a second service beside one that is starting or unresponsive.
async fn ensure_missing(
    transport: Arc<dyn Transport>,
    paths: &Paths,
    env: &Env,
    config: &service_config::Info,
    file: PathBuf,
    on_start: Option<fn(&ensure::Reason)>,
    missing: discover::Missing,
) -> Result<discover::Found, Error> {
    if missing.pending.is_none()
        && let Some(reason) = missing.reason
    {
        return Err(Error::new(reason));
    }
    run_ensure(transport, paths, env, config, missing.pending.unwrap_or(file), None, on_start).await
}

// The version of the resolved binary when the service is older than it, and so is restarted on it. The client's own
// version says nothing here: a release ships a published server under that server's version. A service of the same
// version is the user's own install, and a newer one may have moved the database past what this binary knows, so both
// are used as they are, as is any service when either version is unknown.
async fn newer_binary(env: &Env, found: &discover::Found) -> Option<String> {
    let ts = env.ts().ok()?;
    let running = found.service.version.as_deref()?;
    if discover::runs(&ts, found.service.registration.pid) {
        return None;
    }
    let binary = discover::binary_version(&ts).await?;
    if discover::older(running, &binary) {
        return Some(binary);
    }
    log::info!("background service version={running} is not older than {binary} of {:?}; not restarted", ts.program);
    None
}

// `ensure` on `file` with the service config's environment, requiring `version` of the service registered there.
async fn run_ensure(
    transport: Arc<dyn Transport>,
    paths: &Paths,
    env: &Env,
    config: &service_config::Info,
    file: PathBuf,
    version: Option<String>,
    on_start: Option<fn(&ensure::Reason)>,
) -> Result<discover::Found, Error> {
    let mut options = ensure_options(paths, env, config, file)?;
    options.version = version;
    run_ensure_with(transport, &options, on_start).await
}

fn ensure_options(
    paths: &Paths,
    env: &Env,
    config: &service_config::Info,
    file: PathBuf,
) -> Result<ensure::Options, Error> {
    let ts = env.ts().map_err(|error| Error::new(error.to_string()))?;
    let mut options = ensure::Options::new(file, paths.state.clone(), &ts);
    options.env = service_config::process_env(config.env.as_ref()).unwrap_or_default().into_iter().collect();
    Ok(options)
}

async fn run_ensure_with(
    transport: Arc<dyn Transport>,
    options: &ensure::Options,
    on_start: Option<fn(&ensure::Reason)>,
) -> Result<discover::Found, Error> {
    let ensured = ensure::ensure(transport, options, &mut |reason| {
        if let Some(on_start) = on_start {
            on_start(&reason);
        }
    })
    .await
    .map_err(|error| Error::new(error.0))?;
    Ok(discover::Found { channel: discover::channel_of(&ensured.file), service: ensured.service, file: ensured.file })
}

// A release knows the server it ships with, and warns of an older one. Any other build has the server's own version.
fn mismatch(env: &Env, endpoint: &Endpoint, version: &str, options: &Options) -> Option<String> {
    if let Some(shipped) = env.ts().ok().as_ref().and_then(discover::shipped_version) {
        return discover::older(version, &shipped).then(|| {
            format!(
                "Warning: Server at {} has version {version}; this client comes with {shipped}. Continuing anyway.",
                endpoint.url
            )
        });
    }
    (version != options.client_version).then(|| {
        format!(
            "Warning: Server at {} has version {version}; this client is {}. Continuing anyway.",
            endpoint.url, options.client_version
        )
    })
}

async fn server_version(transport: Arc<dyn Transport>, endpoint: &Endpoint) -> Result<String, Error> {
    let client = endpoint.client(transport).map_err(|error| connect_error(endpoint, &error))?;
    match tokio::time::timeout(SERVER_TIMEOUT, client.server_info()).await {
        Ok(Ok(info)) => Ok(info.version),
        Ok(Err(error)) => Err(connect_error(endpoint, &error)),
        // The abort signal of the TypeScript client fails the fetch as a transport error.
        Err(_) => Err(Error::new(format!("Could not reach server at {}: The operation timed out.", endpoint.url))),
    }
}

fn connect_error(endpoint: &Endpoint, error: &ApiError) -> Error {
    let url = &endpoint.url;
    if error.reason() == "UnauthorizedError" {
        return Error::new(match endpoint.auth {
            None => format!("Server at {url} requires a password; set OPENCODE_PASSWORD"),
            Some(_) => format!("Server at {url} rejected the password"),
        });
    }
    if let ApiError::Transport(cause) = error {
        return Error::new(format!("Could not reach server at {url}: {cause}"));
    }
    Error::new(format!("Server at {url} did not provide a compatible V2 health response: {error}"))
}

async fn start_standalone(env: &Env) -> Result<Connection, Error> {
    let directory = std::env::current_dir()
        .map_err(|error| Error::new(format!("Failed to read the working directory: {error}")))?;
    let ts = env.ts().map_err(|error| Error::new(error.to_string()))?;
    let server =
        standalone::start(&ts.standalone(), &directory, env.print_logs).await.map_err(|error| Error::new(error.0))?;
    Ok(Connection {
        endpoint: server.endpoint.clone(),
        // The child is the TS binary this client runs; its version is not asked for.
        version: String::new(),
        source: Source::Standalone(Arc::new(server)),
        warning: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Reply, Server};
    use std::ffi::OsString;
    use std::path::Path;

    fn paths(root: &Path) -> Paths {
        let state = root.join("state").into_os_string();
        let config = root.join("config").into_os_string();
        let paths = Paths::from_vars(|name| match name {
            "HOME" => Some(OsString::from(root)),
            "XDG_STATE_HOME" => Some(state.clone()),
            "XDG_CONFIG_HOME" => Some(config.clone()),
            _ => None,
        })
        .unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.config).unwrap();
        paths
    }

    fn options(server: Option<&str>) -> Options {
        Options {
            server: server.map(str::to_owned),
            standalone: false,
            client_version: "1.0.0".to_owned(),
            standalone_fallback: false,
            replace: false,
            on_start: None,
        }
    }

    const URL: &str = "http://127.0.0.1:4096";
    const INFO: &str = "http://127.0.0.1:4096/api/info";
    const HEALTH: &str = r#"{"version":"2.0.0","pid":9,"urls":[],"paths":{"tmp":"/tmp"}}"#;

    async fn run(server: Server, env: Env, options: Options) -> (Result<Connection, Error>, Arc<Server>) {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let server = Arc::new(server);
        let result = resolve(server.clone(), &paths, &env, &options).await;
        (result, server)
    }

    fn message(result: Result<Connection, Error>) -> String {
        result.unwrap_err().message
    }

    #[tokio::test]
    async fn server_flag_connects_with_the_password_and_warns_on_a_mismatch() {
        let env = Env::from_vars(|name| (name == "OPENCODE_SERVER_PASSWORD").then(|| "pw".to_owned()));
        let replacing = Options { replace: true, ..options(Some(URL)) };
        let (result, server) = run(Server::default().reply(INFO, Reply::json(200, HEALTH)), env, replacing).await;
        let connection = result.unwrap();
        assert_eq!(connection.version, "2.0.0");
        assert_eq!(connection.source, Source::Server);
        assert_eq!(
            connection.warning.as_deref(),
            Some(
                "Warning: Server at http://127.0.0.1:4096 has version 2.0.0; this client is 1.0.0. Continuing anyway."
            )
        );
        assert_eq!(
            server.requests()[0].1.as_deref(),
            Some(format!("Basic {}", opencode_api::client::Auth::password("pw").token()).as_str())
        );
        assert!(!format!("{connection:?}").contains("pw"));
    }

    #[tokio::test]
    async fn server_flag_errors_use_the_typescript_texts() {
        let unauthorized =
            || Server::default().reply(INFO, Reply::json(401, r#"{"_tag":"UnauthorizedError","message":"no"}"#));
        let (result, _) = run(unauthorized(), Env::default(), options(Some(URL))).await;
        assert_eq!(message(result), "Server at http://127.0.0.1:4096 requires a password; set OPENCODE_PASSWORD");
        let env = Env::from_vars(|name| (name == "OPENCODE_PASSWORD").then(|| "pw".to_owned()));
        let (result, _) = run(unauthorized(), env, options(Some(URL))).await;
        assert_eq!(message(result), "Server at http://127.0.0.1:4096 rejected the password");
        let (result, _) = run(Server::default(), Env::default(), options(Some(URL))).await;
        assert_eq!(message(result), "Could not reach server at http://127.0.0.1:4096: connection refused");
        let (result, _) =
            run(Server::default().reply(INFO, Reply::json(200, "{}")), Env::default(), options(Some(URL))).await;
        assert!(
            message(result)
                .starts_with("Server at http://127.0.0.1:4096 did not provide a compatible V2 health response: ")
        );
        let both = Options { standalone: true, ..options(Some(URL)) };
        let (result, _) = run(Server::default(), Env::default(), both).await;
        assert_eq!(message(result), "--server and --standalone cannot be combined");
    }

    // Expected (js-host-runtime): a service's executable is its process's, as Linux tells it; `--server` has none.
    #[test]
    fn a_services_executable_is_its_processs() {
        let connection =
            |source| Connection { endpoint: Endpoint::new(URL, None), version: String::new(), source, warning: None };
        assert_eq!(connection(Source::Server).executable(), None);
        let service = Source::Service { channel: "oc-x".to_owned(), file: PathBuf::new(), pid: std::process::id() };
        let found = connection(service).executable();
        if cfg!(target_os = "linux") {
            assert_eq!(found, Some(std::env::current_exe().unwrap()));
        }
    }

    #[tokio::test]
    async fn a_registered_service_is_used_without_flags() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::write(
            paths.state.join("service-oc-x.json"),
            r#"{"url":"http://127.0.0.1:4096","pid":9,"version":"2.0.0","password":"p"}"#,
        )
        .unwrap();
        let server: Arc<dyn Transport> = Arc::new(Server::default().reply(INFO, Reply::json(200, HEALTH)));
        let connection = resolve(server.clone(), &paths, &Env::default(), &options(None)).await.unwrap();
        assert_eq!(connection.version, "2.0.0");
        assert_eq!(
            connection.source,
            Source::Service { channel: "oc-x".to_owned(), file: paths.state.join("service-oc-x.json"), pid: 9 }
        );
        assert_eq!(connection.warning, None);
        let endpoint = Endpoint::new(URL, None);
        assert!(mismatch(&Env::default(), &endpoint, "2.0.0", &options(None)).is_some());
        let same = Options { client_version: "2.0.0".to_owned(), ..options(None) };
        assert_eq!(mismatch(&Env::default(), &endpoint, "2.0.0", &same), None);

        // A release's server has its own version: only an older one is worth a warning.
        std::fs::write(dir.path().join("opencode.version"), "2.4.5\n").unwrap();
        let release =
            Env { ts_bin: Some(dir.path().join("opencode").to_string_lossy().into_owned()), ..Env::default() };
        for (version, warns) in [("2.4.4", true), ("2.4.5", false), ("2.5.0", false), ("0.0.0-dev-1413", false)] {
            assert_eq!(mismatch(&release, &endpoint, version, &options(None)).is_some(), warns, "{version}");
        }
    }

    // Never the real `opencode`: the child would inherit this process's real state directories.
    fn missing_ts() -> Env {
        Env { ts_bin: Some("/nonexistent/opencode-ts".to_owned()), ..Env::default() }
    }

    #[tokio::test]
    async fn no_service_starts_the_typescript_one() {
        let (result, _) = run(Server::default(), missing_ts(), options(None)).await;
        let text = message(result);
        assert!(text.starts_with("Failed to start server: /nonexistent/opencode-ts: "), "{text}");
        assert!(text.contains("OPENCODE_TS_BIN"), "{text}");
    }

    // The Windows runner after `npm install -g`: its prefix holds the sh shim `opencode` and `opencode.cmd`, which
    // runs the package's `.exe`. Without `OPENCODE_TS_BIN` the service and standalone server start that `.exe`, or
    // the `.cmd` when it names none.
    #[test]
    fn without_the_variable_windows_finds_the_npm_shim_on_path() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let prefix = dir.path();
        // The shim's `\` separators become the host's: what `cmd.exe` runs, not a `/` path.
        let exe = prefix.join(["node_modules", "@opencode", "cli", "bin", "opencode.exe"].iter().collect::<PathBuf>());
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "MZ").unwrap();
        std::fs::write(
            prefix.join("opencode"),
            "#!/bin/sh\nexec \"$basedir/node_modules/@opencode/cli/bin/opencode.exe\" \"$@\"\n",
        )
        .unwrap();
        std::fs::write(prefix.join("opencode.cmd"), "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe\"   %*\r\n").unwrap();
        let path = format!("C:\\Windows\\system32;{}", prefix.display());
        let var = |name: &str| match name {
            "PATH" => Some(path.clone().into()),
            "PATHEXT" => Some(".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC;.CPL".into()),
            _ => None,
        };
        let ts = |env: &Env| env.ts_with(var, true, None).unwrap().program;
        assert_eq!(ts(&Env::default()), exe.as_os_str());
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(ts(&Env::default()), prefix.join("opencode.cmd").as_os_str());
        assert_eq!(ts(&missing_ts()), "/nonexistent/opencode-ts");
        assert_eq!(Env::default().ts_with(var, false, None).unwrap_err(), crate::ts_command::Error::NotFound);
        // Expected (the bundled layout): the binary beside the client wins over the shim on `PATH`, not over the variable.
        let bundled = || Some(PathBuf::from("C:\\oc\\opencode.exe"));
        assert_eq!(Env::default().ts_with(var, true, bundled()).unwrap().program, "C:\\oc\\opencode.exe");
        assert_eq!(missing_ts().ts_with(var, true, bundled()).unwrap().program, "/nonexistent/opencode-ts");
    }

    const OTHER: &str = "http://127.0.0.1:4097/api/info";

    // A registration of another channel whose service answers `replies` in order. The TS binary is
    // missing, so starting a service fails with "Failed to start server".
    async fn other_channel(replies: Vec<Reply>) -> Result<Connection, Error> {
        registered(9, replies).await.0
    }

    // `other_channel` for the process `pid`; also whether the registration is still there afterwards.
    async fn registered(pid: u32, replies: Vec<Reply>) -> (Result<Connection, Error>, bool) {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let file = paths.state.join("service-oc-x.json");
        std::fs::write(&file, format!(r#"{{"url":"http://127.0.0.1:4097","pid":{pid},"password":"p"}}"#)).unwrap();
        let server: Arc<dyn Transport> = Arc::new(Server::default().replies(OTHER, replies));
        (resolve(server, &paths, &missing_ts(), &options(None)).await, file.exists())
    }

    #[tokio::test]
    async fn a_starting_service_of_another_channel_is_waited_for() {
        let starting = Reply::json(503, HEALTH);
        let connection = other_channel(vec![starting.clone(), starting, Reply::json(200, HEALTH)]).await.unwrap();
        assert_eq!(connection.endpoint.url, "http://127.0.0.1:4097");
        assert!(matches!(connection.source, Source::Service { channel, .. } if channel == "oc-x"));
    }

    #[tokio::test]
    async fn a_failed_or_incompatible_service_of_another_channel_is_reported() {
        assert_eq!(message(other_channel(vec![Reply::json(500, HEALTH)]).await), "Background service failed to start");
        assert!(
            message(other_channel(vec![Reply::json(404, "")]).await)
                .starts_with("Background service uses an incompatible health protocol.")
        );
    }

    // Paused time: each probe times out at once. The registered process is this one, so it runs.
    #[tokio::test(start_paused = true)]
    async fn an_unresponsive_service_of_another_channel_is_reported() {
        let pid = std::process::id();
        let (result, kept) = registered(pid, vec![Reply::Hang]).await;
        assert_eq!(
            message(result),
            format!(
                "Background service at http://127.0.0.1:4097 (pid {pid}) is not responding. Stop it with `opencode service stop`, or pass --server."
            )
        );
        assert!(kept);
    }

    // A killed service leaves its registration. On Windows a closed localhost port is refused only after about 2 s,
    // so its probes time out as a hung service's do. Its pid no longer runs, so the registration is stale: as TS does,
    // it is removed and a service started.
    #[tokio::test(start_paused = true)]
    async fn an_unresponsive_registration_whose_process_is_gone_is_replaced() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        let (result, kept) = registered(child.id(), vec![Reply::Hang]).await;
        let text = message(result);
        assert!(text.starts_with("Failed to start server: /nonexistent/opencode-ts: "), "{text}");
        assert!(!kept);
    }

    #[tokio::test]
    async fn standalone_runs_the_typescript_binary() {
        let standalone = Options { standalone: true, ..options(None) };
        let (result, _) = run(Server::default(), missing_ts(), standalone).await;
        assert!(message(result).starts_with("Failed to start standalone server: /nonexistent/opencode-ts: "));
        let fallback = Options { standalone_fallback: true, ..options(None) };
        let (result, _) = run(Server::default(), missing_ts(), fallback).await;
        assert!(message(result).starts_with("Failed to start standalone server: "));
    }

    #[tokio::test]
    async fn invalid_service_config_fails_resolve_while_server_and_standalone_ignore_it() {
        let dir = opencode_util::temp::tempdir().unwrap();
        let paths = paths(dir.path());
        let file = paths.config.join(opencode_local::channel::filename(opencode_local::channel::DEFAULT));
        let raw = r#"{"port":"4096"}"#;
        std::fs::write(&file, raw).unwrap();

        let server: Arc<dyn Transport> = Arc::new(Server::default().reply(INFO, Reply::json(200, HEALTH)));
        let err = resolve(server.clone(), &paths, &missing_ts(), &options(None)).await.unwrap_err();
        assert_eq!(err.tag, Some(service_config::INVALID_ERROR_TAG));
        assert!(err.message.contains(&format!("Invalid service config at {}", file.display())), "{}", err.message);
        assert!(err.message.contains(r#"["port"]"#), "{}", err.message);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);

        // `--server` and `--standalone` do not read `service.json`.
        resolve(server.clone(), &paths, &missing_ts(), &options(Some(URL))).await.unwrap();
        let standalone = Options { standalone: true, ..options(None) };
        let err = resolve(server, &paths, &missing_ts(), &standalone).await.unwrap_err();
        assert_eq!(err.tag, None);
        assert!(err.message.starts_with("Failed to start standalone server: "), "{}", err.message);
    }
}
