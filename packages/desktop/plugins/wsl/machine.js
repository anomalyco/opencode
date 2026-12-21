// The WSL main side's state machine (Desktop's `machine.ts`), as plain data. WSL itself runs one
// host job at a time (probe the runtime, list distros, install WSL); each distro runs one job
// (probe, install, update OpenCode, start or remove its server), and every completion carries
// the attempt that started it, so a stale one changes nothing. `step` changes the state and
// returns the effects; the controller (`app.js`) runs them.

const machine = {};

function hasOwn(obj, key) {
    return Object.prototype.hasOwnProperty.call(obj, key);
}

machine.create = function create(configured) {
    return {
        runtime: null,
        installed: [],
        online: [],
        distroProbes: {},
        opencodeChecks: {},
        pendingRestart: false,
        configured,
        host: null,
        distros: {},
    };
};

function idle() {
    return { status: "idle", server: { kind: "stopped" } };
}

function distroOf(s, distro) {
    return hasOwn(s.distros, distro) ? s.distros[distro] : idle();
}

function isConfigured(s, distro) {
    for (const c of s.configured) {
        if (c.distro === distro) {
            return true;
        }
    }
    return false;
}

function needsCliCheck(s, distro) {
    const p = hasOwn(s.distroProbes, distro) ? s.distroProbes[distro] : null;
    return (
        p !== null &&
        p.canExecute &&
        p.hasBash &&
        p.hasCurl &&
        (!hasOwn(s.opencodeChecks, distro) || s.opencodeChecks[distro] == null)
    );
}

function without(s, distro) {
    const kept = [];
    for (const c of s.configured) {
        if (c.distro !== distro) {
            kept.push(c);
        }
    }
    s.configured = kept;
    delete s.distros[distro];
    delete s.distroProbes[distro];
    delete s.opencodeChecks[distro];
}

// Clears cached verdicts for non-configured (addable) distros on an explicit refresh, leaving
// configured servers' CLI checks intact so Settings › Servers rows keep their version/status.
// Any in-flight addable probe is resolved and dropped so its stale completion cannot stick.
function clearAddableProbes(s) {
    for (const distro of Object.keys(s.distroProbes)) {
        if (!isConfigured(s, distro)) {
            delete s.distroProbes[distro];
        }
    }
    for (const distro of Object.keys(s.opencodeChecks)) {
        if (!isConfigured(s, distro)) {
            delete s.opencodeChecks[distro];
        }
    }
    const effects = [];
    for (const distro of Object.keys(s.distros)) {
        const d = s.distros[distro];
        if (!isConfigured(s, distro) && d.status === "probing") {
            s.distros[distro] = { status: "idle", server: d.server };
            effects.push(resolve(d.attempt));
        }
    }
    return effects;
}

function configOf(s, id) {
    for (const c of s.configured) {
        if (c.id === id) {
            return c.distro;
        }
    }
    return null;
}

function persist(s) {
    const list = [];
    for (const c of s.configured) {
        list.push({ id: c.id, distro: c.distro });
    }
    return { type: "persist", servers: list };
}

function resolve(attempt) {
    return { type: "resolve", attempt };
}

function reject(attempt, failure) {
    return { type: "reject", attempt, failure };
}

function hostSettled(s, attempt, apply) {
    if (s.host !== attempt) {
        return [];
    }
    apply();
    s.host = null;
    return [resolve(attempt)];
}

function sameServer(a, b) {
    return a.kind === b.kind && a.attempt === b.attempt;
}

