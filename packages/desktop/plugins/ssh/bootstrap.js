// Remote CLI discovery, install, and startup for the SSH plugin's app half (`bootstrap.ts`).
// Runs sequentially per connection attempt: connects to any running remote service first, then
// tries starting an already-installed CLI, and installs from npm only when no usable CLI starts.

const command = require("./command");
const decode = require("./decode");

const TARBALL_RE = /^https:\/\/registry\.npmjs\.org\/@opencode\/cli-[A-Za-z0-9-]+\/-\/cli-[A-Za-z0-9.+-]+\.tgz$/;
const EXIT_CODE_RE = /^\{"exitCode":(?:-?\d+|null)\}$/;
const SSH_TRANSPORT_RE =
    /^(?:ssh:|Pseudo-terminal|kex_exchange_identification|Connection (?:closed|refused|reset|timed out)|Permission denied|Host key verification failed|REMOTE HOST IDENTIFICATION HAS CHANGED|channel \d+:|ssh_exchange_identification|Corrupted MAC|No route to host|Could not resolve hostname)/im;
const CLI_ERROR_RE = /(?:^|[\r\n])\s*(?:(?:[A-Z][A-Za-z]*)?Error:|error:)/;

function safeExitDetail(detail) {
    return typeof detail === "string" && EXIT_CODE_RE.test(detail.trim()) ? detail.trim() : "";
}

// OpenSSH exits 255 on transport/auth drops and forwards the remote command's exit status
// otherwise. Classify non-255 exits (and explicit CLI errors without an `ssh:` transport banner)
// as `service` failures while preserving the sanitized failure detail.
function serviceOrConnectionFailure(res) {
    if (res.failure.code === "ssh-missing") {
        return res.failure;
    }
    const hasExitCode = res.exitCode !== null && res.exitCode !== undefined;
    if (hasExitCode && res.exitCode !== 255) {
        return command.failure("service", res.failure.detail);
    }
    const text =
        command.diagnosticDetail(res.failure.detail) ||
        command.diagnosticDetail(command.failureDetail(res.exitCode, res.stdout || "", res.stderr || "")) ||
        "";
    if (text.length > 0 && !SSH_TRANSPORT_RE.test(text) && (CLI_ERROR_RE.test(text) || command.isPortInUse(text))) {
        return command.failure("service", res.failure.detail);
    }
    return res.failure;
}

function combineDetail(detail, priorDetail) {
    const current = command.diagnosticDetail(detail);
    const prior = command.diagnosticDetail(priorDetail);
    if (current && prior && current !== prior) {
        return `${current}\n${prior}`;
    }
    return current || prior || safeExitDetail(detail) || safeExitDetail(priorDetail);
}

