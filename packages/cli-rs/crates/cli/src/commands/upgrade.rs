//! `upgrade` replaces this opencode-native's folder with a `cli-rs-v` release from GitHub (deviation D01-upgrade).

mod install;
pub(super) mod version;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use opencode_api::transport::{fetch, http_client};
use opencode_local::lock;
use opencode_local::paths::Paths;
use opencode_service::delegate;
use opencode_service::ts_command::TsCommand;
use opencode_tui::features::update_notification::{Check, ClientNotice, Kind};
use opencode_util::error::{self, Context as _};
use opencode_util::hash::Sha256;
use opencode_util::temp::TempDir;
use opencode_util::{bail, err, retained};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::Context;
use super::client::block_on;
use crate::args::UpgradeArgs;
use crate::help::VERSION;
use crate::output::print;
use install::RealFs;
use version::Version;

/// The target this binary was built for, and so the archive it updates from.
const TARGET: &str = env!("OPENCODE_NATIVE_TARGET");
/// The targets each release has an archive for (`release-cli-rs.yml`).
const TARGETS: [&str; 8] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];
const RELEASES: &str = "https://github.com/anomalyco/opencode/releases/download";
const TAGS: &str = "https://api.github.com/repos/anomalyco/opencode/git/matching-refs/tags/cli-rs-v";
/// How long GitHub may leave a request, or a download, without a byte.
const STALL: Duration = Duration::from_secs(30);
const INTERRUPTED: &str = "Interrupted; nothing was changed";

pub fn run(_context: &Context, args: &UpgradeArgs) -> error::Result<()> {
    if let Some(sibling) = opencode_util::bundle::unified_server() {
        if args.check {
            let paths = Paths::from_env()?;
            let status = block_on(super::updater::check_once(&paths))?.map_err(|error| err!(error))?;
            let name = crate::help::name();
            let line = match status {
                None => format!("{name} {VERSION} is up to date\n"),
                Some(Check::Notice(ClientNotice { kind: Kind::Available, version })) => {
                    format!(
                        "{name} {version} is available (this is {VERSION}); `{name} upgrade {version}` installs it\n"
                    )
                }
                Some(Check::Notice(ClientNotice { kind: Kind::Installed, version })) => {
                    format!("{name} {version} is already installed; restart {name} to use it\n")
                }
                Some(Check::Unavailable(message)) => format!("{message}\n"),
            };
            return print(&line);
        }
        let _guard =
            Paths::from_env().ok().map(|paths| retained::retain(&paths.cache, &paths.home, retained::Role::Upgrade));
        crate::telemetry::flush();
        return exec_forwarded(&TsCommand::new(sibling));
    }
    if args.method.is_some() {
        bail!(
            "opencode-native updates from its own releases and takes no --method; `opencode upgrade --method` updates \
             a separate TypeScript install"
        );
    }
    let wanted =
        args.target.as_deref().map(|text| Version::parse(text).with_context(|| format!("{text} is not a version")));
    let wanted = wanted.transpose()?;
    if !TARGETS.contains(&TARGET) {
        bail!("opencode-native has no releases for {TARGET}; rebuild it from source to update it");
    }
    let paths = Paths::from_env()?;
    // Ctrl+C and SIGTERM stop a download or an unpack, never a swap: teardown waits until the upgrade has finished or
    // stopped and removed its staging folder and lock.
    let (cancel, cancelled) = watch::channel(false);
    let (finished, wait) = std::sync::mpsc::channel::<()>();
    let _teardown = crate::signals::on_shutdown("finish or stop the upgrade", move || {
        cancel.send_replace(true);
        let _ = wait.recv();
    });
    let result = upgrade(args.check, wanted.as_ref(), &paths, cancelled);
    drop(finished);
    crate::signals::park_during_shutdown();
    result
}

/// Runs `command` with this process's arguments. On Windows spawns and waits instead of calling `delegate::exec`
/// (which exits via `std::process::exit`) so callers' retained-image guards run `Drop`.
pub(super) fn exec_forwarded(command: &TsCommand) -> error::Result<()> {
    let args = std::env::args_os().skip(1);
    #[cfg(unix)]
    {
        Err(delegate::exec(command, args).into())
    }
    #[cfg(windows)]
    {
        let _ = opencode_util::win::ignore_interrupts();
        let status = delegate::spawn(command, args)?.wait()?;
        match delegate::exit_code(status) {
            0 => Ok(()),
            code => Err(crate::output::Exit(u8::try_from(code).unwrap_or(1)).into()),
        }
    }
}

fn upgrade(
    check: bool,
    wanted: Option<&Version>,
    paths: &Paths,
    mut cancelled: watch::Receiver<bool>,
) -> error::Result<()> {
    let install = if check { None } else { Some(Install::prepare(paths)?) };
    let stop = cancelled.clone();
    block_on(async {
        tokio::select! {
            biased;
            Ok(_) = cancelled.wait_for(|cancelled| *cancelled) => Err(err!(INTERRUPTED)),
            result = release(wanted, paths, install, move || *stop.borrow()) => result,
        }
    })?
}

