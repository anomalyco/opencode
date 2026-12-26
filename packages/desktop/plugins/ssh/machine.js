// The SSH main side's state machine (Desktop's `main-machine.ts`): each server's connection,
// fenced by the attempt that started it. An interactive attempt (a window asked) shows its
// sign-in prompts; a background one (a saved server restored at launch) pauses in
// `authentication` at its first. A saved server that fails for a reason another try can fix
// reconnects by itself, five times, 3 s apart. `step` changes the state and returns the effects.

const command = require("./command");

const machine = {};

machine.RETRY_LIMIT = 5;
machine.RETRY_DELAY = 3;
machine.FORGOTTEN_LIMIT = 64;

function validId(id) {
    return typeof id === "string" && id.length > 0 && id.length <= 80 && /^[A-Za-z0-9-]+$/.test(id);
}

machine.create = function create(configs, forgotten) {
    const servers = [];
    const activeIds = new Set();
    for (const c of configs) {
        servers.push({ config: c, saved: { ...c }, destination: null, phase: { kind: "disconnected" } });
        activeIds.add(c.id);
    }
    const tombstones = [];
    if (Array.isArray(forgotten)) {
        for (const f of forgotten) {
            if (
                f === null ||
                typeof f !== "object" ||
                !validId(f.id) ||
                activeIds.has(f.id) ||
                typeof f.target !== "string"
            ) {
                continue;
            }
            const target = f.target.trim();
            if (target.length === 0) {
                continue;
            }
            const targetKey = command.targetKey(target);
            const prev = tombstones.findIndex((entry) => entry.id === f.id);
            if (prev !== -1) {
                tombstones.splice(prev, 1);
            }
            tombstones.push({ id: f.id, target, targetKey });
        }
    }
    if (tombstones.length > machine.FORGOTTEN_LIMIT) {
        tombstones.splice(0, tombstones.length - machine.FORGOTTEN_LIMIT);
    }
    return { issued: 0, servers, forgotten: tombstones };
};

// What windows see of a server (`SshItem.stage`).
machine.stage = function stage(r) {
    const k = r.phase.kind;
    if (k === "authenticating") {
        return "authentication";
    }
    return k;
};

machine.prompt = function prompt(r) {
    return r.phase.kind === "authenticating" ? r.phase.prompt : null;
};

machine.http = function http(r) {
    return r.phase.kind === "ready" ? r.phase.http : null;
};

machine.error = function error(r) {
    return r.phase.kind === "failed" ? r.phase.code : null;
};

function active(phase) {
    if (phase.kind === "connecting" || phase.kind === "authenticating") {
        return [phase.attempt, phase.failures, phase.resting];
    }
    return [null, 0, null];
}

function find(s, id) {
    for (let i = 0; i < s.servers.length; i += 1) {
        if (s.servers[i].config.id === id) {
            return i;
        }
    }
    return -1;
}

function save(s) {
    const list = [];
    for (const r of s.servers) {
        if (r.saved !== null && r.saved !== undefined) {
            list.push({ id: r.saved.id, target: r.saved.target, name: r.saved.name });
        }
    }
    return { type: "save", configs: list };
}

function saveForgotten(s) {
    const list = [];
    for (const f of s.forgotten) {
        list.push({ id: f.id, target: f.target, targetKey: f.targetKey });
    }
    return { type: "save.forgotten", forgotten: list };
}

// Stops whatever runs for a server: its connect, its tunnel, its retry.
function halt(phase) {
    if (phase.kind === "connecting" || phase.kind === "authenticating" || phase.kind === "ready") {
        return [{ type: "attempt.stop", attempt: phase.attempt }];
    }
    if (phase.kind === "failed" && phase.retry !== null && phase.retry !== undefined) {
        return [{ type: "attempt.stop", attempt: phase.retry }];
    }
    return [];
}

function restingOf(phase) {
    if (phase.kind === "connecting" || phase.kind === "authenticating") {
        return phase.resting;
    }
    if (phase.kind === "authentication") {
        return { kind: "authentication" };
    }
    if (phase.kind === "failed") {
        return { kind: "failed", code: phase.code, detail: phase.detail, failures: phase.failures };
    }
    return { kind: "disconnected" };
}

function rest(r) {
    if (r.kind === "failed") {
        return { kind: "failed", code: r.code, detail: r.detail, failures: r.failures, retry: null };
    }
    return r;
}