module.exports = function createBootstrap(deps) {
    const { Http, Server, isActive, ssh, tunnel, fail } = deps;

    async function resolveLatestArchive(platform) {
        const metaUrl = command.latestMetadataUrl(platform);
        if (!metaUrl) {
            return null;
        }
        const res = await Http.FetchAsync({ url: metaUrl, timeout: 15 });
        const body = res && res.ok ? (res.json && typeof res.json === "object" ? res.json : decode(res.text)) : null;
        if (!body || typeof body !== "object" || Array.isArray(body)) {
            return null;
        }
        const latestVersion = typeof body.version === "string" ? body.version.trim() : "";
        if (!latestVersion || latestVersion === "local" || !command.validVersion(latestVersion)) {
            return null;
        }
        const tarball = body.dist && typeof body.dist.tarball === "string" ? body.dist.tarball.trim() : "";
        const url = TARBALL_RE.test(tarball) ? tarball : command.archiveUrl(platform, latestVersion);
        return url ? { version: latestVersion, url } : null;
    }

    async function ensureInstalled(attempt, args, version, url) {
        const check = await ssh(attempt, args, command.versionScript(`"${command.binaryPath(version)}"`), 600);
        if (!check) {
            return { stopped: true };
        }
        if (check.ok && command.parseVersion(check.stdout) !== null) {
            return { ok: true };
        }
        const installed = await ssh(attempt, args, command.installScript(version, url), 600);
        if (!installed) {
            return { stopped: true };
        }
        return installed;
    }

    // `bootstrap.ts`: connect to any running remote service regardless of version; else start an
    // already-installed remote CLI without forcing a version match; only install from npm when no
    // usable CLI is on the host, falling back to npm `latest` for unpublished/dev builds.
    return async function bootstrap(attempt, target) {
        const args = command.sshArgs(target);
        args.push(target.host, "sh -l -s");
        const found = await ssh(attempt, args, command.discoverScript(), 600);
        if (!found) {
            return;
        }
        if (!found.ok) {
            fail(attempt, found.failure);
            return;
        }
        const r = command.parseRegistration(found.stdout);
        if (r) {
            await tunnel(attempt, target, r.url, r.password);
            return;
        }
        let lastServiceDetail = "";
        const discoveredCli = command.parseCli(found.stdout);
        if (discoveredCli) {
            const startedExisting = await ssh(attempt, args, command.startCliScript(discoveredCli), 600);
            if (!startedExisting) {
                return;
            }
            if (startedExisting.ok) {
                const registration = command.parseRegistration(startedExisting.stdout);
                if (registration) {
                    await tunnel(attempt, target, registration.url, registration.password);
                    return;
                }
            } else {
                const existingFailure = serviceOrConnectionFailure(startedExisting);
                if (
                    startedExisting.failure.code === "ssh-missing" ||
                    (existingFailure.code === "connection" && startedExisting.exitCode === 255)
                ) {
                    fail(attempt, existingFailure);
                    return;
                }
                if (command.isPortInUse(startedExisting.failure.detail)) {
                    fail(attempt, command.failure("service", startedExisting.failure.detail));
                    return;
                }
                lastServiceDetail = startedExisting.failure.detail || "";
            }
        }
        const probe = await ssh(attempt, args, command.PROBE_SCRIPT, 600);
        if (!probe) {
            return;
        }
        let platform = null;
        if (probe.ok) {
            for (const line of probe.stdout.split(/[\r\n]+/)) {
                const m = line.match(/^OPENCODE_REMOTE_TARGET=(.*)$/);
                if (m) {
                    platform = m[1];
                }
            }
        }
        if (!platform || !command.latestMetadataUrl(platform)) {
            fail(attempt, command.failure("platform", combineDetail(platform || "", lastServiceDetail)));
            return;
        }
        const rawVersion = Server.Version() || "";
        let installVersion = rawVersion !== "local" && command.validVersion(rawVersion) ? rawVersion : null;
        let installUrl = installVersion ? command.archiveUrl(platform, installVersion) : null;
        if (installVersion && installUrl) {
            const installed = await ensureInstalled(attempt, args, installVersion, installUrl);
            if (installed.stopped) {
                return;
            }
            if (!installed.ok) {
                const head = await Http.FetchAsync({ url: installUrl, method: "HEAD", timeout: 30 });
                if (!isActive(attempt)) {
                    return;
                }
                if (head.status === 404) {
                    installVersion = null;
                    installUrl = null;
                } else {
                    fail(attempt, command.failure("install", combineDetail(installed.failure.detail, lastServiceDetail)));
                    return;
                }
            }
        }
        if (!installVersion || !installUrl) {
            const latest = await resolveLatestArchive(platform);
            if (!isActive(attempt)) {
                return;
            }
            if (!latest) {
                fail(attempt, command.failure("unpublished", combineDetail(rawVersion, lastServiceDetail)));
                return;
            }
            installVersion = latest.version;
            installUrl = latest.url;
            const installed = await ensureInstalled(attempt, args, installVersion, installUrl);
            if (installed.stopped) {
                return;
            }
            if (!installed.ok) {
                fail(attempt, command.failure("install", combineDetail(installed.failure.detail, lastServiceDetail)));
                return;
            }
        }
        const started = await ssh(attempt, args, command.startScript(installVersion), 600);
        if (!started) {
            return;
        }
        if (!started.ok) {
            const failure = serviceOrConnectionFailure(started);
            fail(
                attempt,
                failure.code === "service"
                    ? command.failure("service", combineDetail(failure.detail, lastServiceDetail))
                    : failure
            );
            return;
        }
        const registration = command.parseRegistration(started.stdout);
        if (!registration) {
            const detail = command.failureDetail(0, started.stdout, "");
            fail(attempt, command.failure("service", combineDetail(detail, lastServiceDetail)));
            return;
        }
        await tunnel(attempt, target, registration.url, registration.password);
    };
};