/// Finds the release, then reports it, or installs it with `install`.
async fn release(
    wanted: Option<&Version>,
    paths: &Paths,
    install: Option<Install>,
    stop: impl Fn() -> bool,
) -> error::Result<()> {
    let (version, sums) = match wanted {
        Some(version) => {
            (version.clone(), release_sums(version).await?.with_context(|| format!("There is no release {version}"))?)
        }
        None => latest(paths).await?,
    };
    if wanted.is_none() && Version::parse(VERSION).is_some_and(|current| current >= version) {
        return print(&format!("opencode-native {VERSION} is up to date\n"));
    }
    let name = format!("opencode-native-{version}-{TARGET}");
    let expected = checksum(&sums, &format!("{name}.tar.gz"))
        .with_context(|| format!("Release {version} has no archive for {TARGET}"))?;
    let Some(install) = install else {
        let next = match development() {
            true => "rebuild this development build to update it".to_owned(),
            false => format!("`opencode-native upgrade {version}` installs it"),
        };
        return print(&format!("opencode-native {version} is available (this is {VERSION}); {next}\n"));
    };
    eprintln!("Downloading opencode-native {version} for {TARGET}...");
    let staging = install.staging.path();
    let archive = staging.join(format!("{name}.tar.gz"));
    let digest = download(&format!("{RELEASES}/cli-rs-v{version}/{name}.tar.gz"), &archive).await?;
    let unpacked = install::unpack(&archive, &digest, &expected, staging, &name, &stop)?;
    if stop() {
        bail!(INTERRUPTED);
    }
    let replaced = install::replace(&RealFs, &install.dir, staging, &unpacked);
    // The background service, or a scanner past the retries, can hold the old `opencode.exe`. Only then, and only
    // once everything is back, stop the services that run it and try again.
    #[cfg(windows)]
    let replaced = match replaced {
        Err(error)
            if error.downcast_ref::<install::Failure>().is_some_and(|failure| {
                failure.restored
                    && failure.name == opencode_util::bundle::SERVER
                    && opencode_util::busy::busy(&failure.error)
            }) && stop_services(paths, &install.dir.join(opencode_util::bundle::SERVER)).await =>
        {
            install::replace(&RealFs, &install.dir, staging, &unpacked)
        }
        replaced => replaced,
    };
    replaced?;
    // The files it replaced, but on Windows the programs that still run, which a later start deletes.
    install::sweep(&RealFs, &install.dir);
    print(&format!("Installed opencode-native {version} in {} (was {VERSION})\n", install.dir.display()))
}

/// A build without a release version, which `upgrade` does not replace.
fn development() -> bool {
    VERSION == "local" || VERSION.starts_with("0.0.0-")
}

/// The folder an upgrade replaces, checked before anything downloads, with the lock that keeps a second upgrade out
/// and a staging folder inside it, which goes when this drops, before the lock.
struct Install {
    dir: PathBuf,
    staging: TempDir,
    _lock: lock::Lock,
}

impl Install {
    fn prepare(paths: &Paths) -> error::Result<Install> {
        if development() {
            bail!("This opencode-native is a development build ({VERSION}); rebuild it to update it");
        }
        // The real folder: a link on `PATH` to a release's opencode-native updates that release.
        let executable = opencode_util::bundle::executable().context("opencode-native cannot find itself")?;
        let dir = executable.parent().context("opencode-native has no folder")?.to_owned();
        install::check_dir(executable, &dir)?;
        let lock = install::lock(&paths.locks()).map_err(|error| match error {
            lock::Error::Timeout(_) => err!("Another opencode-native upgrade is running"),
            error => error.into(),
        })?;
        // What a killed upgrade left.
        install::sweep(&RealFs, &dir);
        let staging = TempDir::with_prefix(&dir, install::STAGING)
            .with_context(|| format!("Cannot write to {}", dir.display()))?;
        Ok(Install { dir, staging, _lock: lock })
    }
}

/// The newest release with a published SHA256SUMS, and that file. The tags come from GitHub's API, asked again with
/// the ETag of its last answer: a 304 does not count against an authenticated rate limit.
async fn latest(paths: &Paths) -> error::Result<(Version, String)> {
    let file = paths.cache.join("native-upgrade-tags.json");
    let cached = std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice::<Cached>(&bytes).ok());
    let mut request = get(TAGS).header(reqwest::header::ACCEPT, "application/vnd.github+json");
    // Only to the API: release downloads need none, and `fetch` drops it on a redirect to another origin anyway.
    if let Some(token) =
        ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|name| std::env::var(name).ok().filter(|token| !token.is_empty()))
    {
        request = request.bearer_auth(token);
    }
    if let Some(cached) = &cached {
        request = request.header(reqwest::header::IF_NONE_MATCH, &cached.etag);
    }
    let response = send(request).await?;
    let (body, etag) = match (response.status().as_u16(), cached) {
        (304, Some(cached)) => (cached.body, None),
        (200, _) => {
            let etag = response.headers().get(reqwest::header::ETAG).and_then(|etag| etag.to_str().ok());
            let etag = etag.filter(|etag| !etag.is_empty()).map(str::to_owned);
            (text(response).await?, etag)
        }
        (403 | 429, _) => bail!(
            "GitHub's API limits requests without a token. Set GITHUB_TOKEN, or name the version: \
             opencode-native upgrade <version>"
        ),
        (status, _) => bail!("GitHub answered {status} for the list of opencode-native releases"),
    };
    let refs: Vec<Ref> = serde_json::from_str(&body)?;
    if let Some(etag) = etag
        && std::fs::create_dir_all(&paths.cache).is_ok()
    {
        let _ = std::fs::write(&file, serde_json::to_vec(&Cached { etag, body })?);
    }
    let mut versions: Vec<Version> =
        refs.iter().filter_map(|tag| Version::parse(tag.name.strip_prefix("refs/tags/")?)).collect();
    versions.sort_by(|a, b| b.cmp(a));
    // A tag can come before its release is published.
    for version in versions {
        if let Some(sums) = release_sums(&version).await? {
            return Ok((version, sums));
        }
    }
    bail!("opencode-native has no published release")
}