function failed(s, i, reported, detail, failures) {
    let code = reported;
    if (detail.includes("REMOTE HOST IDENTIFICATION HAS CHANGED") || detail.includes("Host key verification failed")) {
        code = "host-key";
    } else if (detail.includes("spawn") && detail.includes("ENOENT")) {
        code = "ssh-missing";
    }
    // A failed attempt shows the saved server again, not the target it tried.
    const r = s.servers[i];
    r.config = r.saved !== null && r.saved !== undefined ? { ...r.saved } : r.config;
    // Only a saved server reconnects by itself, and only from failures another try can fix.
    const fixable = !(
        code === "input" ||
        code === "platform" ||
        code === "unpublished" ||
        code === "host-key" ||
        code === "ssh-missing" ||
        (code === "service" && command.isPortInUse(detail))
    );
    const retry =
        r.saved !== null &&
        r.saved !== undefined &&
        failures < machine.RETRY_LIMIT &&
        fixable &&
        !detail.includes("Permission denied");
    if (!retry) {
        r.phase = { kind: "failed", code, detail, failures, retry: null };
        return [];
    }
    s.issued += 1;
    const attempt = s.issued;
    r.phase = { kind: "failed", code, detail, failures, retry: attempt };
    return [{ type: "retry.schedule", id: r.config.id, attempt }];
}

