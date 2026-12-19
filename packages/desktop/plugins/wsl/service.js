// Shared WSL `opencode serve --service` adoption and probing for the WSL plugin's app half
// (mirrors `packages/desktop/plugins/ssh/bootstrap.js`). Runs `runtime.serviceSidecarScript`,
// strips registration sentinel blocks across streaming chunks so passwords never reach logs,
// probes `/api/info` within `runtime.SERVICE_PROBE_TIMEOUT` with a PID match guard against
// cross-OS port collisions, and falls back cleanly (killing only the watcher process) on error.

const runtime = require("./runtime");

const MAX_REG_BUFFER = 262144;
const service = {};

function isPositiveInt(value) {
    return typeof value === "number" && Number.isFinite(value) && Math.floor(value) === value && value > 0;
}

service.infoProbeRequest = function infoProbeRequest(url, password, timeout) {
    const req = { url: `${url}/api/info`, timeout };
    if (typeof password === "string" && password.length > 0) {
        req.basicAuth = { user: "opencode", password };
    }
    return req;
};

service.isHealthyInfo = function isHealthyInfo(answer) {
    return (
        answer !== null &&
        answer !== undefined &&
        answer.ok === true &&
        answer.status === 200 &&
        answer.json !== null &&
        answer.json !== undefined &&
        typeof answer.json === "object" &&
        !Array.isArray(answer.json)
    );
};

// Rejects cross-OS loopback port collisions (e.g. a Windows server bound to the same port).
// Fails closed whenever `expectedPid` is a positive integer: `/api/info` must be a JSON object
// whose `pid` is that exact positive integer (matching `probe.rs:234-239`).
service.pidMatches = function pidMatches(info, expectedPid) {
    if (!isPositiveInt(expectedPid)) {
        return true;
    }
    return (
        info !== null &&
        info !== undefined &&
        typeof info === "object" &&
        !Array.isArray(info) &&
        isPositiveInt(info.pid) &&
        info.pid === expectedPid
    );
};

// True when a response explicitly reports a different positive integer PID (used to fail fast on
// `503` without waiting out startup retry when another OpenCode process owns the port).
service.hasWrongPid = function hasWrongPid(info, expectedPid) {
    return (
        isPositiveInt(expectedPid) &&
        info !== null &&
        info !== undefined &&
        typeof info === "object" &&
        !Array.isArray(info) &&
        isPositiveInt(info.pid) &&
        info.pid !== expectedPid
    );
};

// A starting daemon returns HTTP `503` while already holding a live registration.
service.isRetryableStatus = function isRetryableStatus(answer, expectedPid, allowNetworkError) {
    const status = answer ? answer.status : 0;
    if (status === 0) {
        return allowNetworkError === true;
    }
    return status === 503 && !service.hasWrongPid(answer.json, expectedPid);
};

// Streaming stdout collector for `serviceSidecarScript`: strips complete, split-chunk, and
// unterminated registration blocks from returned log text while capturing the first complete
// registration block (bounded to `MAX_REG_BUFFER`).
service.createRegistrationCollector = function createRegistrationCollector(marker) {
    const valid = typeof marker === "string" && marker.length > 0;
    const begin = valid ? `__OC_WSL_REG_BEGIN_${marker}__` : "";
    const end = valid ? `__OC_WSL_REG_END_${marker}__` : "";
    const endLine = `\n${end}\n`;
    const endPrefix = `${end}\n`;
    let inBlock = false;
    let carry = "";
    let regBuf = "";
    const collector = {
        done: !valid,
        registration: null,
        clear() {
            regBuf = "";
            collector.registration = null;
        },
        push(chunk) {
            if (typeof chunk !== "string" || chunk.length === 0) {
                return "";
            }
            if (!valid) {
                return chunk;
            }
            let buf = carry + chunk;
            carry = "";
            let safe = "";
            while (buf.length > 0) {
                if (inBlock) {
                    const stop = buf.indexOf(end);
                    if (stop === -1) {
                        carry = buf.length >= end.length ? buf.slice(buf.length - (end.length - 1)) : buf;
                        break;
                    }
                    buf = buf.slice(stop + end.length);
                    inBlock = false;
                } else {
                    const start = buf.indexOf(begin);
                    if (start !== -1) {
                        safe += buf.slice(0, start);
                        buf = buf.slice(start + begin.length);
                        inBlock = true;
                    } else {
                        const max = Math.min(buf.length, begin.length - 1);
                        let hold = 0;
                        for (let n = max; n >= 1; n -= 1) {
                            if (begin.startsWith(buf.slice(buf.length - n))) {
                                hold = n;
                                break;
                            }
                        }
                        safe += hold > 0 ? buf.slice(0, buf.length - hold) : buf;
                        carry = hold > 0 ? buf.slice(buf.length - hold) : "";
                        break;
                    }
                }
            }
            if (!collector.done) {
                if (regBuf.length + chunk.length <= MAX_REG_BUFFER) {
                    regBuf += chunk;
                } else {
                    const bIdx = regBuf.indexOf(begin);
                    regBuf =
                        bIdx === -1
                            ? (regBuf.slice(Math.max(0, regBuf.length - (begin.length + 1))) + chunk).slice(-MAX_REG_BUFFER)
                            : (regBuf.slice(bIdx) + chunk).slice(0, MAX_REG_BUFFER);
                }
                const norm = regBuf.replace(/\r\n?/g, "\n");
                if (norm.includes(endLine) || norm.startsWith(endPrefix)) {
                    const raw = regBuf;
                    regBuf = "";
                    collector.done = true;
                    collector.registration = runtime.parseServiceRegistration(raw, marker);
                }
            }
            return safe;
        },
    };
    return collector;
};

