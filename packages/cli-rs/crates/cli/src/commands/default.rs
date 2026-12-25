use std::sync::Arc;

use opencode_api::client::Client;
use opencode_api::generated::{FileListInput, LocationGetInput, LocationQueryInput, SessionID};
use opencode_api::transport::Reqwest;
use opencode_local::channel::{self, Channels};
use opencode_local::cli_config::{CliConfig, Resolved};
use opencode_local::paths::{self, Paths};
use opencode_local::registration;
use opencode_service::connect::{self, Env, Options, Source};
use opencode_service::delegate;
use opencode_service::probe;
use opencode_tui::plugins::host::External;
use opencode_tui::{Args, Deps, Launch, Route, app::Roots};
use opencode_util::{err, error, retained};

use super::Context;
use crate::args::RootArgs;
use crate::help;
use crate::output::Exit;

pub fn run(context: &Context, args: &RootArgs) -> error::Result<()> {
    if crate::env::use_ts_tui() {
        crate::telemetry::flush();
        return Err(delegate::forward().into());
    }
    // TS changes directory only for an explicit one.
    let directory = match &args.directory {
        // `opencode login` reads as a mistyped command more often than a directory, so answer with help, not ENOENT.
        Some(directory) if !std::path::Path::new(directory).is_dir() => return not_a_directory(directory),
        Some(directory) => paths::enter(std::path::Path::new(directory))?,
        None => paths::current_dir()?,
    };
    let paths = Paths::from_env()?;
    let _retained = retained::retain(&paths.cache, &paths.home, retained::Role::Client);
    crate::panic::install();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("opencode-tui")
        .build()?;
    let transport = Arc::new(Reqwest::default());
    let env = Env::from_env();
    let connection = runtime.block_on(connect::resolve(
        transport.clone(),
        &paths,
        &env,
        &Options {
            server: context.server.server.clone(),
            standalone: context.server.standalone,
            client_version: crate::help::VERSION.to_owned(),
            standalone_fallback: false,
            replace: true,
            on_start: Some(|reason| match reason {
                connect::Reason::Missing => {
                    log::info!("background service starting reason=missing");
                    eprintln!("Starting background server...");
                }
                connect::Reason::VersionMismatch { previous } => {
                    log::info!(
                        "background service starting reason=version-mismatch previousVersion={}",
                        previous.as_deref().unwrap_or_default()
                    );
                    eprintln!("Restarting background server (version mismatch)...");
                }
            }),
        },
    ))?;
    // A managed service's client follows the service when it restarts on a new port or password.
    let client = opencode_service::follow::client(transport, &connection, &paths, &env)?;
    // A `--session` ID the server does not know becomes the ID of the session the first prompt creates.
    let session = match &args.session {
        Some(id) => {
            let id = SessionID(id.clone());
            let found = runtime
                .block_on(opencode_store::target::find_session(&client, &id))
                .map_err(|error| err!(error.error_message()))?;
            Some((id, found.is_some()))
        }
        None => None,
    };
    let info = CliConfig::new(&paths).get().unwrap_or_else(|error| {
        log::warn!("failed to read cli.json: {error}");
        Default::default()
    });
    let config = Resolved::new(info, |name| std::env::var(name).ok());
    // As TS `run` does, after the session lookup and the config read.
    let location = runtime.block_on(server_directory(&client, &directory.to_string_lossy()))?;
    let route = match &session {
        Some((id, true)) => Route::Session { id: id.clone() },
        _ => std::env::var("OPENCODE_ROUTE")
            .ok()
            .and_then(|value| opencode_tui::features::startup::env_route(&value))
            .unwrap_or(Route::Home),
    };
    // Managed and standalone servers run here; an explicit `--server` may be on another machine.
    let local = context.server.server.is_none();
    let channels = Channels::from_env();
    let tui_args = Args {
        version: crate::help::VERSION.to_owned(),
        prompt: args.prompt.clone(),
        new_session_id: session.as_ref().and_then(|(id, found)| (!found).then(|| id.clone())),
        session: session.as_ref().and_then(|(id, found)| found.then(|| id.clone())),
        local,
        standalone: context.server.standalone,
        cwd: directory.to_str().map(str::to_owned),
        managed: matches!(connection.source, Source::Service { .. }),
        server_executable: connection.executable(),
        auto: args.permissions.auto(),
        environment: local.then(opencode_store::environment::session_environment),
        no_plugins: args.no_plugins,
        flags: std::env::var("OPENCODE_FLAGS").ok(),
        skip_initial_loading: std::env::var_os("OPENCODE_FAST_BOOT").is_some_and(|value| !value.is_empty()),
        storage_key: context
            .server
            .server
            .as_deref()
            .and_then(|server| storage_key(&paths.state, &channels.storage, server)),
        ..Args::default()
    };
    let plugins = External { config_dir: paths.config.clone(), cwd: directory.clone() };
    let updater_paths = paths.clone();
    // The TUI's tasks run on this runtime: `App::runtime` uses the multi-threaded runtime it starts in.
    let _guard = runtime.enter();
    opencode_tui::run(Launch {
        deps: Deps {
            client,
            directory: location,
            config,
            roots: Some(Roots { paths, storage_channel: channels.storage }),
            route,
            // The TUI skips it when `--session` names a session, known or new.
            continue_: args.continue_,
            events: true,
            builtins: vec![opencode_mermaid::plugin().into(), opencode_latex::plugin().into()],
        },
        args: tui_args,
        keep: Box::new(connection),
        plugins: Some(plugins),
        resume_token: context.resume_token.clone(),
        updater: Some(Box::new(move |tui| super::updater::start(tui, updater_paths, !local))),
    })?;
    Ok(())
}

