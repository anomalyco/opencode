// The SSH plugin's app half (Desktop's `main.ts`, `controller.ts`, `bootstrap.ts`): once per
// process. It owns the connections' machine (`machine.js`) and runs its effects: a connect
// parses the target, opens a sign-in listener (`Askpass`), resolves where `ssh` goes
// (`ssh -G`), finds or installs and starts the host's OpenCode service and reads its
// registration, forwards a free local port to it through an `ssh -L` tunnel, and waits for
// `/api/info` to answer. Every step is a process the host supervises; a stop kills them and
// closes the listener. Windows reach it through the `ssh` contract.

const plugin = require("@opencode/plugin");
const machine = require("./machine");
const command = require("./command");
const decode = require("./decode");
const createBootstrap = require("./bootstrap");

const UNCACHEABLE_PROMPT_RE = /verification code|one-time|otp|token|authenticator|2fa|mfa/i;
const EXIT_CODE_RE = /^\{"exitCode":(?:-?\d+|null)\}$/;
const hasOwn = (obj, key) => obj != null && Object.prototype.hasOwnProperty.call(obj, key);
function cacheableSecretKey(prompt) {
    if (!prompt || prompt.Secret !== true || typeof prompt.Prompt !== "string") return null;
    const key = prompt.Prompt.trim();
    return key.length > 0 && !UNCACHEABLE_PROMPT_RE.test(key) ? key : null;
}
function resetProcSecrets(conn, clearAll) {
    conn.pendingSecrets = clearAll || !conn.pendingSecrets ? null : Object.create(null);
    conn.replayedOnProc = clearAll || !conn.replayedOnProc ? null : new Set();
    if (clearAll) conn.verifiedSecrets = null;
}

// How long a started service has to answer, from the tunnel's start or the last prompt.
const READY_SECONDS = 30;
const RESULTS_KEPT = 64;

