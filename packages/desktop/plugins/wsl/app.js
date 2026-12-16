// The WSL plugin's app half (Desktop's `main.ts`, `servers.ts`, `sidecar.ts`): once per process,
// whatever the number of windows. It owns the machine (`machine.js`), runs its effects as
// `wsl.exe` processes and health checks, saves the configured distros, lists their servers as
// the `wsl` server source, and shares its state and requests with the window halves as the
// `wsl` contract. A window asks with `request`, which returns a call id; the call's outcome
// shows in the contract's `results` once it settles.

const plugin = require("@opencode/plugin");
const machine = require("./machine");
const runtime = require("./runtime");
const decode = require("./decode");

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

    // `wsl.exe` from System32, or `--wsl-exe` (a missing one reads as WSL not installed).
    const program = App.Arg("wsl-exe") || "wsl.exe";
    const packaged = App.Channel !== "local";

    // The saved distros (`servers`), read leniently: a record without a distro is skipped, one
    // without an id gets `wsl:<distro>`. Earlier versions saved them as JSON text.
    const saved = Store.Value("servers", { servers: [] });
    function readSaved() {
        let value = saved.Get();
        if (typeof value === "string") {
            value = decode(value);
        }
        const out = [];
        const list =
            value !== null && typeof value === "object" && Array.isArray(value.servers) ? value.servers : [];
        for (const s of list) {
            if (s !== null && typeof s === "object" && typeof s.distro === "string" && s.distro.length > 0) {
                const id = typeof s.id === "string" && s.id.length > 0 ? s.id : `wsl:${s.distro}`;
                out.push({ id, distro: s.distro });
            }
        }
        return out;
    }

    const state = machine.create(readSaved());
    let issued = 0;
    const calls = {};
    const waiters = {};
    const results = {};
    const order = [];
    const sidecars = {};

    const source = ctx.AddServerSource({ id: "wsl", title: I18n.T("server.label"), order: 1 });
    let provided = null;

    function log(isError, message) {
        if (isError) {
            Console.Error(`[wsl] ${message}`);
        } else {
            Console.Log(`[wsl] ${message}`);
        }
    }

    function publish() {
        const published = machine.published(state);
        const entries = [];
        for (const item of published.servers) {
            const rt = item.runtime;
            const kind = rt.kind;
            // Report an active CLI update as `starting` on the host entry so dormancy keeps the
            // window half awake through the `Kill()` -> `Exited` -> `install-cli` handoff while
            // `published.servers` keeps its unchanged `runtime.kind` for Settings › Servers UI.
            const updating = published.distroJobs && published.distroJobs[item.config.distro] === "updating";
            const entry = {
                id: item.config.distro,
                name: item.config.distro,
                label: I18n.T("server.label"),
                state:
                    kind === "ready"
                        ? "ready"
                        : kind === "starting" || updating
                          ? "starting"
                          : kind === "failed"
                            ? "failed"
                            : "stopped",
                // A distro joins the app's servers once its server is up; settings lists it before that.
                listed: kind === "ready",
            };
            if (kind === "ready") {
                entry.http = { url: rt.url, password: rt.password };
            }
            entries.push(entry);
        }
        source.SetEntries(entries, true);
        provided = Contracts.Provide("wsl", {
            state: published,
            results,
            request: (kind, arg) => dispatchRequest(kind, arg),
        });
    }

    // A window's request settles: its outcome goes into the contract, the oldest drop out.
    function finish(id, err) {
        delete calls[id];
        const key = String(id);
        results[key] = err !== null && err !== undefined ? { error: err } : {};
        order.push(key);
        while (order.length > RESULTS_KEPT) {
            delete results[order.shift()];
        }
    }

    function settle(attempt, err) {
        const id = waiters[attempt];
        if (id === undefined) {
            return;
        }
        delete waiters[attempt];
        const call = calls[id];
        if (!call) {
            return;
        }
        call.pending -= 1;
        call.error = call.error || err;
        if (call.pending <= 0) {
            finish(id, call.error);
        }
    }

    function failureText(f) {
        if (f.kind === "busy") {
            return I18n.T("error.busy", { distro: f.distro });
        }
        if (f.kind === "already-added") {
            return I18n.T("error.alreadyAdded", { distro: f.distro });
        }
        return f.message;
    }

    function nextAttempt() {
        issued += 1;
        return issued;
    }

    // Runs `wsl.exe args`: its output, or why it didn't run.
    // `WSL_UTF8=1` makes `wsl.exe` emit UTF-8 instead of BOM-less UTF-16LE (avoiding chunk/CJK mojibake).
    async function wsl(args, timeout) {
        const out = await Process.RunAsync({ program, args, timeout, env: { WSL_UTF8: "1" } });
        if (out.timedOut) {
            return [
                null,
                I18n.T("error.commandTimeout", { command: program, args: args.join(" "), timeout: timeout * 1000 }),
            ];
        }
        if (out.error) {
            return [null, out.error];
        }
        return [out, null];
    }

    async function probeRuntime() {
        const [out, err] = await wsl(["--version"], runtime.TIMEOUT);
        if (!out) {
            return { available: false, error: err };
        }
        if (out.ok) {
            return { available: true, version: runtime.firstLine(out.stdout) };
        }
        return { available: false, error: runtime.failed(out, I18n.T("error.unavailable")) };
    }

    // `--list --verbose` and `--list --online`, both at once.
    // Cold machines with 0 installed distros return non-zero from `--list --verbose` -> `installed = []`.
    // Offline machines fail `--list --online` -> `online = []` while preserving installed distros.
    async function listDistros() {
        const [[out1, err1], [out2, err2]] = await Promise.all([
            wsl(["--list", "--verbose"], runtime.TIMEOUT),
            wsl(["--list", "--online"], runtime.TIMEOUT),
        ]);
        let installed = null;
        let installedErr = err1;
        if (out1) {
            if (out1.ok) {
                installed = runtime.parseInstalled(out1.stdout);
                installedErr = null;
            } else if (runtime.isNoInstalledDistros(out1)) {
                installed = [];
                installedErr = null;
            } else {
                installedErr = runtime.failed(out1, I18n.T("error.listInstalled"));
            }
        }
        let online = null;
        let onlineErr = err2;
        if (out2) {
            if (out2.ok) {
                online = runtime.parseOnline(out2.stdout);
                onlineErr = null;
            } else {
                onlineErr = runtime.failed(out2, I18n.T("error.listOnline"));
            }
        }
        if (installed !== null) {
            if (online === null && onlineErr) {
                log(false, `wsl --list --online failed (continuing with installed distros): ${onlineErr}`);
            }
            return [installed, online || [], null];
        }
        return [null, null, installedErr || onlineErr];
    }

    // Can the distro run commands, and does it have bash and curl.
    async function probeDistro(name) {
        const [out, err] = await wsl(runtime.inDistro(["/bin/true"], name), runtime.TIMEOUT);
        const failure = out ? runtime.failed(out, I18n.T("error.executeDistro")) : err;
        if (failure) {
            return { name, canExecute: false, hasBash: false, hasCurl: false, error: failure };
        }
        async function has(tool) {
            const [o] = await wsl(
                runtime.sh(`command -v ${tool} >/dev/null && printf yes || printf no`, name),
                runtime.TIMEOUT
            );
            return o !== null && o.ok && runtime.summarize(o.stdout) === "yes";
        }
        return { name, canExecute: true, hasBash: await has("bash"), hasCurl: await has("curl") };
    }

    // Where the distro's OpenCode is and what version it runs. Any version that runs will do.
    async function inspectCli(distro) {
        const [out, err] = await wsl(runtime.sh(runtime.DISCOVER_SCRIPT, distro), runtime.TIMEOUT);
        if (!out) {
            return [null, err];
        }
        if (!out.ok) {
            return [null, runtime.failed(out, I18n.T("error.executeDistro"))];
        }
        const path = runtime.firstLine(out.stdout);
        if (!path) {
            return [{ distro, error: I18n.T("error.opencodeMissing") }, null];
        }
        const [v] = await wsl(runtime.sh(runtime.versionScript(runtime.quote(path)), distro), runtime.TIMEOUT);
        const version = v && v.ok ? runtime.parseVersion(v.stdout) : null;
        if (!version) {
            return [{ distro, resolvedPath: path, error: I18n.T("error.opencodeCannotRun") }, null];
        }
        return [{ distro, resolvedPath: path, version }, null];
    }

    async function hostJob(attempt, job) {
        if (job === "probe-runtime") {
            dispatch({ type: "runtime.probed", attempt, runtime: await probeRuntime() });
            return;
        }
        if (job === "refresh-distros") {
            const [installed, online, err] = await listDistros();
            if (err) {
                dispatch({ type: "host.failed", attempt, message: err });
                return;
            }
            dispatch({ type: "distros.listed", attempt, installed, online });
            return;
        }
        // WSL itself, elevated through PowerShell (preferring %SystemRoot%\System32\wsl.exe when present).
        const script =
            "$ErrorActionPreference = 'Stop'; $wsl = if ($env:SystemRoot -and (Test-Path (Join-Path $env:SystemRoot 'System32\\wsl.exe'))) { Join-Path $env:SystemRoot 'System32\\wsl.exe' } else { 'wsl.exe' }; $process = Start-Process -FilePath $wsl -Verb RunAs -ArgumentList @('--install','--no-distribution') -Wait -PassThru; if ($null -ne $process.ExitCode) { exit $process.ExitCode }";
        const out = await Process.RunAsync({
            program: "powershell.exe",
            args: ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script],
            timeout: runtime.INSTALL_TIMEOUT,
        });
        const failed = runtime.failed(out, I18n.T("error.installWsl"));
        if (failed) {
            dispatch({ type: "host.failed", attempt, message: failed });
            return;
        }
        dispatch({ type: "runtime.installed", attempt, runtime: await probeRuntime() });
    }

    async function installDistro(distro, attempt) {
        const [out, err] = await wsl(["--install", "-d", distro, "--web-download", "--no-launch"], runtime.INSTALL_TIMEOUT);
        const failed = out ? runtime.failed(out, I18n.T("error.installDistro", { distro })) : err;
        if (failed) {
            dispatch({ type: "job.failed", distro, attempt, message: failed });
            return;
        }
        const [installed, online, listErr] = await listDistros();
        if (listErr) {
            dispatch({ type: "job.failed", distro, attempt, message: listErr });
            return;
        }
        dispatch({
            type: "distro.installed",
            distro,
            attempt,
            installed,
            online,
            probe: await probeDistro(distro),
        });
    }

    async function installCli(distro, attempt) {
        const script = runtime.installScript(Server.Version() || "");
        if (!script) {
            dispatch({ type: "job.failed", distro, attempt, message: I18n.T("error.installOpencode") });
            return;
        }
        const [out, err] = await wsl(runtime.inDistro(["bash", "-lc", script], distro), runtime.INSTALL_TIMEOUT);
        const failed = out ? runtime.failed(out, I18n.T("error.installOpencode")) : err;
        if (failed) {
            dispatch({ type: "job.failed", distro, attempt, message: failed });
            return;
        }
        const [check, checkErr] = await inspectCli(distro);
        if (!check) {
            dispatch({ type: "job.failed", distro, attempt, message: checkErr || "" });
            return;
        }
        if (check.error == null) {
            dispatch({ type: "cli.installed", distro, attempt, check });
            return;
        }
        dispatch({ type: "job.failed", distro, attempt, message: check.error, check });
    }

    // ---- Sidecars (`sidecar.ts`) ------------------------------------------------------------

    // Its stops, answered now that its server is gone.
    function stopped(side) {
        for (const stop of side.stops) {
            dispatch({ type: "server.stopped", distro: side.distro, attempt: stop });
        }
    }

    function failStart(attempt, message) {
        const side = sidecars[attempt];
        if (!side) {
            return;
        }
        delete sidecars[attempt];
        if (side.stops.length > 0) {
            stopped(side);
            return;
        }
        dispatch({ type: "server.failed", distro: side.distro, attempt, message });
    }

    // Polls `/api/info` until it answers, the start is stopped, or 30 s pass.
    async function healthCheck(attempt) {
        while (true) {
            let side = sidecars[attempt];
            if (!side || side.stops.length > 0 || !side.process || side.failure) {
                return;
            }
            const answer = await Http.FetchAsync({
                url: `${side.url}/api/info`,
                basicAuth: { user: "opencode", password: side.password },
                timeout: 3,
            });
            side = sidecars[attempt];
            if (!side || side.stops.length > 0 || !side.process || side.failure) {
                return;
            }
            if (answer.ok) {
                side.ready = true;
                dispatch({ type: "server.spawned", distro: side.distro, attempt, url: side.url, password: side.password });
                return;
            }
            if (System.Now() - side.started >= runtime.HEALTH_TIMEOUT * 1000) {
                side.failure = I18n.T("error.healthTimeout", { distro: side.distro, timeout: runtime.HEALTH_TIMEOUT * 1000 });
                if (side.process) {
                    side.process.Kill();
                }
                return;
            }
            await task.wait(0.1);
        }
    }

    function onExit(attempt, exit) {
        const side = sidecars[attempt];
        if (!side) {
            return;
        }
        delete sidecars[attempt];
        if (side.stops.length > 0) {
            stopped(side);
            return;
        }
        const code = exit.code !== null && exit.code !== undefined ? String(exit.code) : "null";
        if (side.ready) {
            dispatch({
                type: "server.exited",
                distro: side.distro,
                attempt,
                message: I18n.T("error.serverExited", { code, signal: "null" }),
            });
            return;
        }
        let message = side.failure;
        if (!message) {
            let output = side.tail.length > 0 ? "\n" + side.tail.join("\n") : "";
            if (exit.error) {
                output += "\n" + exit.error;
            }
            message = I18n.T("error.serverExitedBeforeHealthy", { code, signal: "null", output });
        }
        dispatch({ type: "server.failed", distro: side.distro, attempt, message });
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

    // Probes a shared WSL service over Windows loopback (with Basic auth when set) so we never
    // attach to an unrelated server or another distro sharing the same forwarded port.
    async function probeSharedService(attempt, url, password) {
        const req = { url: `${url}/api/info`, timeout: runtime.SERVICE_PROBE_TIMEOUT };
        if (typeof password === "string" && password.length > 0) {
            req.basicAuth = { user: "opencode", password };
        }
        for (let i = 0; i < 3; i += 1) {
            const side = sidecars[attempt];
            if (!side || side.stops.length > 0) {
                return false;
            }
            const answer = await Http.FetchAsync(req);
            if (isHealthyInfo(answer)) {
                return true;
            }
            // Auth rejection means another server owns this forwarded port; don't retry.
            if (answer && (answer.status === 401 || answer.status === 403)) {
                return false;
            }
            if (i < 2) {
                await task.wait(0.2);
            }
        }
        return false;
    }

    // Attaches to a healthy shared WSL `opencode service` registration and spawns a zero-CPU PID
    // watcher so WSL2 stays awake while Desktop is open and exit transitions fire immediately
    // without terminating the shared service when Desktop closes.
    function attachSharedService(attempt, reg) {
        const side = sidecars[attempt];
        if (!side || side.stops.length > 0) {
            return false;
        }
        const watchScript = runtime.watchPidScript(reg.pid);
        if (!watchScript) {
            return false;
        }
        side.mode = "shared";
        side.url = reg.url;
        side.password = reg.password;
        side.ready = true;
        const process = Process.Spawn({
            program,
            args: runtime.inDistro(["sh", "-c", watchScript], side.distro),
            env: { WSL_UTF8: "1" },
        });
        side.process = process;
        process.Exited.Connect((exit) => {
            onExit(attempt, exit);
        });
        dispatch({ type: "server.spawned", distro: side.distro, attempt, url: side.url, password: side.password });
        return true;
    }

    // A distro's OpenCode server: first attach to (or start) the distro's shared `opencode service`
    // so Desktop and WSL CLI/TUI stay on one server and share live session events. Falls back to
    // a private `opencode serve` sidecar if the shared service is disabled, unavailable, or
    // unreachable over Windows loopback.
    async function spawnSidecar(distro, attempt) {
        log(false, `wsl sidecar starting ${distro}`);
        const side = {
            distro,
            cli: "",
            mode: "private",
            process: null,
            url: "",
            password: "",
            ready: false,
            started: System.Now(),
            tail: [],
            stops: [],
            stopReason: null,
            failure: null,
        };
        sidecars[attempt] = side;
        const [out, err] = await wsl(runtime.sh(runtime.discoverServiceScript(), distro), runtime.TIMEOUT);
        // A stop that came before the process had started: it's gone now.
        if (side.stops.length > 0) {
            delete sidecars[attempt];
            stopped(side);
            return;
        }
        if (!out) {
            failStart(attempt, err || "");
            return;
        }
        const discovered = runtime.parseServiceDiscovery(out.stdout);
        const path = discovered.cli;
        if (!path) {
            failStart(attempt, I18n.T("error.opencodeNotInstalled", { distro }));
            return;
        }
        side.cli = path;

        if (!discovered.disabled) {
            let reg = discovered.registration;
            if (!reg) {
                const [startedOut] = await wsl(
                    runtime.sh(runtime.startServiceScript(path), distro),
                    runtime.HEALTH_TIMEOUT
                );
                if (side.stops.length > 0) {
                    if (side.stopReason === "update") {
                        await wsl(runtime.sh(runtime.stopServiceScript(path), distro), runtime.TIMEOUT);
                    }
                    delete sidecars[attempt];
                    stopped(side);
                    return;
                }
                if (startedOut && startedOut.ok) {
                    reg = runtime.parseServiceDiscovery(startedOut.stdout).registration;
                }
            }
            if (reg) {
                const reachable = await probeSharedService(attempt, reg.url, reg.password);
                if (side.stops.length > 0) {
                    if (side.stopReason === "update") {
                        await wsl(runtime.sh(runtime.stopServiceScript(path), distro), runtime.TIMEOUT);
                    }
                    delete sidecars[attempt];
                    stopped(side);
                    return;
                }
                if (reachable && attachSharedService(attempt, reg)) {
                    log(false, `wsl attached to shared service ${distro} ${reg.url}`);
                    return;
                }
                log(false, `wsl shared service ${distro} unreachable at ${reg.url}; falling back to private sidecar`);
            }
        }

        const port = System.FreePort();
        if (port === null || port === undefined) {
            failStart(attempt, I18n.T("error.failedPort"));
            return;
        }
        side.password = System.RandomId();
        side.url = `http://127.0.0.1:${port}`;
        const process = Process.Spawn({
            program,
            args: runtime.inDistro(["bash", "-se"], distro),
            stdin: runtime.sidecarScript(path, side.password, port, packaged),
            env: { WSL_UTF8: "1" },
        });
        side.process = process;
        process.Output.Connect((stream, text) => {
            for (const line of text.split(/[\r\n]+/)) {
                if (/\S/.test(line)) {
                    side.tail.push(`[${stream}] ${line}`);
                    if (side.tail.length > 12) {
                        side.tail.shift();
                    }
                    log(false, `wsl sidecar ${distro} ${stream}: ${line}`);
                }
            }
        });
        process.Exited.Connect((exit) => {
            onExit(attempt, exit);
        });
        // Start the 30 s `/api/info` health budget after discovery and process spawn so
        // WSL cold-boot discovery does not eat into the server startup deadline.
        side.started = System.Now();
        await healthCheck(attempt);
    }

    // Stops start `server`'s server; `server.stopped` (with `attempt`) follows once it's gone.
    // For a shared service, only a CLI update stops the daemon itself; reconnect/remove detach the
    // watcher so running CLI/TUI sessions in the distro stay alive.
    function stopSidecar(distro, attempt, server, reason) {
        const side = sidecars[server];
        if (!side) {
            dispatch({ type: "server.stopped", distro, attempt });
            return;
        }
        side.stops.push(attempt);
        if (reason === "update") {
            side.stopReason = "update";
        }
        if (side.mode === "shared" && reason === "update" && side.cli) {
            const cli = side.cli;
            task.spawn(async () => {
                await wsl(runtime.sh(runtime.stopServiceScript(cli), distro), runtime.TIMEOUT);
                if (sidecars[server] !== side) {
                    return;
                }
                if (side.process) {
                    side.process.Kill();
                } else {
                    delete sidecars[server];
                    stopped(side);
                }
            });
            return;
        }
        if (side.process) {
            side.process.Kill();
        }
    }

    // ---- Effects ------------------------------------------------------------------------------

    function run(effect) {
        const t = effect.type;
        if (t === "resolve") {
            settle(effect.attempt, null);
        } else if (t === "reject") {
            settle(effect.attempt, failureText(effect.failure));
        } else if (t === "persist") {
            saved.Set({ servers: effect.servers });
        } else if (t === "log") {
            log(effect.error, effect.message);
        } else if (t === "spawn") {
            task.spawn(async () => {
                await spawnSidecar(effect.distro, effect.attempt);
            });
        } else if (t === "stop") {
            stopSidecar(effect.distro, effect.attempt, effect.server, effect.reason);
        } else if (t === "check-cli") {
            task.spawn(async () => {
                const [check, err] = await inspectCli(effect.distro);
                if (check) {
                    dispatch({ type: "cli.checked", distro: effect.distro, check });
                } else {
                    log(true, `wsl CLI check failed ${effect.distro}: ${err}`);
                }
            });
        } else if (t === "host") {
            task.spawn(async () => {
                await hostJob(effect.attempt, effect.job);
            });
        } else if (t === "probe-distro") {
            task.spawn(async () => {
                dispatch({
                    type: "distro.probed",
                    distro: effect.distro,
                    attempt: effect.attempt,
                    probe: await probeDistro(effect.distro),
                });
            });
        } else if (t === "inspect-cli") {
            task.spawn(async () => {
                const [check, err] = await inspectCli(effect.distro);
                if (check) {
                    dispatch({ type: "cli.inspected", distro: effect.distro, attempt: effect.attempt, check });
                } else {
                    dispatch({ type: "job.failed", distro: effect.distro, attempt: effect.attempt, message: err || "" });
                }
            });
        } else if (t === "install-distro") {
            task.spawn(async () => {
                await installDistro(effect.distro, effect.attempt);
            });
        } else if (t === "install-cli") {
            task.spawn(async () => {
                await installCli(effect.distro, effect.attempt);
            });
        }
    }

    // Effects of nested dispatches wait their turn, so one step's effects run in order.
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
                const effects = machine.step(state, queue.shift());
                for (const effect of effects) {
                    run(effect);
                }
            }
        } finally {
            draining = false;
        }
        publish();
    }

    // A window's request: a call id, settled once the machine answers each of its attempts.
    function call(events) {
        const id = nextAttempt();
        if (events.length === 0) {
            finish(id, null);
            publish();
            return id;
        }
        calls[id] = { pending: events.length, error: null };
        for (const make of events) {
            const attempt = nextAttempt();
            waiters[attempt] = id;
            dispatch(make(attempt));
        }
        return id;
    }

    function dispatchRequest(kind, arg) {
        if (kind === "probeRuntime" || kind === "refreshDistros" || kind === "installWsl") {
            const job =
                kind === "probeRuntime"
                    ? "probe-runtime"
                    : kind === "refreshDistros"
                      ? "refresh-distros"
                      : "install-wsl";
            return call([(a) => ({ type: "host", attempt: a, job })]);
        }
        if (kind === "installDistro") {
            return call([(a) => ({ type: "install-distro", distro: arg, attempt: a })]);
        }
        if (kind === "probeAddable") {
            const seen = {};
            const events = [];
            for (const d of arg || []) {
                if (!Object.prototype.hasOwnProperty.call(seen, d)) {
                    seen[d] = true;
                    events.push((a) => ({ type: "probe", distro: d, attempt: a }));
                }
            }
            return call(events);
        }
        if (kind === "installOpencode") {
            return call([(a) => ({ type: "update", distro: arg, attempt: a })]);
        }
        if (kind === "addServer") {
            return call([(a) => ({ type: "add", config: { id: `wsl:${arg}`, distro: arg }, attempt: a })]);
        }
        if (kind === "removeServer") {
            return call([(a) => ({ type: "remove", id: arg, attempt: a })]);
        }
        if (kind === "startServer") {
            return call([(a) => ({ type: "start", id: arg, attempt: a })]);
        }
        const id = nextAttempt();
        finish(id, `unknown request ${kind}`);
        return id;
    }

    publish();

    // Starts at launch have no caller to answer. Only the configured servers start, as Desktop's
    // `main.ts` does (`startConfiguredServers`): WSL itself and its distros are read when the add
    // dialog plans them (`model.plan`, Desktop's `autoProbePlan`), so a launch starts no
    // `wsl.exe` unless a WSL server is configured.
    task.spawn(() => {
        for (const c of state.configured) {
            dispatch({ type: "start", id: c.id, attempt: nextAttempt() });
        }
    });

    ctx.Disposing.Connect(() => {
        if (provided) {
            provided.Withdraw();
        }
    });
});