// One step: changes `s` and returns what to do.
machine.step = function step(s, e) {
    const t = e.type;
    // A second host request while one runs joins it: the dialog asks again once WSL is idle.
    if (t === "host") {
        if (s.host !== null) {
            return [resolve(e.attempt)];
        }
        s.host = e.attempt;
        const effect = { type: "host", attempt: e.attempt, job: e.job };
        if (e.resetProbes) {
            effect.resetProbes = true;
        }
        return [effect];
    }
    if (t === "runtime.probed") {
        return hostSettled(s, e.attempt, () => {
            s.pendingRestart = s.pendingRestart && !e.runtime.available;
            s.runtime = e.runtime;
        });
    }
    if (t === "runtime.installed") {
        return hostSettled(s, e.attempt, () => {
            s.pendingRestart = !e.runtime.available;
            s.runtime = e.runtime;
        });
    }
    if (t === "distros.listed") {
        let extra = [];
        const effects = hostSettled(s, e.attempt, () => {
            s.installed = e.installed;
            s.online = e.online;
            if (e.resetProbes) {
                extra = clearAddableProbes(s);
            }
        });
        return extra.length > 0 ? effects.concat(extra) : effects;
    }
    if (t === "host.failed") {
        if (s.host !== e.attempt) {
            return [];
        }
        s.host = null;
        return [reject(e.attempt, { kind: "error", message: e.message })];
    }
    if (t === "probe") {
        // The dialog probes what it shows; a distro already running a job is checked again once idle.
        const d = distroOf(s, e.distro);
        if (d.status !== "idle") {
            return [resolve(e.attempt)];
        }
        if (!hasOwn(s.distroProbes, e.distro) || s.distroProbes[e.distro] == null) {
            s.distros[e.distro] = { status: "probing", attempt: e.attempt, server: d.server };
            return [{ type: "probe-distro", distro: e.distro, attempt: e.attempt }];
        }
        if (needsCliCheck(s, e.distro)) {
            s.distros[e.distro] = { status: "probing", attempt: e.attempt, server: d.server };
            return [{ type: "inspect-cli", distro: e.distro, attempt: e.attempt }];
        }
        return [resolve(e.attempt)];
    }
    if (t === "distro.probed") {
        const d = distroOf(s, e.distro);
        if (d.status !== "probing" || d.attempt !== e.attempt) {
            return [];
        }
        s.distroProbes[e.distro] = e.probe;
        if (needsCliCheck(s, e.distro)) {
            return [{ type: "inspect-cli", distro: e.distro, attempt: e.attempt }];
        }
        s.distros[e.distro] = { status: "idle", server: d.server };
        return [resolve(e.attempt)];
    }
    if (t === "cli.inspected") {
        const d = distroOf(s, e.distro);
        if (d.status !== "probing" || d.attempt !== e.attempt) {
            return [];
        }
        s.opencodeChecks[e.distro] = e.check;
        s.distros[e.distro] = { status: "idle", server: d.server };
        return [resolve(e.attempt)];
    }
    if (t === "install-distro") {
        const d = distroOf(s, e.distro);
        if (d.status === "installing") {
            return [resolve(e.attempt)];
        }
        if (isConfigured(s, e.distro)) {
            return [reject(e.attempt, { kind: "already-added", distro: e.distro })];
        }
        if (d.status !== "idle") {
            return [reject(e.attempt, { kind: "busy", distro: e.distro })];
        }
        s.distros[e.distro] = { status: "installing", attempt: e.attempt };
        return [{ type: "install-distro", distro: e.distro, attempt: e.attempt }];
    }
    if (t === "distro.installed") {
        const d = distroOf(s, e.distro);
        if (d.status !== "installing" || d.attempt !== e.attempt) {
            return [];
        }
        s.installed = e.installed;
        s.online = e.online;
        s.distroProbes[e.distro] = e.probe;
        s.distros[e.distro] = idle();
        return [resolve(e.attempt)];
    }
    if (t === "update") {
        // Updating stops the distro's server first, even one still starting, and starts it again
        // once the CLI is installed.
        const d = distroOf(s, e.distro);
        if (d.status === "updating") {
            return [resolve(e.attempt)];
        }
        if (d.status === "starting") {
            s.distros[e.distro] = { status: "updating", attempt: e.attempt };
            return [resolve(d.attempt), { type: "stop", distro: e.distro, attempt: e.attempt, server: d.attempt }];
        }
        if (d.status === "idle" && d.server.kind === "ready") {
            s.distros[e.distro] = { status: "updating", attempt: e.attempt };
            return [{ type: "stop", distro: e.distro, attempt: e.attempt, server: d.server.attempt }];
        }
        if (d.status === "idle") {
            s.distros[e.distro] = { status: "updating", attempt: e.attempt };
            return [{ type: "install-cli", distro: e.distro, attempt: e.attempt }];
        }
        return [reject(e.attempt, { kind: "busy", distro: e.distro })];
    }
    if (t === "cli.installed") {
        // The update's caller hears once the restarted server is up or failed.
        const d = distroOf(s, e.distro);
        if (d.status !== "updating" || d.attempt !== e.attempt) {
            return [];
        }
        s.opencodeChecks[e.distro] = e.check;
        if (!isConfigured(s, e.distro)) {
            s.distros[e.distro] = idle();
            return [resolve(e.attempt)];
        }
        s.distros[e.distro] = { status: "starting", attempt: e.attempt };
        return [{ type: "spawn", distro: e.distro, attempt: e.attempt }];
    }
    if (t === "job.failed") {
        // A failed update leaves the server stopped, so the row offers to start it again.
        const d = distroOf(s, e.distro);
        let nextDistro;
        if (d.status === "probing" && d.attempt === e.attempt) {
            nextDistro = { status: "idle", server: d.server };
        } else if ((d.status === "installing" || d.status === "updating") && d.attempt === e.attempt) {
            nextDistro = idle();
        } else {
            return [];
        }
        if (e.check) {
            s.opencodeChecks[e.distro] = e.check;
        }
        s.distros[e.distro] = nextDistro;
        return [reject(e.attempt, { kind: "error", message: e.message })];
    }
    if (t === "add") {
        // The caller hears once the server is saved; it starts in the background.
        const config = e.config;
        for (const c of s.configured) {
            if (c.id === config.id || c.distro === config.distro) {
                return [reject(e.attempt, { kind: "already-added", distro: config.distro })];
            }
        }
        if (distroOf(s, config.distro).status !== "idle") {
            return [reject(e.attempt, { kind: "busy", distro: config.distro })];
        }
        s.configured.push(config);
        s.distros[config.distro] = { status: "starting", attempt: e.attempt };
        return [
            persist(s),
            { type: "spawn", distro: config.distro, attempt: e.attempt },
            { type: "check-cli", distro: config.distro },
            resolve(e.attempt),
        ];
    }
    if (t === "start") {
        // A start while one is starting or an update will restart it joins that.
        const distro = configOf(s, e.id);
        if (distro === null) {
            return [resolve(e.attempt)];
        }
        const d = distroOf(s, distro);
        if (d.status === "starting" || d.status === "updating") {
            return [resolve(e.attempt)];
        }
        if (d.status === "idle" && d.server.kind === "ready") {
            s.distros[distro] = { status: "starting", attempt: e.attempt };
            return [
                { type: "stop", distro, attempt: e.attempt, server: d.server.attempt },
                { type: "check-cli", distro },
            ];
        }
        if (d.status === "idle") {
            s.distros[distro] = { status: "starting", attempt: e.attempt };
            return [
                { type: "spawn", distro, attempt: e.attempt },
                { type: "check-cli", distro },
            ];
        }
        return [reject(e.attempt, { kind: "busy", distro })];
    }
    if (t === "remove") {
        const distro = configOf(s, e.id);
        if (distro === null) {
            return [resolve(e.attempt)];
        }
        const d = distroOf(s, distro);
        if (d.status === "removing") {
            return [resolve(e.attempt)];
        }
        if (d.status === "starting") {
            s.distros[distro] = { status: "removing", attempt: e.attempt };
            return [resolve(d.attempt), { type: "stop", distro, attempt: e.attempt, server: d.attempt }];
        }
        if (d.status === "idle" && d.server.kind === "ready") {
            s.distros[distro] = { status: "removing", attempt: e.attempt };
            return [{ type: "stop", distro, attempt: e.attempt, server: d.server.attempt }];
        }
        if (d.status === "idle") {
            without(s, distro);
            return [persist(s), resolve(e.attempt)];
        }
        return [reject(e.attempt, { kind: "busy", distro })];
    }
    if (t === "server.stopped") {
        const d = distroOf(s, e.distro);
        if (d.attempt !== e.attempt) {
            return [];
        }
        if (d.status === "starting") {
            return [{ type: "spawn", distro: e.distro, attempt: e.attempt }];
        }
        if (d.status === "updating") {
            return [{ type: "install-cli", distro: e.distro, attempt: e.attempt }];
        }
        if (d.status === "removing") {
            without(s, e.distro);
            return [persist(s), resolve(e.attempt)];
        }
        return [];
    }
    if (t === "server.spawned") {
        // A server that comes up for a start nobody wants any more is stopped by the job that
        // superseded it.
        const d = distroOf(s, e.distro);
        if (d.status !== "starting" || d.attempt !== e.attempt) {
            return [];
        }
        s.distros[e.distro] = {
            status: "idle",
            server: { kind: "ready", attempt: e.attempt, url: e.url, password: e.password },
        };
        return [
            resolve(e.attempt),
            { type: "check-cli", distro: e.distro },
            { type: "log", error: false, message: `wsl sidecar ready ${e.distro} ${e.url}` },
        ];
    }
    if (t === "server.failed") {
        // A failed start answers its callers without an error: the row shows it and offers Retry.
        const d = distroOf(s, e.distro);
        if (d.status !== "starting" || d.attempt !== e.attempt) {
            return [];
        }
        s.distros[e.distro] = { status: "idle", server: { kind: "failed", message: e.message } };
        return [
            resolve(e.attempt),
            { type: "log", error: true, message: `wsl sidecar failed to start ${e.distro}: ${e.message}` },
        ];
    }
    if (t === "server.exited") {
        // Only the live server's exit is a failure; a server a job stopped exits on purpose.
        const d = distroOf(s, e.distro);
        const failed = { kind: "failed", message: e.message };
        const live = { kind: "ready", attempt: e.attempt, url: "", password: "" };
        if (d.status === "idle" && sameServer(d.server, live)) {
            s.distros[e.distro] = { status: "idle", server: failed };
        } else if (d.status === "probing" && sameServer(d.server, live)) {
            s.distros[e.distro] = { status: "probing", attempt: d.attempt, server: failed };
        } else {
            return [];
        }
        return [{ type: "log", error: true, message: `wsl sidecar exited ${e.distro}` }];
    }
    if (t === "cli.checked") {
        // Background checks never overwrite what an update or removal decides.
        const d = distroOf(s, e.distro);
        if (isConfigured(s, e.distro) && d.status !== "updating" && d.status !== "removing") {
            s.opencodeChecks[e.distro] = e.check;
        }
        return [];
    }
    return [];
};