module.exports = plugin.defineApp((ctx) => {
    const Process = ctx.GetService("Process");
    const Http = ctx.GetService("Http");
    const Store = ctx.GetService("Store");
    const Contracts = ctx.GetService("Contracts");
    const Console = ctx.GetService("Console");
    const System = ctx.GetService("System");
    const Server = ctx.GetService("Server");
    const App = ctx.GetService("App");
    const I18n = ctx.GetService("I18n");
    const Askpass = ctx.GetService("Askpass");

    const program = App.Platform === "windows" ? "ssh.exe" : "ssh";
    const canCacheSecrets = (conn) => App.Platform === "windows" && conn.control === null;

    // The saved hosts (`servers`); earlier versions saved them as JSON text.
    const saved = Store.Value("servers", []);
    function readSaved() {
        let value = saved.Get();
        if (typeof value === "string") {
            value = decode(value);
        }
        const out = [];
        if (Array.isArray(value)) {
            for (const c of value) {
                if (c !== null && typeof c === "object" && typeof c.id === "string" && typeof c.target === "string") {
                    out.push({ id: c.id, target: c.target, name: typeof c.name === "string" ? c.name : "" });
                }
            }
        }
        return out;
    }

    // Forgotten servers keep their id/targetKey so re-adding the same SSH host reuses its
    // server key (`ssh:<id>`), preserving pinned projects and Recent/Archived sessions.
    const forgotten = Store.Value("forgotten", []);
    function readForgotten() {
        let value = forgotten.Get();
        if (typeof value === "string") {
            value = decode(value);
        }
        const out = [];
        if (Array.isArray(value)) {
            for (const f of value) {
                if (
                    f !== null &&
                    typeof f === "object" &&
                    typeof f.id === "string" &&
                    f.id.length > 0 &&
                    f.id.length <= 80 &&
                    /^[A-Za-z0-9-]+$/.test(f.id) &&
                    typeof f.target === "string" &&
                    f.target.trim().length > 0
                ) {
                    const target = f.target.trim();
                    out.push({ id: f.id, target, targetKey: command.targetKey(target) });
                }
            }
        }
        return out.length > machine.FORGOTTEN_LIMIT ? out.slice(-machine.FORGOTTEN_LIMIT) : out;
    }

    const state = machine.create(readSaved(), readForgotten());
    const conns = {};
    const retries = {};
    const resolving = {};
    const results = {};
    const order = [];
    let calls = 0;
    let revision = 0;
    const source = ctx.AddServerSource({
        id: "ssh",
        title: I18n.T("label"),
        order: 2,
        reconnect: (id) => {
            task.spawn(async () => {
                await resolve(id);
            });
        },
    });
    let provided = null;

    function publish() {
        const servers = machine.published(state);
        const entries = [];
        for (const item of servers) {
            if (item.saved) {
                const stage = item.stage;
                const entry = {
                    id: item.config.id,
                    name: command.name(item.config),
                    label: I18n.T("label"),
                    state:
                        stage === "connecting"
                            ? "starting"
                            : stage === "authentication"
                              ? "auth"
                              : stage === "ready" || stage === "failed"
                                ? stage
                                : "stopped",
                    // Every saved host is in the app's registry, up or not, as Desktop lists it
                    // (renderer.tsx sets no `listed`): Home shows its lock, spinner or red dot.
                    listed: true,
                    // Its tunnel keeps it reachable: a check of a new port shows the spinner.
                    managed: true,
                };
                if (item.http !== null && item.http !== undefined) {
                    entry.http = item.http;
                }
                entries.push(entry);
            }
        }
        source.SetEntries(entries, true);
        revision += 1;
        provided = Contracts.Provide("ssh", {
            servers,
            forgotten: state.forgotten.map((f) => ({ id: f.id, target: f.target, targetKey: f.targetKey })),
            revision,
            results,
            request: (kind, payload) => request(kind, payload),
        });
    }

    function finish(id, err) {
        const key = String(id);
        results[key] = err !== null && err !== undefined ? { error: err } : {};
        order.push(key);
        while (order.length > RESULTS_KEPT) {
            delete results[order.shift()];
        }
    }

    function utf8ByteLength(str) {
        let bytes = 0;
        for (let i = 0; i < str.length; i += 1) {
            const cp = str.codePointAt(i);
            if (cp <= 0x7f) {
                bytes += 1;
            } else if (cp <= 0x7ff) {
                bytes += 2;
            } else if (cp <= 0xffff) {
                bytes += 3;
            } else {
                bytes += 4;
                i += 1;
            }
        }
        return bytes;
    }

    // Unix ControlMaster socket path (Official `packages/gui-plugins/src/ssh/controller.ts:107-114`):
    // macOS caps `sun_path` at 104 UTF-8 bytes and OpenSSH appends a ~17-byte suffix while binding.
    // A fresh random suffix prevents multiplexing onto a stale `ControlPersist=60` master after crash.
    function controlPath() {
        if (App.Platform === "windows") {
            return null;
        }
        const rand = System.RandomId().replace(/-/g, "").slice(0, 12);
        const dir = typeof App.TempDir === "function" ? App.TempDir() : "";
        const base = dir ? dir.replace(/\/+$/, "") : "";
        const candidate = base ? `${base}/s-${rand}` : "";
        if (candidate && utf8ByteLength(candidate) <= 84) {
            return candidate;
        }
        return `/tmp/oc-ssh-${rand}`;
    }

    function closeControl(control, host) {
        if (!control || !host) {
            return;
        }
        // Spawn detached so plugin disposal or quit never reaps `-O exit` before it closes the master.
        Process.Spawn({
            program,
            args: ["-o", `ControlPath=${control}`, "-O", "exit", host],
            timeout: 2,
            detached: true,
        });
    }

    function stopConn(attempt) {
        const conn = conns[attempt];
        if (!conn) {
            return;
        }
        delete conns[attempt];
        const control = conn.control;
        const host = conn.host;
        conn.control = null;
        resetProcSecrets(conn, true);
        for (const p of conn.processes) {
            p.Kill();
        }
        if (conn.tunnel) {
            conn.tunnel.Kill();
        }
        if (conn.listener) {
            conn.listener.Close();
        }
        closeControl(control, host);
    }

    function fail(attempt, failure) {
        const conn = conns[attempt];
        if (!conn) {
            return;
        }
        stopConn(attempt);
        const raw = typeof failure.detail === "string" ? failure.detail.trim() : "";
        const detail = command.diagnosticDetail(raw) || (EXIT_CODE_RE.test(raw) ? raw : "");
        Console.Error(`[ssh] connect failed (${failure.code}): ${detail}`);
        dispatch({ type: "failed", id: conn.id, attempt, code: failure.code, detail });
    }

    // Runs `ssh args` (with `stdin`) for `attempt`: its stdout, or why it failed. The attempt's
    // sign-in listener answers its prompts. Its stderr goes to a file: Windows' OpenSSH never
    // exits after logging to a stderr pipe.
    async function ssh(attempt, args, stdin, timeout) {
        const conn = conns[attempt];
        if (!conn) {
            return null;
        }
        resetProcSecrets(conn);
        const spawnOpts = {
            program,
            args,
            stdin,
            timeout,
            stderrFile: true,
        };
        if (conn.listener) {
            spawnOpts.env = conn.listener.Env;
        }
        const process = Process.Spawn(spawnOpts);
        conn.processes.push(process);
        const stdout = [];
        const stderr = [];
        process.Output.Connect((stream, text) => {
            if (stream === "stderr") {
                stderr.push(text);
            } else {
                stdout.push(text);
            }
        });
        const exit = await process.WaitAsync();
        // A stopped attempt's steps end unheard.
        if (!conns[attempt]) {
            return null;
        }
        const succeeded = !exit.error && !exit.timedOut && exit.code === 0;
        if (succeeded && canCacheSecrets(conn) && conn.pendingSecrets && conn.verifiedSecrets) {
            for (const key of Object.keys(conn.pendingSecrets)) conn.verifiedSecrets[key] = conn.pendingSecrets[key];
        }
        resetProcSecrets(conn);
        const out = stdout.join("");
        const err = stderr.join("");
        if (exit.error) {
            return { ok: false, exitCode: null, stdout: out, stderr: err, failure: command.failure("ssh-missing", exit.error) };
        }
        if (exit.timedOut) {
            return { ok: false, exitCode: null, stdout: out, stderr: err, failure: command.failure("connection", "timed out") };
        }
        if (exit.code === 0) return { ok: true, stdout: out, stderr: err };
        const exitCode = exit.code ?? null;
        return { ok: false, exitCode, stdout: out, stderr: err, failure: command.failure("connection", command.failureDetail(exitCode, out, err)) };
    }

    // Aligns with `HttpBase::apply_auth` and `probe::probe_with` (`probe.rs:72-77,201-202`):
    // omit Basic auth when no password is set, and accept any HTTP 200 JSON `/api/info` body
    // without blocking on server version mismatch.
    function infoProbeRequest(http) {
        const req = {
            url: `${http.url}/api/info`,
            timeout: 2,
        };
        if (typeof http.password === "string" && http.password.length > 0) {
            req.basicAuth = { user: "opencode", password: http.password };
        }
        return req;
    }

    function isHealthyInfo(answer) {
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
    }

    async function health(attempt, http) {
        while (true) {
            let conn = conns[attempt];
            if (!conn) {
                return;
            }
            const answer = await Http.FetchAsync(infoProbeRequest(http));
            conn = conns[attempt];
            if (!conn) {
                return;
            }
            if (isHealthyInfo(answer)) {
                // Prompts only come while signing in: the listener closes once the tunnel is up.
                if (conn.listener) {
                    conn.listener.Close();
                    conn.listener = null;
                }
                resetProcSecrets(conn, true);
                dispatch({ type: "ready", id: conn.id, attempt, http });
                return;
            }
            let authenticating = false;
            for (const r of state.servers) {
                if (r.phase.kind === "authenticating" && r.phase.attempt === attempt) {
                    authenticating = true;
                }
            }
            if (!authenticating && System.Now() - conn.deadline >= READY_SECONDS * 1000) {
                fail(attempt, command.failure("service", command.diagnosticDetail(conn.tail) || ""));
                return;
            }
            await task.wait(0.1);
        }
    }

    // Forwards a free local port to the service and waits for it to answer.
    async function tunnel(attempt, target, url, password) {
        const [host, port] = command.remoteAddress(url);
        if (!host || port === null) {
            fail(attempt, command.failure("service"));
            return;
        }
        const localPort = System.FreePort();
        if (localPort === null || localPort === undefined) {
            fail(attempt, command.failure("connection"));
            return;
        }
        const conn = conns[attempt];
        if (!conn) {
            return;
        }
        resetProcSecrets(conn);
        const spawnOpts = {
            program,
            args: command.tunnelArgs(target, localPort, host, port),
            keepStdin: true,
            stderrFile: true,
        };
        if (conn.listener) {
            spawnOpts.env = conn.listener.Env;
        }
        const process = Process.Spawn(spawnOpts);
        conn.tunnel = process;
        process.Output.Connect((stream, text) => {
            const c = conns[attempt];
            if (c && stream === "stderr") {
                c.tail = (c.tail + text).slice(-8192);
            }
        });
        // The tunnel closing fails the attempt, which the machine reads as a ready server that dropped.
        process.Exited.Connect((exit) => {
            const c = conns[attempt];
            if (!c) {
                return;
            }
            const detail = command.failureDetail(exit.code, "", c.tail || "");
            fail(attempt, command.failure("connection", detail));
        });
        conn.deadline = System.Now();
        const http =
            typeof password === "string" && password.length > 0
                ? { url: `http://127.0.0.1:${localPort}`, password }
                : { url: `http://127.0.0.1:${localPort}` };
        await health(attempt, http);
    }

    const bootstrap = createBootstrap({ Http, Server, isActive: (a) => Boolean(conns[a]), ssh, tunnel, fail });

    async function connect(id, attempt, config) {
        const cacheSecrets = App.Platform === "windows";
        const conn = {
            id,
            listener: null,
            prompts: {},
            processes: [],
            tunnel: null,
            control: null,
            host: null,
            tail: "",
            deadline: System.Now(),
            pendingSecrets: cacheSecrets ? Object.create(null) : null,
            verifiedSecrets: cacheSecrets ? Object.create(null) : null,
            replayedOnProc: cacheSecrets ? new Set() : null,
        };
        conns[attempt] = conn;
        try {
            const listener = Askpass.Listen();
            conn.listener = listener;
            listener.Prompted.Connect((prompt) => {
                if (!conns[attempt] || !conn.listener) {
                    prompt.Respond(null);
                    return;
                }
                const key = canCacheSecrets(conn) ? cacheableSecretKey(prompt) : null;
                if (key && ((conn.replayedOnProc && conn.replayedOnProc.has(key)) || hasOwn(conn.pendingSecrets, key))) {
                    if (conn.verifiedSecrets) delete conn.verifiedSecrets[key];
                    if (conn.pendingSecrets) delete conn.pendingSecrets[key];
                } else if (key && hasOwn(conn.verifiedSecrets, key)) {
                    if (conn.replayedOnProc) conn.replayedOnProc.add(key);
                    conn.deadline = System.Now();
                    prompt.Respond(conn.verifiedSecrets[key]);
                    return;
                }
                conn.prompts[prompt.Id] = prompt;
                conn.deadline = System.Now();
                dispatch({
                    type: "prompt.received",
                    id,
                    attempt,
                    prompt: { id: prompt.Id, text: prompt.Prompt, confirm: !prompt.Secret },
                });
            });
            listener.Cleared.Connect((promptId) => {
                delete conn.prompts[promptId];
                if (conns[attempt]) {
                    conn.deadline = System.Now();
                    dispatch({ type: "prompt.cleared", id, attempt, prompt: promptId });
                }
            });
        } catch {
            // Askpass unavailable; proceed without prompt listener.
        }
        const target = command.parseTarget(config.target);
        if (!target) {
            fail(attempt, command.failure("input"));
            return;
        }
        // Share one Unix SSH master across discovery/install/tunnel so password/2FA prompts once
        // (`packages/gui-plugins/src/ssh/controller.ts:107-114`), unless the target overrides it.
        const control =
            !command.hasOption(target.args, "controlmaster") && !command.hasOption(target.args, "controlpath")
                ? controlPath()
                : null;
        if (control) {
            conn.control = control;
            conn.host = target.host;
            resetProcSecrets(conn, true);
            target.args.unshift(
                "-o",
                "ControlMaster=auto",
                "-o",
                "ControlPersist=60",
                "-o",
                `ControlPath=${control}`
            );
        }
        const args = command.sshArgs(target);
        args.push("-G", target.host);
        const resolved = await ssh(attempt, args, "", 10);
        if (!resolved) {
            return;
        }
        if (resolved.ok) {
            const lines = resolved.stdout.split(/[\r\n]+/);
            const field = (key) => {
                const prefix = key + " ";
                for (const line of lines) {
                    if (line.startsWith(prefix)) {
                        return line.slice(prefix.length);
                    }
                }
                return null;
            };
            const host = field("hostname");
            if (host !== null) {
                dispatch({
                    type: "destination.resolved",
                    id,
                    attempt,
                    destination: `${field("user") || ""}@${host}:${field("port") || "22"}`,
                });
            }
        }
        await bootstrap(attempt, target);
    }

    function run(effect) {
        const t = effect.type;
        if (t === "save") {
            saved.Set(effect.configs);
        } else if (t === "save.forgotten") {
            forgotten.Set(effect.forgotten);
        } else if (t === "attempt.stop") {
            const r = retries[effect.attempt];
            if (r !== undefined) {
                task.cancel(r);
                delete retries[effect.attempt];
            }
            stopConn(effect.attempt);
        } else if (t === "attempt.respond") {
            const conn = conns[effect.attempt];
            const prompt = conn && conn.prompts[effect.prompt];
            if (prompt) {
                const key = canCacheSecrets(conn) ? cacheableSecretKey(prompt) : null;
                if (key && conn.pendingSecrets && typeof effect.value === "string") conn.pendingSecrets[key] = effect.value;
                prompt.Respond(effect.value);
            }
        } else if (t === "retry.schedule") {
            retries[effect.attempt] = task.delay(machine.RETRY_DELAY, () => {
                delete retries[effect.attempt];
                dispatch({ type: "retry.due", id: effect.id, attempt: effect.attempt });
            });
        } else if (t === "attempt.start") {
            task.spawn(async () => {
                await connect(effect.id, effect.attempt, effect.config);
            });
        }
    }

    const queue = [];
    let draining = false;
    function dispatch(event) {
        queue.push(event);
        if (draining) {
            return;
        }
        draining = true;
        try {
            while (queue.length > 0) {
                for (const effect of machine.step(state, queue.shift())) {
                    run(effect);
                }
            }
        } finally {
            draining = false;
        }
        publish();
    }

    function findServer(id) {
        for (const r of state.servers) {
            if (r.config.id === id) {
                return r;
            }
        }
        return null;
    }

    // Sleep/wake & dropped-stream recovery (Official `packages/gui-plugins/src/ssh/controller.ts:344-365`):
    // probe the active tunnel with a 2 s timeout and restart immediately if dead rather than waiting
    // ~45 s for OpenSSH ServerAlive keepalives to time out.
    async function resolve(id) {
        const r = findServer(id);
        if (!r) {
            return;
        }
        const p = r.phase;
        if (p.kind === "ready" && p.http) {
            const attempt = p.attempt;
            if (resolving[id] === attempt) {
                return;
            }
            resolving[id] = attempt;
            try {
                const answer = await Http.FetchAsync(infoProbeRequest(p.http));
                if (isHealthyInfo(answer)) {
                    return;
                }
                const now = findServer(id);
                if (now && now.phase.kind === "ready" && now.phase.attempt === attempt) {
                    dispatch({ type: "reconnect", id, attempt });
                }
            } finally {
                if (resolving[id] === attempt) {
                    delete resolving[id];
                }
            }
            return;
        }
        if (
            (p.kind === "failed" && p.retry !== null && p.retry !== undefined) ||
            (p.kind === "disconnected" && r.saved !== null && r.saved !== undefined)
        ) {
            dispatch({ type: "reconnect", id });
        }
    }

    // A window's request: its outcome shows in the contract's `results` under the id returned.
    function request(kind, p) {
        calls += 1;
        const id = calls;
        if (kind === "start") {
            dispatch({
                type: "start",
                config: { id: p.id, target: p.target, name: p.name || "" },
                background: p.background === true,
            });
        } else if (kind === "resolve") {
            task.spawn(async () => {
                await resolve(p.id);
            });
        } else if (kind === "respond") {
            dispatch({ type: "respond", id: p.id, prompt: p.prompt, value: p.value });
        } else if (kind === "cancel") {
            dispatch({ type: "cancel", id: p.id });
        } else if (kind === "forget") {
            dispatch({ type: "forget", id: p.id });
        } else {
            finish(id, `unknown request ${kind}`);
            publish();
            return id;
        }
        finish(id, null);
        publish();
        return id;
    }

    publish();

    // The saved hosts restore in the background, once at launch.
    task.spawn(() => {
        for (const r of state.servers) {
            if (r.saved !== null && r.saved !== undefined && r.phase.kind === "disconnected") {
                dispatch({ type: "start", config: r.config, background: true });
            }
        }
    });

    if (App.BeforeQuit) {
        App.BeforeQuit.Connect(() => {
            for (const attempt of Object.keys(conns)) {
                stopConn(attempt);
            }
        });
    }

    ctx.Disposing.Connect(() => {
        for (const attempt of Object.keys(conns)) {
            stopConn(attempt);
        }
        if (provided) {
            provided.Withdraw();
        }
    });
});
