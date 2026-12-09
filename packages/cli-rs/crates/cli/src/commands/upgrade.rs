//! `upgrade` replaces this opencode-native's folder with a `cli-rs-v` release from GitHub (deviation D01-upgrade).

mod install;
mod version;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use opencode_api::transport::{fetch, http_client};
use opencode_local::lock;
use opencode_local::paths::Paths;
use opencode_util::error::{self, Context as _};
use opencode_util::hash::Sha256;
use opencode_util::temp::TempDir;
use opencode_util::{bail, err};
use serde::{Deserialize, Serialize};

use super::Context;
use super::client::block_on;
use crate::args::UpgradeArgs;
use crate::help::VERSION;
use crate::output::print;
use version::Version;

/// The target this binary was built for, and so the archive it updates from.
const TARGET: &str = env!("OPENCODE_NATIVE_TARGET");
/// The targets each release has an archive for (`release-cli-rs.yml`).
const TARGETS: [&str; 5] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
];
const RELEASES: &str = "https://github.com/anomalyco/opencode/releases/download";
const TAGS: &str = "https://api.github.com/repos/anomalyco/opencode/git/matching-refs/tags/cli-rs-v";
/// How long GitHub may leave a request, or a download, without a byte.
const STALL: Duration = Duration::from_secs(30);

pub fn run(_context: &Context, args: &UpgradeArgs) -> error::Result<()> {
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
    let install = if args.check { None } else { Some(Install::prepare(&paths)?) };
    block_on(async {
        let (version, sums) = match &wanted {
            Some(version) => (
                version.clone(),
                release_sums(version).await?.with_context(|| format!("There is no release {version}"))?,
            ),
            None => latest(&paths).await?,
        };
        if wanted.is_none() && Version::parse(VERSION).is_some_and(|current| current >= version) {
            return print(&format!("opencode-native {VERSION} is up to date\n"));
        }
        let name = format!("opencode-native-{version}-{TARGET}");
        let expected = checksum(&sums, &format!("{name}.tar.gz"))
            .with_context(|| format!("Release {version} has no archive for {TARGET}"))?;
        let Some(install) = install else {
            return print(&format!(
                "opencode-native {version} is available (this is {VERSION}); `opencode-native upgrade {version}` \
                 installs it\n"
            ));
        };
        eprintln!("Downloading opencode-native {version} for {TARGET}...");
        let staging = install.staging.path();
        let archive = staging.join(format!("{name}.tar.gz"));
        let digest = download(&format!("{RELEASES}/cli-rs-v{version}/{name}.tar.gz"), &archive).await?;
        let unpacked = install::unpack(&archive, &digest, &expected, staging, &name)?;
        // Windows cannot delete a running program, so the old ones wait in `.old` for `sweep`.
        let backup = match cfg!(windows) {
            true => install.dir.join(".old").join(staging.file_name().unwrap_or_default()),
            false => staging.join("backup"),
        };
        let swapped = install::swap(&install.dir, &unpacked, &backup);
        // A scanner or the background service can hold the old `opencode.exe` past the retries.
        #[cfg(windows)]
        let swapped = match swapped {
            Err(_) if stop_service(&paths, &install.dir.join(opencode_util::bundle::SERVER)).await => {
                install::swap(&install.dir, &unpacked, &backup)
            }
            swapped => swapped,
        };
        swapped?;
        print(&format!("Installed opencode-native {version} in {} (was {VERSION})\n", install.dir.display()))
    })?
}

/// The folder an upgrade replaces, checked before anything downloads, with the lock that keeps a second upgrade out
/// and a staging folder inside it, which goes when this drops.
struct Install {
    dir: PathBuf,
    staging: TempDir,
    _lock: lock::Lock,
}

impl Install {
    fn prepare(paths: &Paths) -> error::Result<Install> {
        if VERSION == "local" || VERSION.starts_with("0.0.0-") {
            bail!("This opencode-native is a development build ({VERSION}); rebuild it to update it");
        }
        // The real folder: a link on `PATH` to the release's opencode-native updates the release beside its target.
        let executable = std::env::current_exe()?;
        let executable = opencode_util::path::realpath(&executable).unwrap_or(executable);
        let dir = executable.parent().context("opencode-native has no folder")?.to_owned();
        install::check_dir(&executable, &dir)?;
        let options = lock::Options { timeout: Duration::ZERO, ..Default::default() };
        let lock = lock::acquire(&paths.locks(), "native-upgrade", &options).map_err(|error| match error {
            lock::Error::Timeout(_) => err!("Another opencode-native upgrade is running"),
            error => error.into(),
        })?;
        let staging = TempDir::new_in(&dir).with_context(|| format!("Cannot write to {}", dir.display()))?;
        Ok(Install { dir, staging, _lock: lock })
    }
}

/// The newest release with a published SHA256SUMS, and that file. The tags come from GitHub's API, asked again with
/// the ETag of its last answer: a 304 does not count against an authenticated rate limit.
async fn latest(paths: &Paths) -> error::Result<(Version, String)> {
    let file = paths.cache.join("native-upgrade-tags.json");
    let cached: Option<Cached> = std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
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
    let body = match (response.status().as_u16(), cached) {
        (304, Some(cached)) => cached.body,
        (200, _) => {
            let etag = response.headers().get(reqwest::header::ETAG).and_then(|etag| etag.to_str().ok());
            let etag = etag.unwrap_or_default().to_owned();
            let body = response.text().await?;
            if std::fs::create_dir_all(&paths.cache).is_ok() {
                let _ = std::fs::write(&file, serde_json::to_vec(&Cached { etag, body: body.clone() })?);
            }
            body
        }
        (403 | 429, _) => bail!(
            "GitHub's API limits requests without a token. Set GITHUB_TOKEN, or name the version: \
             opencode-native upgrade <version>"
        ),
        (status, _) => bail!("GitHub answered {status} for the list of opencode-native releases"),
    };
    let refs: Vec<Ref> = serde_json::from_str(&body)?;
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

/// GitHub's last answer to [`latest`], which a 304 repeats.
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
        200 => Ok(Some(response.text().await?)),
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
    while let Some(chunk) = tokio::time::timeout(STALL, response.chunk()).await.context("The download stalled")?? {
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

/// Deletes what earlier upgrades left in `.old` beside this program, except programs that still run. At every start,
/// so before `upgrade` too; one failed lookup when there is nothing.
#[cfg(windows)]
pub fn sweep() {
    let Some(old) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(".old"))) else { return };
    let Ok(entries) = std::fs::read_dir(&old) else { return };
    for entry in entries.flatten() {
        let _ = std::fs::remove_dir_all(entry.path());
    }
    let _ = std::fs::remove_dir(&old);
}

/// Stops the registered service whose process runs `server`, the `opencode.exe` a swap could not move, handing its
/// terminals to the next one. Whether it stopped one.
#[cfg(windows)]
async fn stop_service(paths: &Paths, server: &Path) -> bool {
    use opencode_service::{discover, stop};
    let Some(file) = discover::scan(&paths.state, &[]).into_iter().find(|file| {
        opencode_local::registration::read(file)
            .is_some_and(|service| discover::process_executable(service.pid).as_deref() == Some(server))
    }) else {
        return false;
    };
    eprintln!("Stopping the background service, which runs the opencode being replaced...");
    let transport = std::sync::Arc::new(opencode_api::transport::Reqwest::default());
    stop::stop(transport, &file, stop::Pty::Handoff, stop::Poll::default()).await.is_ok()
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