// What windows see (`toServersState`).
machine.published = function published(s) {
    const servers = [];
    for (const c of s.configured) {
        const d = hasOwn(s.distros, c.distro) ? s.distros[c.distro] : null;
        let runtime;
        if (d && d.status === "starting") {
            runtime = { kind: "starting" };
        } else if (d && (d.status === "idle" || d.status === "probing")) {
            const server = d.server;
            if (server.kind === "ready") {
                runtime = { kind: "ready", url: server.url, password: server.password };
            } else if (server.kind === "failed") {
                runtime = { kind: "failed", message: server.message };
            } else {
                runtime = { kind: "stopped" };
            }
        } else {
            runtime = { kind: "stopped" };
        }
        servers.push({ config: { id: c.id, distro: c.distro }, runtime });
    }
    const jobs = {};
    for (const name of Object.keys(s.distros)) {
        const d = s.distros[name];
        if (d.status !== "idle") {
            jobs[name] = d.status;
        }
    }
    return {
        runtime: s.runtime,
        installed: s.installed,
        online: s.online,
        distroProbes: s.distroProbes,
        opencodeChecks: s.opencodeChecks,
        pendingRestart: s.pendingRestart,
        servers,
        hostJob: s.host !== null ? "busy" : "idle",
        distroJobs: jobs,
    };
};

module.exports = machine;
