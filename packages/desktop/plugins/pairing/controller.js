// Lazily loaded controller for the Pairing plugin's window half: manages machine state,
// timers, app-half contract calls, local-server polling/watches, pairing status polling/SSE,
// unified devices list + removal, and copy-link / copy-words state.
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

// Pulls a human-readable message out of an error HTTP response instead of discarding `answer.json`.
function extractErrorMessage(answer) {
    if (!answer || typeof answer !== "object") {
        return null;
    }
    const j = answer.json;
    if (j && typeof j === "object") {
        if (typeof j.message === "string" && j.message.trim().length > 0) {
            return j.message.trim();
        }
        if (j.error && typeof j.error === "object" && typeof j.error.message === "string" && j.error.message.trim().length > 0) {
            return j.error.message.trim();
        }
        if (typeof j.error === "string" && j.error.trim().length > 0) {
            return j.error.trim();
        }
    }
    if (typeof answer.error === "string" && answer.error.trim().length > 0) {
        return answer.error.trim();
    }
    return null;
}

function urlsSignature(urls) {
    if (!Array.isArray(urls)) {
        return "";
    }
    return urls.filter((u) => typeof u === "string").join("|");
}

function create(deps) {
    const {
        I18n,
        Dialog,
        Layout,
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
    const devicesState = {
        status: "idle",
        items: [],
        error: null,
        removeError: null,
        removing: {},
    };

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
    let wordsCopyState = null;

    function getCopyState() {
        if (copyState === null) {
            copyState = getCopy().create();
        }
        return copyState;
    }

    function getWordsCopyState() {
        if (wordsCopyState === null) {
            wordsCopyState = getCopy().create();
        }
        return wordsCopyState;
    }

    // Each attempt's timer, and the app half call it waits on with the event its answer makes.
    const timers = {};
    const calls = {};
    let copyTimer = null;
    let wordsCopyTimer = null;
    let ticker = null;
    let tickerGen = 0;
    let main = "";
    let syncedService = false;
    let lastRemote = null;
    let checkGen = 1;
    let checkInFlightGen = 0;
    let pairPollInFlight = false;
    let devicesReqGen = 0;
    let flagReqGen = 0;
    let connectedSub = null;
    let serversSub = null;
    let pairingEventSub = null;
    let deviceEventSub = null;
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
            return [null, true, 0, NO_LOCAL_SERVER];
        }
        const status = answer && typeof answer.status === "number" ? answer.status : 0;
        if (!answer || !answer.ok) {
            return [null, false, status, extractErrorMessage(answer)];
        }
        if (status === 204 || answer.json == null) {
            return [{}, false, status, null];
        }
        if (typeof answer.json !== "object") {
            return [null, false, status, null];
        }
        const json = answer.json;
        return [json.data !== undefined ? json.data : json, false, status, null];
    }

    // Explicit timeout routes through `plugin_request` without 503 retry backoff so stopping or
    // starting responses invalidate a stale QR code immediately instead of blocking.
    function serverInfo(timeout) {
        return serverRequest("GET", "local:/api/info", { timeout: Math.max(1, Math.min(timeout, 10)) });
    }

    function refreshFlag() {
        flagReqGen += 1;
        const gen = flagReqGen;
        task.spawn(async () => {
            const [flags, noServer] = await serverRequest("GET", "local:/api/experimental/flag", { timeout: 5 });
            if (gen !== flagReqGen || !state) {
                return;
            }
            if (noServer) {
                dispatch({ type: "server.changed", available: false });
                return;
            }
            const enabled = !!(flags && typeof flags === "object" && flags.devices === true);
            const wasEnabled = state.devices === true;
            dispatch({ type: "devices.flag", enabled });
            if (enabled) {
                ensureDeviceEventSubs();
                if (!wasEnabled || devicesState.status === "idle") {
                    refreshDevices();
                }
            }
        });
    }

    function refreshDevices() {
        if (!state || !state.devices) {
            return;
        }
        devicesReqGen += 1;
        const gen = devicesReqGen;
        if (devicesState.status === "idle" || devicesState.status === "error") {
            devicesState.status = "loading";
            devicesState.error = null;
            rev.Fire();
        }
        task.spawn(async () => {
            const [data, noServer, status, errorMessage] = await serverRequest(
                "GET",
                "local:/api/experimental/device",
                { timeout: 10 }
            );
            if (gen !== devicesReqGen || !state) {
                return;
            }
            if (noServer) {
                devicesState.status = "error";
                devicesState.error = I18n.T("pair.unavailable");
                dispatch({ type: "server.changed", available: false });
                return;
            }
            if (Array.isArray(data)) {
                devicesState.status = "ready";
                devicesState.items = data;
                devicesState.error = null;
                rev.Fire();
                return;
            }
            devicesState.status = "error";
            devicesState.error = errorMessage || (status === 403 ? I18n.T("devices.policyDenied") : I18n.T("devices.error"));
            rev.Fire();
        });
    }

    function deviceDisplayName(device) {
        if (!device || typeof device !== "object") {
            return I18n.T("devices.unnamed");
        }
        if (typeof device.name === "string" && device.name.trim().length > 0) {
            return device.name.trim();
        }
        if (device.legacy !== true && device.capability === "worker") {
            if (typeof device.workerName === "string" && device.workerName.trim().length > 0) {
                return device.workerName.trim();
            }
            if (typeof device.id === "string" && device.id.length > 0) {
                return device.id;
            }
        }
        return I18n.T("devices.unnamed");
    }

    function removeDevice(device) {
        if (!device || typeof device.id !== "string" || devicesState.removing[device.id]) {
            return;
        }
        const id = device.id;
        const name = deviceDisplayName(device);
        const running = typeof device.runningProcesses === "number" ? device.runningProcesses : 0;
        const isWorker = device.legacy !== true && device.capability === "worker";
        let body = I18n.T("devices.removeConfirm.body");
        if (device.current === true) {
            body = I18n.T("devices.removeConfirm.currentBody");
        } else if (isWorker && running > 0) {
            body =
                running === 1
                    ? I18n.T("devices.removeConfirm.workerProcessesBodyOne")
                    : I18n.T("devices.removeConfirm.workerProcessesBody", { count: running });
        } else if (device.legacy === true) {
            body = I18n.T("devices.removeConfirm.legacyBody");
        }

        task.spawn(async () => {
            let confirmed = false;
            try {
                confirmed = await Dialog.ConfirmAsync({
                    title: I18n.T("devices.removeConfirm.title", { name }),
                    body,
                    confirmLabel: I18n.T("devices.remove"),
                    cancelLabel: I18n.T("common.cancel"),
                    destructive: true,
                });
            } catch {
                confirmed = false;
            }
            if (!confirmed || !state) {
                return;
            }
            devicesState.removing[id] = true;
            devicesState.removeError = null;
            rev.Fire();
            const encoded = typeof Server.EncodeUri === "function" ? Server.EncodeUri(id) : encodeURIComponent(id);
            const [res, , , errorMessage] = await serverRequest(
                "DELETE",
                `local:/api/experimental/device/${encoded}`,
                { timeout: 15 }
            );
            delete devicesState.removing[id];
            if (res !== null) {
                devicesState.items = devicesState.items.filter((item) => item && item.id !== id);
                devicesState.removeError = null;
                rev.Fire();
                refreshDevices();
            } else {
                devicesState.removeError = errorMessage || I18n.T("devices.removeError");
                rev.Fire();
            }
        });
    }

    function cancelPairRemote(id) {
        if (typeof id !== "string" || id.length === 0) {
            return;
        }
        const encoded = typeof Server.EncodeUri === "function" ? Server.EncodeUri(id) : encodeURIComponent(id);
        task.spawn(async () => {
            await serverRequest("DELETE", `local:/api/experimental/pair/${encoded}`, { timeout: 5 });
        });
    }

    function pollPairStatus() {
        if (!state || !state.devices || pairPollInFlight) {
            return;
        }
        const d = state.dialog;
        if (d.status !== "ready" || typeof d.id !== "string" || d.id.length === 0) {
            return;
        }
        const id = d.id;
        pairPollInFlight = true;
        const encoded = typeof Server.EncodeUri === "function" ? Server.EncodeUri(id) : encodeURIComponent(id);
        task.spawn(async () => {
            try {
                const [statusData, noServer, statusCode, errorMessage] = await serverRequest(
                    "GET",
                    `local:/api/experimental/pair/${encoded}`,
                    { timeout: 5 }
                );
                if (!state || state.dialog.status !== "ready" || state.dialog.id !== id) {
                    return;
                }
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                    return;
                }
                if (statusCode === 403) {
                    dispatch({ type: "pair.cancelled", id, reason: "policy", message: errorMessage });
                    return;
                }
                if (statusCode === 404) {
                    dispatch({ type: "pair.cancelled", id, reason: "cancelled", message: errorMessage });
                    return;
                }
                if (!statusData || typeof statusData !== "object") {
                    return;
                }
                const st = statusData.status;
                if (st === "paired") {
                    dispatch({ type: "pair.completed", id, device: statusData.device || null });
                } else if (st === "guess_limit" || st === "cancelled" || st === "policy" || st === "expired") {
                    dispatch({ type: "pair.cancelled", id, reason: st, message: statusData.message || null });
                }
            } finally {
                pairPollInFlight = false;
            }
        });
    }

    function disconnect(handle) {
        if (handle != null && typeof handle.Disconnect === "function") {
            handle.Disconnect();
        }
    }

    function ensureDeviceEventSubs() {
        if (typeof Server.OnEvent !== "function") {
            return;
        }
        if (pairingEventSub == null) {
            try {
                pairingEventSub = Server.OnEvent("pairing.", { server: "local" }).Connect((event) => {
                    if (!state || !state.devices || !event || typeof event !== "object") {
                        return;
                    }
                    const data = event.data && typeof event.data === "object" ? event.data : {};
                    const id = typeof data.id === "string" ? data.id : null;
                    if (event.type === "pairing.completed") {
                        dispatch({ type: "pair.completed", id, device: data.device || null });
                    } else if (event.type === "pairing.cancelled") {
                        dispatch({
                            type: "pair.cancelled",
                            id,
                            reason: typeof data.reason === "string" ? data.reason : "cancelled",
                            message: typeof data.message === "string" ? data.message : null,
                        });
                    }
                });
            } catch {
                pairingEventSub = null;
            }
        }
        if (deviceEventSub == null) {
            try {
                deviceEventSub = Server.OnEvent("device.", { server: "local" }).Connect(() => {
                    if (state && state.devices) {
                        refreshDevices();
                    }
                });
            } catch {
                deviceEventSub = null;
            }
        }
    }

    function stopDeviceEventSubs() {
        const p = pairingEventSub;
        const d = deviceEventSub;
        pairingEventSub = null;
        deviceEventSub = null;
        disconnect(p);
        disconnect(d);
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

    function resetCopies() {
        if (copyState !== null && copyState.status !== "idle") {
            dispatchCopy({ type: "reset" });
        }
        if (wordsCopyState !== null && wordsCopyState.status !== "idle") {
            dispatchWordsCopy({ type: "reset" });
        }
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
        resetCopies();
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
        const expectedTunnel = !state.devices && state.address == null ? d.address : null;
        const expectedUrlsSig = state.devices && d.status === "ready" ? urlsSignature(d.urls) : null;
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
                const orderedSig = state.devices
                    ? urlsSignature(getMachine().orderUrls(info.urls, state.address))
                    : null;
                if (
                    (expectedPid != null && pid != null && pid !== expectedPid) ||
                    (expectedTunnel != null && tunnel !== expectedTunnel) ||
                    (expectedUrlsSig != null && orderedSig !== expectedUrlsSig)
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
        return (
            status !== "closed" &&
            status !== "failed" &&
            status !== "code-error" &&
            status !== "unavailable" &&
            status !== "paired" &&
            status !== "cancelled"
        );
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
                refreshFlag();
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
        } else if (t === "cancel-pair") {
            cancelPairRemote(effect.id);
        } else if (t === "devices.refresh") {
            refreshDevices();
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
            const expectedTunnel = !effect.devices && effect.tunnel ? effect.address : null;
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
                const [pairing, noServer, status, errorMessage] = await serverRequest("POST", "local:/api/pair");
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
                        dispatch({ type: "code.failed", attempt, status, message: errorMessage });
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
                const pairingId =
                    pairing.experimental && typeof pairing.experimental.id === "string"
                        ? pairing.experimental.id
                        : null;
                const p2pPairing = Boolean(
                    infoAfter.experimental &&
                        infoAfter.experimental.devices &&
                        infoAfter.experimental.devices.p2pPairing === true
                );
                const relays =
                    infoAfter.experimental &&
                    infoAfter.experimental.devices &&
                    Array.isArray(infoAfter.experimental.devices.relays)
                        ? infoAfter.experimental.devices.relays.filter((r) => typeof r === "string")
                        : [];
                dispatch({
                    type: "code.loaded",
                    attempt,
                    id: pairingId,
                    p2p: p2pPairing,
                    code: pairing.code,
                    urls: Array.isArray(infoAfter.urls) ? infoAfter.urls : [],
                    relays,
                    hostname: typeof infoAfter.hostname === "string" ? infoAfter.hostname : null,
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
                    if (state && state.devices && ticks % getMachine().PAIR_POLL_INTERVAL === 0) {
                        pollPairStatus();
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
        if (wasReady && state.dialog.status !== "ready") {
            resetCopies();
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

    function dispatchWordsCopy(event) {
        const [nextState, effects] = getCopy().transition(getWordsCopyState(), event);
        wordsCopyState = nextState;
        for (const effect of effects) {
            if (effect.type === "cancel-timer") {
                cancel(wordsCopyTimer);
                wordsCopyTimer = null;
            } else if (effect.type === "schedule-feedback") {
                const attempt = effect.attempt;
                wordsCopyTimer = task.delay(effect.delay, () => {
                    wordsCopyTimer = null;
                    dispatchWordsCopy({ type: "feedback.ended", attempt });
                });
            } else if (effect.type === "write") {
                const attempt = effect.attempt;
                const text = effect.url;
                task.spawn(() => {
                    let ok = false;
                    try {
                        System.CopyText(text);
                        ok = true;
                    } catch {
                        ok = false;
                    }
                    dispatchWordsCopy({ type: ok ? "copy.succeeded" : "copy.failed", attempt });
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
        state = getMachine().create(true, savedAddress(), false);
        follow();
        syncService();
        refreshFlag();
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
        devices: devicesState,
        api,
        getState() {
            return state;
        },
        getMachine,
        copyView(url) {
            return getCopy().view(getCopyState(), url, "copyLink");
        },
        wordsCopyView(words) {
            return getCopy().view(getWordsCopyState(), words, "words.copy");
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
        dispatchWordsCopy,
        refreshFlag,
        refreshDevices,
        removeDevice,
        deviceDisplayName,
        pollPairStatus,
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
            resetCopies();
        },
        openLink() {
            Layout.OpenSettings("link");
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
            if (state && state.devices && state.dialog.status === "ready" && state.dialog.id) {
                cancelPairRemote(state.dialog.id);
            }
            checkGen += 1;
            devicesReqGen += 1;
            flagReqGen += 1;
            stopWatch();
            stopDeviceEventSubs();
            tickerGen += 1;
            cancel(ticker);
            ticker = null;
            cancel(copyTimer);
            copyTimer = null;
            cancel(wordsCopyTimer);
            wordsCopyTimer = null;
        },
    };
    return ctrl;
}

module.exports = { create, extractErrorMessage };