// Returns `adopt(side, attempt, path, serviceEnv, channel)` -> `"adopted" | "stopped" | "fallback"`.
service.createAdopter = function createAdopter(deps) {
    const { program, Process, Http, System, isActive, isStopped, onStopped, appendOutput, onExit, onAdopted, log, wait } =
        deps;
    return async function adopt(side, attempt, path, serviceEnv, channel) {
        const marker = System.RandomId();
        const collector = service.createRegistrationCollector(marker);
        const proc = Process.Spawn({
            program,
            args: runtime.inDistro(["bash", "-se"], side.distro),
            stdin: runtime.serviceSidecarScript(path, marker, serviceEnv, channel),
            env: { WSL_UTF8: "1" },
        });
        side.process = proc;
        side.mode = "service";
        let settled = false;
        let exited = false;
        let exitCode = "null";
        const outConn = proc.Output.Connect((stream, text) => {
            if (side.process !== proc) {
                return;
            }
            const safe = stream === "stdout" ? collector.push(text) : text;
            if (safe.length > 0) {
                appendOutput(side, stream, safe);
            }
        });
        const exitConn = proc.Exited.Connect((exit) => {
            exited = true;
            exitCode = exit && exit.code !== null && exit.code !== undefined ? String(exit.code) : "null";
            if (settled && side.process === proc) {
                onExit(attempt, exit);
            }
        });
        const teardown = (reason) => {
            settled = true;
            collector.clear();
            outConn.Disconnect();
            exitConn.Disconnect();
            if (side.process === proc) {
                side.process = null;
            }
            proc.Kill();
            side.url = "";
            side.password = "";
            side.pid = 0;
            side.mode = "standalone";
            side.tail = [];
            if (reason && isActive(attempt, side)) {
                log(false, `wsl service adopt fallback for ${side.distro}: ${reason}`);
            }
            if (isStopped(attempt, side)) {
                onStopped(attempt, side);
                return "stopped";
            }
            return isActive(attempt, side) ? "fallback" : "stopped";
        };
        try {
            const regDeadline = System.Now() + runtime.HEALTH_TIMEOUT * 1000;
            while (!collector.done && !exited && isActive(attempt, side) && side.process === proc && System.Now() < regDeadline) {
                await wait(0.05);
            }
            if (!isActive(attempt, side) || side.process !== proc) {
                return teardown(null);
            }
            if (!collector.done) {
                return teardown(exited ? `service script exited (code ${exitCode})` : "timed out waiting for service registration");
            }
            const reg = collector.registration;
            collector.clear();
            if (!reg) {
                return teardown("invalid or empty service registration");
            }
            const probeDeadline = System.Now() + runtime.SERVICE_PROBE_TIMEOUT * 1000;
            while (true) {
                if (exited || !isActive(attempt, side) || side.process !== proc) {
                    return teardown(exited ? `watcher exited during probe (code ${exitCode})` : null);
                }
                const remaining = (probeDeadline - System.Now()) / 1000;
                if (remaining <= 0) {
                    return teardown("probe timed out");
                }
                const answer = await Http.FetchAsync(service.infoProbeRequest(reg.url, reg.password, Math.max(0.1, remaining)));
                if (exited || !isActive(attempt, side) || side.process !== proc) {
                    return teardown(exited ? `watcher exited during probe (code ${exitCode})` : null);
                }
                if (service.isHealthyInfo(answer)) {
                    if (!service.pidMatches(answer.json, reg.pid)) {
                        return teardown(`probe pid mismatch (expected ${reg.pid}, got ${answer.json.pid})`);
                    }
                    side.url = reg.url;
                    side.password = reg.password;
                    side.pid = reg.pid;
                    side.ready = true;
                    side.readyAt = System.Now();
                    settled = true;
                    onAdopted(attempt, side);
                    return "adopted";
                }
                if (answer && answer.status === 503 && service.hasWrongPid(answer.json, reg.pid)) {
                    return teardown(`probe pid mismatch (expected ${reg.pid}, got ${answer.json.pid})`);
                }
                if (!service.isRetryableStatus(answer, reg.pid, true)) {
                    return teardown(`probe failed (status ${answer ? answer.status : 0})`);
                }
                if (System.Now() >= probeDeadline) {
                    return teardown("probe timed out");
                }
                await wait(0.2);
            }
        } catch (err) {
            if (!settled) {
                teardown(null);
            }
            throw err;
        }
    };
};

module.exports = service;