/// TS fails with `CliError.ShowHelp`: the root help on stdout, the error on stderr, and exit 1.
fn not_a_directory(directory: &str) -> error::Result<()> {
    help::show(&[&crate::args::ROOT])?;
    let errors = [format!("No directory or command named \"{directory}\"")];
    eprint!("{}", help::error_output(&errors, help::colors(), help::stderr_colors()));
    Err(Exit(1).into())
}

/// `ServiceConfig.storageKey`: the key that stores an explicit server's tabs apart, by its origin and base path. The
/// registered service (`dev:live` too) has none, so it shares the managed TUI's layout.
fn storage_key(state: &std::path::Path, channel: &str, server: &str) -> Option<String> {
    let url = opencode_api::js::parse_url(server).ok()?;
    let address = url.origin().ascii_serialization() + url.path().trim_end_matches('/');
    let registered = registration::read(&state.join(channel::filename(channel)));
    if registered
        .is_some_and(|registered| probe::local_url(&registered.url).trim_end_matches('/') == probe::local_url(&address))
    {
        return None;
    }
    Some(opencode_util::hash::sha256_hex(address.as_bytes()))
}

/// A remote server may not see the client's working directory; fall back to the server's directory.
async fn server_directory(client: &Client, directory: &str) -> error::Result<String> {
    let location = Some(LocationQueryInput { directory: Some(directory.to_owned()) });
    if let Ok(listed) = client.file_list(&FileListInput { location, path: None }).await {
        return Ok(listed.location.directory.0);
    }
    let info =
        client.location_get(&LocationGetInput { location: None }).await.map_err(|error| err!(error.error_message()))?;
    Ok(info.directory.0)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_api::client::Client;
    use opencode_api::memory::{Memory, Route};
    use serde_json::json;

    fn directory(routes: Vec<Route>) -> String {
        let client = Client::with_transport("http://opencode.local", Arc::new(Memory::new(routes))).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(super::server_directory(&client, "/project/")).unwrap()
    }

    // An explicit server keeps its own layout, by origin and base path, unless it is the registered service.
    #[test]
    fn storage_key_separates_explicit_servers_but_not_the_service() {
        let state = opencode_util::temp::tempdir().unwrap();
        let local = "http://127.0.0.1:49374";
        std::fs::write(state.path().join("service.json"), json!({ "url": local, "pid": 1 }).to_string()).unwrap();
        let key = |server: &str| super::storage_key(state.path(), "dev", server);
        assert_eq!(key(&format!("{local}/")), None);
        assert_eq!(key("http://0.0.0.0:49374"), None);
        let first = key("https://EXAMPLE.com:443/first/");
        // `Hash.sha256(url.origin + pathname)` as TypeScript names the file.
        assert_eq!(first, Some(opencode_util::hash::sha256_hex(b"https://example.com/first")));
        assert_eq!(key("https://example.com/first"), first);
        assert_ne!(key("https://example.com/second"), first);
        assert!(key("http://127.0.0.1:5000").is_some());
        assert_eq!(key("http://0.0.0.0:5000"), Some(opencode_util::hash::sha256_hex(b"http://0.0.0.0:5000")));
        std::fs::write(
            state.path().join("service.json"),
            json!({ "url": "http://0.0.0.0:49374", "pid": 1 }).to_string(),
        )
        .unwrap();
        assert_eq!(key(local), None);
        assert_eq!(key("http://0.0.0.0:49374"), None);
        assert_eq!(key("http://0.0.0.0:49374/"), None);
        assert!(key("http://[::]:49374").is_some());
        for registered in ["http://[::1]:49374", "http://[::]:49374"] {
            std::fs::write(state.path().join("service.json"), json!({ "url": registered, "pid": 1 }).to_string())
                .unwrap();
            assert_eq!(key("http://[::1]:49374"), None);
            assert_eq!(key("http://[::]:49374"), None);
            assert_eq!(key("http://[::]:49374/"), None);
        }
    }

    #[test]
    fn the_server_names_the_directory_or_its_own() {
        let location =
            json!({ "directory": "/remote", "project": { "id": "p", "directory": "/remote", "canonical": "/remote" } });
        let listed = json!({ "location": { "directory": "/project" }, "data": [] });
        let both =
            vec![Route::json("GET", "/api/fs/list", 200, &listed), Route::json("GET", "/api/location", 200, &location)];
        assert_eq!(directory(both), "/project");
        assert_eq!(directory(vec![Route::json("GET", "/api/location", 200, &location)]), "/remote");
    }
}