machine.step = function step(s, e) {
    const t = e.type;
    if (t === "start") {
        const config = e.config;
        const id = config.id;
        if (!validId(id)) {
            return [];
        }
        const at = find(s, id);
        const phase = at !== -1 ? s.servers[at].phase : { kind: "disconnected" };
        // A background restore joins a server already connecting or up.
        if (e.background && (active(phase)[0] !== null || phase.kind === "ready")) {
            return [];
        }
        s.issued += 1;
        const attempt = s.issued;
        const clean = { id, target: config.target.trim(), name: config.name.trim() };
        const failures = phase.kind === "failed" && e.background ? phase.failures : 0;
        const record = {
            config: clean,
            saved: at !== -1 ? s.servers[at].saved : null,
            destination: at !== -1 ? s.servers[at].destination : null,
            phase: {
                kind: "connecting",
                attempt,
                interactive: !e.background,
                failures,
                resting: restingOf(phase),
            },
        };
        if (at !== -1) {
            s.servers[at] = record;
        } else {
            s.servers.push(record);
        }
        const effects = halt(phase);
        effects.push({ type: "attempt.start", id, attempt, config: clean });
        return effects;
    }
    if (t === "cancel") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const [attempt, , resting] = active(s.servers[i].phase);
        const saved = s.servers[i].saved;
        if (attempt === null) {
            if (saved === null || saved === undefined) {
                const r = s.servers.splice(i, 1)[0];
                return halt(r.phase);
            }
            return [];
        }
        // A server the window was adding is gone with its attempt.
        if (saved === null || saved === undefined) {
            s.servers.splice(i, 1);
        } else {
            s.servers[i].config = { ...saved };
            s.servers[i].phase = rest(resting);
        }
        return [{ type: "attempt.stop", attempt }];
    }
    if (t === "forget") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const r = s.servers.splice(i, 1)[0];
        const effects = halt(r.phase);
        if (r.saved !== null && r.saved !== undefined) {
            const target = r.saved.target.trim();
            if (validId(r.saved.id) && target.length > 0) {
                const prev = s.forgotten.findIndex((f) => f.id === r.saved.id);
                if (prev !== -1) {
                    s.forgotten.splice(prev, 1);
                }
                s.forgotten.push({ id: r.saved.id, target, targetKey: command.targetKey(target) });
                if (s.forgotten.length > machine.FORGOTTEN_LIMIT) {
                    s.forgotten.splice(0, s.forgotten.length - machine.FORGOTTEN_LIMIT);
                }
            }
            effects.push(save(s));
            effects.push(saveForgotten(s));
        }
        return effects;
    }
    if (t === "reconnect") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const r = s.servers[i];
        const p = r.phase;
        // Replace a ready attempt whose health probe failed, or wake a saved/retrying host immediately.
        const canRestart =
            (p.kind === "ready" && (e.attempt === undefined || p.attempt === e.attempt)) ||
            (p.kind === "failed" && p.retry !== null && p.retry !== undefined) ||
            (p.kind === "disconnected" && r.saved !== null && r.saved !== undefined);
        if (!canRestart) {
            return [];
        }
        s.issued += 1;
        const attempt = s.issued;
        const config = r.saved !== null && r.saved !== undefined ? { ...r.saved } : { ...r.config };
        const failures = p.kind === "failed" ? p.failures : 0;
        r.config = config;
        r.phase = {
            kind: "connecting",
            attempt,
            interactive: false,
            failures,
            resting: restingOf(p),
        };
        const effects = halt(p);
        effects.push({ type: "attempt.start", id: e.id, attempt, config });
        return effects;
    }
    if (t === "retry.due") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const p = s.servers[i].phase;
        if (p.kind !== "failed" || p.retry !== e.attempt) {
            return [];
        }
        s.issued += 1;
        const attempt = s.issued;
        s.servers[i].phase = {
            kind: "connecting",
            attempt,
            interactive: false,
            failures: p.failures,
            resting: { kind: "failed", code: p.code, detail: p.detail, failures: p.failures },
        };
        return [{ type: "attempt.start", id: e.id, attempt, config: s.servers[i].config }];
    }
    if (t === "respond") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const p = s.servers[i].phase;
        if (p.kind === "authenticating" && p.prompt.id === e.prompt) {
            return [{ type: "attempt.respond", attempt: p.attempt, prompt: e.prompt, value: e.value }];
        }
        return [];
    }
    if (t === "failed") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const p = s.servers[i].phase;
        let failures;
        if (p.kind === "ready" && p.attempt === e.attempt) {
            failures = 0;
        } else {
            const [a, f] = active(p);
            if (a !== e.attempt) {
                return [];
            }
            failures = f;
        }
        return failed(s, i, e.code, e.detail, failures + 1);
    }
    if (t === "destination.resolved") {
        const i = find(s, e.id);
        if (i !== -1 && active(s.servers[i].phase)[0] === e.attempt) {
            s.servers[i].destination = e.destination;
        }
        return [];
    }
    if (t === "prompt.received") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const p = s.servers[i].phase;
        // A background attempt has nobody to answer: the server waits for the user to sign in.
        if (p.kind === "connecting" && p.attempt === e.attempt && !p.interactive) {
            s.servers[i].phase = { kind: "authentication" };
            return [{ type: "attempt.stop", attempt: e.attempt }];
        }
        if ((p.kind === "connecting" || p.kind === "authenticating") && p.attempt === e.attempt) {
            s.servers[i].phase = {
                kind: "authenticating",
                attempt: e.attempt,
                failures: p.failures,
                resting: p.resting,
                prompt: e.prompt,
            };
        }
        return [];
    }
    if (t === "prompt.cleared") {
        const i = find(s, e.id);
        if (i === -1) {
            return [];
        }
        const p = s.servers[i].phase;
        if (p.kind === "authenticating" && p.attempt === e.attempt && p.prompt.id === e.prompt) {
            s.servers[i].phase = {
                kind: "connecting",
                attempt: e.attempt,
                interactive: true,
                failures: p.failures,
                resting: p.resting,
            };
        }
        return [];
    }
    if (t === "ready") {
        const i = find(s, e.id);
        if (i === -1 || active(s.servers[i].phase)[0] !== e.attempt) {
            return [];
        }
        const r = s.servers[i];
        r.saved = { ...r.config };
        r.phase = { kind: "ready", attempt: e.attempt, http: e.http };
        const effects = [save(s)];
        const before = s.forgotten.length;
        if (before > 0) {
            s.forgotten = s.forgotten.filter((f) => f.id !== r.config.id);
            if (s.forgotten.length !== before) {
                effects.push(saveForgotten(s));
            }
        }
        return effects;
    }
    return [];
};

// What windows see (`SshState.servers`).
machine.published = function published(s) {
    const list = [];
    for (const r of s.servers) {
        const p = r.phase;
        list.push({
            config: r.config,
            saved: r.saved !== null && r.saved !== undefined,
            destination: r.destination,
            stage: machine.stage(r),
            http: machine.http(r),
            prompt: machine.prompt(r),
            retrying: p.kind === "failed" && p.retry !== null && p.retry !== undefined,
            detail: p.detail || "",
            error: machine.error(r),
            attempt: active(p)[0],
        });
    }
    return list;
};

module.exports = machine;
