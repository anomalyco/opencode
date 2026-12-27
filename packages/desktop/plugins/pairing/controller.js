// Lazily loaded controller for the Pairing plugin's window half: manages machine state,
// timers, app-half contract calls, local-server polling/watches, and copy-link state.
// Loaded on first Settings > Pairing render or dialog dismissal so startup only parses `init.js`.

let _machine = null;
function getMachine() {
    return _machine || (_machine = require("./machine.js"));
}
let _copy = null;
function getCopy() {
    return _copy || (_copy = require("./copy.js"));
}
let _view = null;
function getView() {
    return _view || (_view = require("./view.js"));
}
let _dialog = null;
function getDialog() {
    return _dialog || (_dialog = require("./dialog.js"));
}

// The origin of the HTTPS address among the server's URLs: it listens over plain HTTP, so that
// one is its remote access tunnel.
function remoteAddress(urls) {
    if (!Array.isArray(urls)) {
        return null;
    }
    for (const url of urls) {
        if (typeof url === "string") {
            const m = url.match(/^https:\/\/([^/?#]+)/);
            if (m) {
                return `https://${m[1]}`;
            }
        }
    }
    return null;
}

// Positive OS PID reported by `GET /api/info` (0 means a runtime with no process identity).
function serverPid(info) {
    return info && typeof info.pid === "number" && info.pid > 0 ? info.pid : null;
}

function create(deps) {
    const {
        I18n,
        Dialog,
        Server,
        Servers,
        System,
        Qr,
        live,
        rev,
        addressStore,
        addressEditor,
    } = deps;
    const uiState = { editing: false, invalid: false, lastKind: "" };

    function savedAddress() {
        const v = addressStore.Get();
        return v && typeof v.url === "string" && v.url.length > 0 ? v.url : null;
    }

    function api() {
        if (live.State() !== "active") {
            return null;
        }
        return live.Get();
    }

    // The page's state, made when the page first draws, as Desktop's page mounts.
    let state = null;
    let copyState = null;

    function getCopyState() {
        if (copyState === null) {
            copyState = getCopy().create();
        }
        return copyState;
    }
    // Each attempt's timer, and the app half call it waits on with the event its answer makes.
    const timers = {};
    const calls = {};
    let copyTimer = null;
    let ticker = null;
    let tickerGen = 0;
    let main = "";
    let syncedService = false;
    let lastRemote = null;
    let checkGen = 1;
    let checkInFlightGen = 0;
    let connectedSub = null;
    let serversSub = null;
    let dialogSeenOpen = false;
    let lastLocalHealthy = null;
    let lastLocalSig = null;

    function cancel(handle) {
        if (handle != null) {
            try {
                task.cancel(handle);
            } catch {
                // Already finished or currently running.
            }
        }
    }

    function collect() {
        const a = api();
        if (!a) {
            return;
        }
        for (const attempt of Object.keys(calls)) {
            const c = calls[attempt];
            if (!c) continue;
            const result = a.results[String(c.call)];
            if (result) {
                delete calls[attempt];
                dispatch(c.answer(result));
            }
        }
    }

    // Mirrors the app half's remote-access restart state so every window drops stale codes
    // immediately and waits until `service set remote` + `service start` finish.
    function syncService() {
        if (!state) {
            return;
        }
        const a = api();
        if (!a) {
            syncedService = false;
            lastRemote = null;
            return;
        }
        const initial = !syncedService;
        syncedService = true;
        const restarting = a.restarting === true;
        const enabling = a.enabling === true;
        const epoch = typeof a.restartEpoch === "number" ? a.restartEpoch : 0;
        const remote = typeof a.remote === "boolean" ? a.remote : null;
        if (
            state.restarting === restarting &&
            state.restartingEnabling === enabling &&
            state.restartEpoch === epoch &&
            lastRemote === remote
        ) {
            return;
        }
        lastRemote = remote;
        dispatch({ type: "service.changed", initial, restarting, enabling, epoch, remote });
    }

    // Asks the app half; `answer` turns its result into the machine's event. A missing app half
    // answers as a failure at once.
    function ask(attempt, kind, payload, answer) {
        const a = api();
        if (!a) {
            dispatch(answer({ error: I18n.T("common.requestFailed") }));
            return;
        }
        calls[attempt] = { call: a.request(kind, payload), answer };
        syncService();
        collect();
    }

    function timer(attempt, seconds, event) {
        timers[attempt] = task.delay(seconds, () => {
            delete timers[attempt];
            delete calls[attempt];
            dispatch(event);
        });
    }

    // The host's answer when the app has no server of its own: pairing can't work at all, so the
    // dialog says so instead of polling for a tunnel.
    const NO_LOCAL_SERVER = "This app has no local server";

    async function serverRequest(method, path, options) {
        const answer = options
            ? await Server.RequestAsync(method, path, null, options)
            : await Server.RequestAsync(method, path);
        if (answer && !answer.ok && answer.error === NO_LOCAL_SERVER) {
            return [null, true, 0];
        }
        const status = answer && typeof answer.status === "number" ? answer.status : 0;
        if (!answer || !answer.ok || !answer.json || typeof answer.json !== "object") {
            return [null, false, status];
        }
        const json = answer.json;
        return [json.data && typeof json.data === "object" ? json.data : json, false, status];
    }

    // Explicit timeout routes through `plugin_request` without 503 retry backoff so stopping or
    // starting responses invalidate a stale QR code immediately instead of blocking.
    function serverInfo(timeout) {
        return serverRequest("GET", "local:/api/info", { timeout: Math.max(1, Math.min(timeout, 10)) });
    }

    function disconnect(handle) {
        if (handle != null && typeof handle.Disconnect === "function") {
            handle.Disconnect();
        }
    }

    function stopWatch() {
        const c = connectedSub;
        const s = serversSub;
        connectedSub = null;
        serversSub = null;
        lastLocalHealthy = null;
        lastLocalSig = null;
        disconnect(c);
        disconnect(s);
    }

    // Reconciles local state when the host replaced or closed the dialog without firing `onDismiss`.
    function closeIfDismissed() {
        if (!state || state.dialog.status === "closed") {
            stopWatch();
            return true;
        }
        if (Dialog.IsOpen("pair")) {
            dialogSeenOpen = true;
            return false;
        }
        stopWatch();
        uiState.editing = false;
        uiState.invalid = false;
        dispatch({ type: "dialog.closed" });
        if (copyState !== null && copyState.status !== "idle") {
            dispatchCopy({ type: "reset" });
        }
        return true;
    }

    // Before the host drains the queued `Dialog.Open` request after `onPress`, `Dialog.IsOpen` can
    // still report false for an immediate microtask rejection (e.g. `NO_LOCAL_SERVER`).
    function closeIfDismissedAfterOpen() {
        if (Dialog.IsOpen("pair")) {
            dialogSeenOpen = true;
            return false;
        }
        return dialogSeenOpen ? closeIfDismissed() : false;
    }

    function checkServer() {
        if (!state) {
            return;
        }
        const gen = checkGen;
        if (checkInFlightGen === gen) {
            return;
        }
        const d = state.dialog;
        if (d.status !== "ready" && d.status !== "code") {
            return;
        }
        const code = d.status === "ready" ? d.code : null;
        const attempt = d.status === "code" ? d.attempt : null;
        const expectedPid = d.pid ?? null;
        const expectedTunnel = state.address == null ? d.address : null;
        checkInFlightGen = gen;
        task.spawn(async () => {
            try {
                const [info, noServer] = await serverInfo(3);
                if (gen !== checkGen || !state) {
                    return;
                }
                const cur = state.dialog;
                if (
                    code != null
                        ? cur.status !== "ready" || cur.code !== code
                        : cur.status !== "code" || cur.attempt !== attempt
                ) {
                    return;
                }
                if (closeIfDismissed()) {
                    return;
                }
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                    return;
                }
                if (!info) {
                    dispatch({ type: "service.restarted", pid: null, delayed: true });
                    return;
                }
                const pid = serverPid(info);
                const tunnel = remoteAddress(info.urls);
                if (
                    (expectedPid != null && pid != null && pid !== expectedPid) ||
                    (expectedTunnel != null && tunnel !== expectedTunnel)
                ) {
                    dispatch({ type: "service.restarted", pid, delayed: false });
                }
            } finally {
                if (checkInFlightGen === gen) {
                    checkInFlightGen = 0;
                }
            }
        });
    }

    function snapshotLocal() {
        const health = Servers.Health("local");
        const ep = Servers.Endpoint("local");
        const healthy = health != null ? health.healthy === true : null;
        const checking = health != null ? health.checking === true : false;
        const url = ep && typeof ep.url === "string" ? ep.url : null;
        return { healthy, checking, sig: `${healthy}|${checking}|${url}` };
    }

    function needsWatch(status) {
        return status !== "closed" && status !== "failed" && status !== "code-error" && status !== "unavailable";
    }

    function ensureWatch() {
        if (connectedSub != null && serversSub != null) {
            return;
        }
        stopWatch();
        const snap = snapshotLocal();
        lastLocalHealthy = snap.healthy;
        lastLocalSig = snap.sig;
        connectedSub = Server.Connected.Connect((up) => {
            if (closeIfDismissed() || Servers.Current() !== "local") {
                return;
            }
            if (!up) {
                dispatch({ type: "service.restarted", pid: null, delayed: true });
            } else {
                checkServer();
            }
        });
        serversSub = Servers.Changed.Connect(() => {
            if (closeIfDismissed()) {
                return;
            }
            const next = snapshotLocal();
            const prevHealthy = lastLocalHealthy;
            const prevSig = lastLocalSig;
            lastLocalHealthy = next.healthy;
            lastLocalSig = next.sig;
            if (next.sig === prevSig) {
                return;
            }
            if (prevHealthy === true && (next.healthy === false || next.checking)) {
                dispatch({ type: "service.restarted", pid: null, delayed: true });
                return;
            }
            if (state.dialog.status === "ready" || state.dialog.status === "code") {
                checkServer();
            }
        });
    }

    function run(effect) {
        const t = effect.type;
        const attempt = effect.attempt;
        if (t === "abort") {
            cancel(timers[attempt]);
            delete timers[attempt];
            delete calls[attempt];
        } else if (t === "open-dialog") {
            dialogSeenOpen = false;
            Dialog.Open("pair");
        } else if (t === "store-address") {
            addressStore.Set({ url: effect.address ?? null });
        } else if (t === "wait") {
            const kind = effect.kind;
            if (kind === "tunnel" || kind === "server") {
                timers[attempt] = task.delay(effect.delay, () => {
                    delete timers[attempt];
                    delete calls[attempt];
                    if (closeIfDismissed()) {
                        return;
                    }
                    dispatch({ type: "wait.ended", kind, attempt });
                });
            } else {
                timer(attempt, effect.delay, { type: "wait.ended", kind, attempt });
            }
        } else if (t === "read-remote") {
            timer(attempt, effect.timeout, { type: "read.done", attempt });
            ask(attempt, "remote", null, (r) => ({
                type: "read.done",
                attempt,
                enabled: r.error ? null : r.value === true,
            }));
        } else if (t === "set-remote") {
            timer(attempt, effect.timeout, { type: "change.done", attempt, ok: false });
            ask(
                attempt,
                "setRemote",
                { enabled: effect.enabled, restart: effect.restart },
                (r) => ({
                    type: "change.done",
                    attempt,
                    ok: r.error == null,
                })
            );
        } else if (t === "read-screen") {
            const a = api();
            dispatch({
                type: "screen.read.done",
                attempt,
                enabled: a ? a.screenActive === true : null,
            });
        } else if (t === "set-screen") {
            timer(attempt, effect.timeout, { type: "screen.change.done", attempt, ok: false });
            ask(attempt, "setScreen", { enabled: effect.enabled }, (r) => ({
                type: "screen.change.done",
                attempt,
                ok: r.error == null,
            }));
        } else if (t === "poll-tunnel") {
            timer(attempt, effect.timeout, { type: "tunnel.missing", attempt });
            task.spawn(async () => {
                const [info, noServer] = await serverInfo(effect.timeout);
                syncService();
                if (!timers[attempt] || closeIfDismissedAfterOpen()) {
                    return;
                }
                const tunnel = info ? remoteAddress(info.urls) : null;
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                } else {
                    dispatch(
                        tunnel
                            ? { type: "tunnel.found", attempt, tunnel, pid: serverPid(info) }
                            : { type: "tunnel.missing", attempt, alive: info != null }
                    );
                }
            });
        } else if (t === "poll-server") {
            timer(attempt, effect.timeout, { type: "server.missing", attempt });
            task.spawn(async () => {
                const [info, noServer] = await serverInfo(effect.timeout);
                syncService();
                if (!timers[attempt] || closeIfDismissedAfterOpen()) {
                    return;
                }
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                } else {
                    dispatch(
                        info
                            ? { type: "server.ready", attempt, pid: serverPid(info) }
                            : { type: "server.missing", attempt }
                    );
                }
            });
        } else if (t === "fetch-code") {
            timer(attempt, effect.timeout, { type: "code.failed", attempt });
            const expectedPid = effect.pid ?? null;
            const expectedTunnel = effect.tunnel ? effect.address : null;
            const probeTimeout = Math.min(effect.timeout, 5);
            task.spawn(async () => {
                let pidBefore = expectedPid;
                if (pidBefore == null) {
                    const [infoBefore, noServerBefore] = await serverInfo(probeTimeout);
                    syncService();
                    if (!timers[attempt] || closeIfDismissedAfterOpen()) {
                        return;
                    }
                    if (noServerBefore) {
                        dispatch({ type: "server.changed", available: false });
                        return;
                    }
                    if (!infoBefore) {
                        dispatch({ type: "code.stale", attempt, pid: null });
                        return;
                    }
                    pidBefore = serverPid(infoBefore);
                }
                const [pairing, noServer, status] = await serverRequest("POST", "local:/api/pair");
                syncService();
                if (!timers[attempt] || closeIfDismissedAfterOpen()) {
                    return;
                }
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                    return;
                }
                if (!pairing || typeof pairing.code !== "string") {
                    if (status === 503 || status === 0) {
                        dispatch({ type: "code.stale", attempt, pid: null });
                    } else {
                        dispatch({ type: "code.failed", attempt });
                    }
                    return;
                }
                const [infoAfter, noServerAfter] = await serverInfo(probeTimeout);
                syncService();
                if (!timers[attempt] || closeIfDismissedAfterOpen()) {
                    return;
                }
                if (noServerAfter) {
                    dispatch({ type: "server.changed", available: false });
                    return;
                }
                const pidAfter = serverPid(infoAfter);
                const tunnelAfter = infoAfter ? remoteAddress(infoAfter.urls) : null;
                if (
                    !infoAfter ||
                    (pidBefore != null && pidAfter != null && pidBefore !== pidAfter) ||
                    (expectedTunnel != null && tunnelAfter !== expectedTunnel)
                ) {
                    dispatch({ type: "code.stale", attempt, pid: infoAfter ? pidAfter : null });
                    return;
                }
                dispatch({
                    type: "code.loaded",
                    attempt,
                    code: pairing.code,
                    expiresIn: typeof pairing.expires_in === "number" ? pairing.expires_in : 300,
                    now: System.Now(),
                    pid: pidAfter ?? pidBefore,
                });
            });
        }
    }

    // The countdown is the dialog's only clock: it ticks while a code shows.
    function clock() {
        const ready = state != null && state.dialog.status === "ready";
        if (ready && ticker == null) {
            tickerGen += 1;
            const gen = tickerGen;
            let ticks = 0;
            ticker = task.spawn(async () => {
                while (true) {
                    await task.wait(1);
                    if (gen !== tickerGen || closeIfDismissed()) {
                        return;
                    }
                    dispatch({ type: "tick", now: System.Now() });
                    if (gen !== tickerGen) {
                        return;
                    }
                    ticks += 1;
                    if (ticks % getMachine().ALIVE_CHECK_INTERVAL === 0) {
                        checkServer();
                    }
                }
            });
        } else if (!ready && ticker != null) {
            tickerGen += 1;
            const h = ticker;
            ticker = null;
            cancel(h);
        }
    }

    const queue = [];
    let draining = false;
    function dispatch(event) {
        // A press can land before the deferred first draw made the state.
        if (!state) {
            ensure();
        }
        queue.push(event);
        if (draining) {
            return;
        }
        const wasWatching = needsWatch(state.dialog.status);
        const wasReady = state.dialog.status === "ready";
        draining = true;
        try {
            while (queue.length > 0) {
                for (const effect of getMachine().step(state, queue.shift())) {
                    run(effect);
                }
            }
        } finally {
            draining = false;
        }
        if (wasReady && state.dialog.status !== "ready" && copyState !== null && copyState.status !== "idle") {
            dispatchCopy({ type: "reset" });
        }
        const status = state.dialog.status;
        if (needsWatch(status)) {
            ensureWatch();
        } else {
            if (status === "closed") {
                dialogSeenOpen = false;
            }
            if (wasWatching) {
                checkGen += 1;
            }
            stopWatch();
        }
        clock();
        rev.Fire();
    }

    function dispatchCopy(event) {
        const [nextState, effects] = getCopy().transition(getCopyState(), event);
        copyState = nextState;
        for (const effect of effects) {
            if (effect.type === "cancel-timer") {
                cancel(copyTimer);
                copyTimer = null;
            } else if (effect.type === "schedule-feedback") {
                const attempt = effect.attempt;
                copyTimer = task.delay(effect.delay, () => {
                    copyTimer = null;
                    dispatchCopy({ type: "feedback.ended", attempt });
                });
            } else if (effect.type === "write") {
                const attempt = effect.attempt;
                const url = effect.url;
                task.spawn(() => {
                    let ok = false;
                    try {
                        System.CopyText(url);
                        ok = true;
                    } catch {
                        ok = false;
                    }
                    dispatchCopy({ type: ok ? "copy.succeeded" : "copy.failed", attempt });
                });
            }
        }
        rev.Fire();
    }

    // Follows the app half through its generations, and its pending and inactive states.
    function follow() {
        const status = live.State();
        const key = status === "active" ? `active:${live.Generation()}` : status;
        if (key === main || !state) {
            return;
        }
        // A new value from the same app half (an answer landing) is no new generation.
        if (status === "active" && main.startsWith("active:")) {
            return;
        }
        main = key;
        if (status !== "active") {
            syncedService = false;
            lastRemote = null;
        }
        dispatch({ type: "main.changed", active: status === "active", pending: status === "pending" });
    }

    function ensure() {
        if (state) {
            return;
        }
        state = getMachine().create(true, savedAddress());
        follow();
        syncService();
        rev.Fire();
    }

    const ctrl = {
        I18n,
        Dialog,
        System,
        Qr,
        live,
        rev,
        addressEditor,
        ui: uiState,
        api,
        getState() {
            return state;
        },
        getMachine,
        copyView(url) {
            return getCopy().view(getCopyState(), url);
        },
        markDialogSeenOpen() {
            dialogSeenOpen = true;
        },
        closeIfDismissed,
        closeIfOpen() {
            if (state && state.dialog.status !== "closed") {
                closeIfDismissed();
            }
        },
        dispatch,
        dispatchCopy,
        ensure,
        onLiveChanged() {
            follow();
            syncService();
            collect();
        },
        onEditorChanged() {
            if (uiState.invalid) {
                uiState.invalid = false;
            }
        },
        onDismiss() {
            uiState.editing = false;
            uiState.invalid = false;
            dispatch({ type: "dialog.closed" });
            dispatchCopy({ type: "reset" });
        },
        renderPage(v) {
            return getView().render(v, ctrl);
        },
        renderDialog(v) {
            if (!state) {
                return null;
            }
            return getDialog().render(v, ctrl);
        },
        dispose() {
            checkGen += 1;
            stopWatch();
            tickerGen += 1;
            cancel(ticker);
            ticker = null;
            cancel(copyTimer);
            copyTimer = null;
        },
    };
    return ctrl;
}

module.exports = { create };