/// GitHub's last answer to [`latest`] that came with an ETag, which a 304 repeats.
#[derive(Serialize, Deserialize)]
struct Cached {
    etag: String,
    body: String,
}

#[derive(Deserialize)]
struct Ref {
    #[serde(rename = "ref")]
    name: String,
}

/// The release's SHA256SUMS; `None` when it is not published.
async fn release_sums(version: &Version) -> error::Result<Option<String>> {
    let url = format!("{RELEASES}/cli-rs-v{version}/SHA256SUMS");
    let response = send(get(&url)).await?;
    match response.status().as_u16() {
        404 => Ok(None),
        200 => Ok(Some(text(response).await?)),
        status => bail!("GitHub answered {status} for {url}"),
    }
}

/// The SHA-256 SHA256SUMS lists for the file `name`, as `sha256sum` writes it.
fn checksum(sums: &str, name: &str) -> Option<String> {
    sums.lines()
        .find_map(|line| line.split_once("  ").filter(|(_, file)| *file == name).map(|(digest, _)| digest.into()))
}

/// Writes `url` to the new file `path` and returns its SHA-256.
async fn download(url: &str, path: &Path) -> error::Result<String> {
    let mut response = send(get(url)).await?;
    if !response.status().is_success() {
        bail!("GitHub answered {} for {url}", response.status().as_u16());
    }
    let mut file = std::fs::File::create_new(path)?;
    let mut hash = Sha256::default();
    let mut size = 0;
    while let Some(chunk) = tokio::time::timeout(STALL, response.chunk()).await.context("The download stalled")?? {
        size += chunk.len() as u64;
        if size > install::MAX_SIZE {
            bail!("The download is over 1 GiB, more than a release");
        }
        hash.update(&chunk);
        file.write_all(&chunk)?;
    }
    Ok(hash.finish())
}

fn get(url: &str) -> reqwest::RequestBuilder {
    http_client().get(url).header(reqwest::header::USER_AGENT, format!("opencode-native/{VERSION}"))
}

async fn send(request: reqwest::RequestBuilder) -> error::Result<reqwest::Response> {
    Ok(tokio::time::timeout(STALL, fetch(request)).await.context("GitHub did not answer")??)
}

async fn text(response: reqwest::Response) -> error::Result<String> {
    Ok(tokio::time::timeout(STALL, response.text()).await.context("GitHub stopped answering")??)
}

/// At every start on Windows, deletes what earlier upgrades left beside this program ([`install::sweep_if_idle`]).
#[cfg(windows)]
pub fn sweep() {
    if let (Some(dir), Ok(paths)) = (opencode_util::bundle::executable().and_then(Path::parent), Paths::from_env()) {
        install::sweep_if_idle(&RealFs, dir, &paths.locks());
    }
}

/// Stops every registered service whose process runs `server`, the `opencode.exe` a swap could not move, handing its
/// terminals to the next one. Whether it stopped any.
#[cfg(windows)]
async fn stop_services(paths: &Paths, server: &Path) -> bool {
    use opencode_service::{discover, stop};
    let files: Vec<_> = discover::scan(&paths.state, &[])
        .into_iter()
        .filter(|file| {
            opencode_local::registration::read(file)
                .is_some_and(|service| discover::process_executable(service.pid).as_deref() == Some(server))
        })
        .collect();
    if !files.is_empty() {
        eprintln!("Stopping the background service, which runs the opencode being replaced...");
    }
    let transport = std::sync::Arc::new(opencode_api::transport::Reqwest::default());
    let mut stopped = false;
    for file in files {
        stopped |= stop::stop(transport.clone(), &file, stop::Pty::Handoff, stop::Poll::default()).await.is_ok();
    }
    stopped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_takes_the_exact_name() {
        let sums = "aaaa  x.tar.gz.sig\nbbbb  x.tar.gz\n";
        assert_eq!(checksum(sums, "x.tar.gz").as_deref(), Some("bbbb"));
        assert_eq!(checksum(sums, "x.tar"), None);
    }
}
