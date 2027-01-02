// The pairing page (Desktop's `machine.ts`): the remote access setting, the Pair a device
// dialog, and the display sleep setting. When the `devices` flag is off, Pair a device turns
// remote access on automatically (legacy behavior). When `devices` is on, Pair a device never
// auto-enables remote access: it mirrors the CLI layout (ordered URLs, QR, pairing code), cancels
// superseded or closed pairing invitations, and transitions cleanly on `paired` or `guess_limit`
// without auto-regenerating burned codes. `issued` is the last attempt handed out; each request
// and timer carries its attempt, and a stale one changes nothing.

const machine = {};

// Seconds.
machine.REMOTE_READ_TIMEOUT = 15;
// How many times a failed read of either setting is tried again.
machine.REMOTE_READ_RETRIES = 3;
// Turning remote access on the first time creates the tunnel, which can take a minute.
machine.REMOTE_CHANGE_TIMEOUT = 180;
// The service attaches the tunnel after it starts: asked again this many times, a second apart,
// as `opencode pair --remote` waits.
machine.TUNNEL_RETRIES = 180;
machine.TUNNEL_RETRY_DELAY = 1;
machine.TUNNEL_TIMEOUT = 10;
machine.SERVER_WAIT_RETRIES = 30;
machine.SERVER_WAIT_DELAY = 1;
machine.STALE_CODE_RETRIES = 3;
machine.ALIVE_CHECK_INTERVAL = 2;
machine.PAIR_POLL_INTERVAL = 2;
machine.CODE_TIMEOUT = 15;
machine.SCREEN_TIMEOUT = 15;

// The wait before read retry `failures`: 1, 2, then 4 seconds.
machine.readDelay = function (failures) {
    return Math.min(2 ** Math.min(failures, 5), 30);
};

function stripTrailingSlash(url) {
    return typeof url === "string" ? url.trim().replace(/\/+$/, "") : "";
}

function parseUrlHost(url) {
    if (typeof url !== "string") {
        return "";
    }
    const m = url.trim().match(/^https?:\/\/([^/?#]+)/i);
    if (!m) {
        return "";
    }
    const authority = m[1];
    if (authority.startsWith("[")) {
        const end = authority.indexOf("]");
        return end > 0 ? authority.slice(0, end + 1).toLowerCase() : "";
    }
    const colon = authority.lastIndexOf(":");
    return (colon >= 0 ? authority.slice(0, colon) : authority).toLowerCase();
}

machine.isLoopbackUrl = function (url) {
    const host = parseUrlHost(url);
    if (!host) {
        return false;
    }
    if (host === "localhost" || host === "[::1]" || host === "::1" || host === "0.0.0.0") {
        return true;
    }
    return /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host);
};

machine.isTunnelUrl = function (url) {
    return typeof url === "string" && /^https:\/\//i.test(url.trim()) && !machine.isLoopbackUrl(url);
};

// Orders pairing base URLs to mirror the CLI: custom address (if any), then tunnel (HTTPS),
// then LAN (reachable HTTP), then loopback. Deduplicates and trims trailing slashes.
machine.orderUrls = function (urls, customAddress) {
    const seen = new Set();
    const tunnel = [];
    const lan = [];
    const loopback = [];
    const custom = stripTrailingSlash(customAddress);
    if (custom) {
        seen.add(custom);
    }
    if (Array.isArray(urls)) {
        for (const raw of urls) {
            const clean = stripTrailingSlash(raw);
            if (!clean || seen.has(clean)) {
                continue;
            }
            seen.add(clean);
            if (machine.isLoopbackUrl(clean)) {
                loopback.push(clean);
            } else if (machine.isTunnelUrl(clean)) {
                tunnel.push(clean);
            } else {
                lan.push(clean);
            }
        }
    }
    const ordered = [];
    if (custom) {
        ordered.push(custom);
    }
    for (const u of tunnel) ordered.push(u);
    for (const u of lan) ordered.push(u);
    for (const u of loopback) ordered.push(u);
    return ordered;
};

// QR URLs: reachable (non-loopback) URLs when any exist, otherwise loopback URLs.
machine.qrUrls = function (orderedUrls) {
    if (!Array.isArray(orderedUrls) || orderedUrls.length === 0) {
        return [];
    }
    const reachable = orderedUrls.filter((u) => !machine.isLoopbackUrl(u));
    return reachable.length > 0 ? reachable : orderedUrls.slice();
};

machine.isLoopbackOnly = function (orderedUrls) {
    if (!Array.isArray(orderedUrls) || orderedUrls.length === 0) {
        return true;
    }
    return orderedUrls.every((u) => machine.isLoopbackUrl(u));
};

machine.formatLinks = function (orderedUrls, code) {
    if (!Array.isArray(orderedUrls) || typeof code !== "string" || code.length === 0) {
        return [];
    }
    return orderedUrls.map((base) => `${stripTrailingSlash(base)}/auth/connect/${code}`);
};

machine.create = function (server, address, devices) {
    return {
        issued: 0,
        server,
        devices: devices === true,
        restarting: false,
        restartingEnabling: false,
        restartEpoch: 0,
        recheckRemote: false,
        address: typeof address === "string" && address.length > 0 ? address : null,
        remote: { status: "pending" },
        screen: { status: "pending" },
        dialog: { status: "closed" },
    };
};

function nextAttempt(s) {
    s.issued += 1;
    return s.issued;
}

function attemptOf(d) {
    if (d.status === "tunnel" || d.status === "waiting" || d.status === "code") {
        return d.attempt;
    } else if (d.status === "ready") {
        return d.refreshing ?? null;
    }
    return null;
}

function abortDialog(s, out) {
    const a = attemptOf(s.dialog);
    if (a != null) {
        out.push({ type: "abort", attempt: a });
    }
}

function cancelActivePair(s, out) {
    const d = s.dialog;
    if (s.devices && d.status === "ready" && typeof d.id === "string" && d.id.length > 0) {
        out.push({ type: "cancel-pair", id: d.id });
    }
}

function toDialog(s, out, d) {
    const cur = s.dialog;
    if (
        cur.status === d.status &&
        cur.tunnelFailed === d.tunnelFailed &&
        (cur.status === "closed" ||
            cur.status === "unavailable" ||
            cur.status === "turning-on" ||
            cur.status === "restarting" ||
            cur.status === "failed")
    ) {
        return out;
    }
    abortDialog(s, out);
    s.dialog = d;
    return out;
}

function isServiceChanging(s) {
    return s.remote.status === "changing" || s.restarting;
}

function isEnabling(s) {
    return (s.remote.status === "changing" && s.remote.enabled) || (s.restarting && s.restartingEnabling);
}

function waitForChange(s, out) {
    return toDialog(s, out, { status: isEnabling(s) ? "turning-on" : "restarting" });
}

function startTunnel(s, out, delayed, staleRetries) {
    abortDialog(s, out);
    const attempt = nextAttempt(s);
    const stale = staleRetries ?? 0;
    if (delayed) {
        s.dialog = { status: "tunnel", attempt, waiting: true, retries: 0, staleRetries: stale };
        out.push({ type: "wait", kind: "tunnel", attempt, delay: machine.TUNNEL_RETRY_DELAY });
    } else {
        s.dialog = { status: "tunnel", attempt, waiting: false, retries: 0, staleRetries: stale };
        out.push({ type: "poll-tunnel", attempt, timeout: machine.TUNNEL_TIMEOUT });
    }
    return out;
}

function startWait(s, out, address, delayed, staleRetries) {
    abortDialog(s, out);
    const attempt = nextAttempt(s);
    const stale = staleRetries ?? 0;
    if (delayed) {
        s.dialog = { status: "waiting", attempt, address, waiting: true, retries: 0, staleRetries: stale };
        out.push({ type: "wait", kind: "server", attempt, delay: machine.SERVER_WAIT_DELAY });
    } else {
        s.dialog = { status: "waiting", attempt, address, waiting: false, retries: 0, staleRetries: stale };
        out.push({ type: "poll-server", attempt, timeout: machine.TUNNEL_TIMEOUT });
    }
    return out;
}

// Turns remote access on or off; the caller checked that no read or change is in flight.
function change(s, out, enabled, restart) {
    const r = s.remote;
    let previous = null;
    if (r.status === "ready") {
        previous = r.enabled;
    } else if (r.status === "failed") {
        previous = r.previous ?? null;
    } else {
        return out;
    }
    const attempt = nextAttempt(s);
    s.recheckRemote = false;
    s.remote = { status: "changing", attempt, enabled, restart, previous };
    out.push({
        type: "set-remote",
        attempt,
        enabled,
        restart,
        timeout: machine.REMOTE_CHANGE_TIMEOUT,
    });
    return out;
}

function fetchCode(s, out, address, pid, tunnel, staleRetries) {
    abortDialog(s, out);
    const attempt = nextAttempt(s);
    s.dialog = { status: "code", attempt, address: address || "", pid: pid ?? null, staleRetries: staleRetries ?? 0 };
    out.push({
        type: "fetch-code",
        attempt,
        address: address || "",
        pid: pid ?? null,
        tunnel: s.devices ? false : tunnel,
        devices: s.devices,
        timeout: machine.CODE_TIMEOUT,
    });
    return out;
}

function setUp(s, out) {
    const r = s.remote;
    if (r.status === "inactive") {
        return toDialog(s, out, { status: "unavailable" });
    } else if (r.status === "failed") {
        return toDialog(s, out, { status: "failed", tunnelFailed: false });
    } else if (r.status === "ready" && r.enabled) {
        return startTunnel(s, out, false, 0);
    } else if (r.status === "ready") {
        return toDialog(s, change(s, out, true, false), { status: "turning-on" });
    }
    return r.status === "changing" ? waitForChange(s, out) : toDialog(s, out, { status: "turning-on" });
}

// Moves an open dialog to the phase that follows from remote access and the server
// (`packages/gui-plugins/src/pairing/machine.ts`, `opencode#67733`).
function settle(s, out) {
    const d = s.dialog;
    const r = s.remote;
    if (d.status === "closed") {
        return out;
    }
    // Codes and URLs come from the local server.
    if (!s.server) {
        cancelActivePair(s, out);
        return toDialog(s, out, { status: "unavailable" });
    }
    // Changing remote access restarts the local background service and drops its in-memory
    // pairing codes, so never show or mint a code while a change is in flight.
    if (isServiceChanging(s)) {
        cancelActivePair(s, out);
        return waitForChange(s, out);
    }
    // With the `devices` flag on, pairing never auto-enables remote access or waits for a tunnel.
    if (s.devices) {
        if (
            d.status === "waiting" ||
            d.status === "code" ||
            d.status === "ready" ||
            d.status === "paired" ||
            d.status === "cancelled" ||
            d.status === "code-error"
        ) {
            return out;
        }
        return fetchCode(s, out, s.address ?? "", null, false, 0);
    }
    if (
        d.status === "tunnel" ||
        d.status === "waiting" ||
        d.status === "code" ||
        d.status === "ready" ||
        d.status === "code-error"
    ) {
        // A chosen address needs only the server.
        if (s.address != null) {
            return out;
        }
        if (r.status === "failed") {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        } else if (r.status === "ready" && !r.enabled) {
            return setUp(s, out);
        }
        // Main going away or restarting is a suspension: the code needs only the server.
        return out;
    }
    if (d.status === "failed") {
        if (r.status === "inactive") {
            return toDialog(s, out, { status: "unavailable" });
        } else if (r.status === "failed") {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        } else if (r.status === "ready" && r.enabled && !d.tunnelFailed) {
            // A tunnel that never connected waits for Try again, which restarts the service.
            return startTunnel(s, out, false, 0);
        }
        return out;
    }
    if (s.address != null) {
        return fetchCode(s, out, s.address, null, false, 0);
    }
    return setUp(s, out);
}

// Discards any displayed QR code or in-flight request after the local service restarted or went down.
function invalidateDialog(s, out, delayed, staleRetries, nextPid) {
    const d = s.dialog;
    if (
        d.status === "closed" ||
        d.status === "unavailable" ||
        d.status === "turning-on" ||
        d.status === "restarting" ||
        d.status === "failed" ||
        d.status === "paired" ||
        d.status === "cancelled"
    ) {
        return settle(s, out);
    }
    if (!s.server) {
        cancelActivePair(s, out);
        return toDialog(s, out, { status: "unavailable" });
    }
    if (isServiceChanging(s)) {
        cancelActivePair(s, out);
        return waitForChange(s, out);
    }
    const stale = staleRetries ?? 0;
    if (stale >= machine.STALE_CODE_RETRIES) {
        s.recheckRemote = false;
        cancelActivePair(s, out);
        return toDialog(s, out, { status: "code-error", address: s.address ?? addressOf(s), message: null, statusCode: 0 });
    }
    if (s.devices) {
        cancelActivePair(s, out);
        if (nextPid != null) {
            return fetchCode(s, out, s.address ?? "", nextPid, false, stale);
        }
        return startWait(s, out, s.address ?? "", delayed === true, stale);
    }
    if (s.address != null) {
        if (nextPid != null) {
            return fetchCode(s, out, s.address, nextPid, false, stale);
        }
        return startWait(s, out, s.address, delayed === true, stale);
    }
    if (s.remote.status === "failed") {
        return toDialog(s, out, { status: "failed", tunnelFailed: false });
    }
    if (s.remote.status === "ready" && !s.remote.enabled) {
        return setUp(s, out);
    }
    return startTunnel(s, out, delayed === true, stale);
}

function abortSetting(set, out) {
    if (set.status === "loading" || set.status === "changing") {
        out.push({ type: "abort", attempt: set.attempt });
    }
}

function remaining(s, now) {
    const d = s.dialog;
    if (d.status !== "ready") {
        return 0;
    }
    // The clock can lag a fresh code by up to a second; a negative age would show one second too many.
    return Math.max(0, d.expiresIn - Math.floor(Math.max(0, now - d.loadedAt) / 1000));
}
machine.remaining = remaining;

function refresh(s) {
    const d = s.dialog;
    const out = [];
    if (s.devices && d.status === "ready" && typeof d.id === "string" && d.id.length > 0) {
        out.push({ type: "cancel-pair", id: d.id });
    }
    const attempt = nextAttempt(s);
    d.refreshing = attempt;
    out.push({
        type: "fetch-code",
        attempt,
        address: s.devices ? (s.address ?? "") : d.address,
        pid: d.pid ?? null,
        tunnel: s.devices ? false : s.address == null,
        devices: s.devices,
        timeout: machine.CODE_TIMEOUT,
    });
    return out;
}

function currentCode(s, attempt) {
    const d = s.dialog;
    if (d.status === "code") {
        return d.attempt === attempt;
    } else if (d.status === "ready") {
        return d.refreshing === attempt;
    }
    return false;
}

function addressOf(s) {
    return s.dialog.address || "";
}

// One setting's read, with its retries: `remote` or `screen`.
function readDone(s, which, attempt, enabled) {
    const set = s[which];
    if (set.status !== "loading" || set.waiting || set.attempt !== attempt) {
        return [];
    }
    const out = [{ type: "abort", attempt }];
    if (enabled != null) {
        s[which] = { status: "ready", enabled };
        // A post-restart recheck finding remote access off stops tunnel polling instead of
        // silently re-enabling what another window or CLI command just turned off.
        if (
            !s.devices &&
            which === "remote" &&
            set.recheck &&
            !enabled &&
            s.address == null &&
            s.dialog.status !== "closed"
        ) {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        }
    } else if (set.failures >= machine.REMOTE_READ_RETRIES) {
        s[which] = { status: "failed" };
    } else {
        const a = nextAttempt(s);
        s[which] = {
            status: "loading",
            attempt: a,
            waiting: true,
            failures: set.failures + 1,
            recheck: set.recheck === true,
        };
        out.push({ type: "wait", kind: which, attempt: a, delay: machine.readDelay(set.failures) });
        return out;
    }
    return which === "remote" ? settle(s, out) : out;
}

function read(s, which, failures, out, recheck) {
    const a = nextAttempt(s);
    s[which] = { status: "loading", attempt: a, waiting: false, failures, recheck: recheck === true };
    out.push({
        type: which === "remote" ? "read-remote" : "read-screen",
        attempt: a,
        timeout: which === "remote" ? machine.REMOTE_READ_TIMEOUT : machine.SCREEN_TIMEOUT,
    });
    return out;
}

machine.step = function (s, e) {
    const t = e.type;
    const d = s.dialog;
    if (t === "devices.flag") {
        const enabled = e.enabled === true;
        if (s.devices === enabled) {
            return [];
        }
        s.devices = enabled;
        return settle(s, []);
    } else if (t === "main.changed") {
        // Both settings are read afresh from each app half that answers.
        const out = [];
        abortSetting(s.remote, out);
        abortSetting(s.screen, out);
        if (e.active) {
            read(s, "remote", 0, out);
            read(s, "screen", 0, out);
        } else {
            s.remote = { status: e.pending ? "pending" : "inactive" };
            s.screen = { status: e.pending ? "pending" : "inactive" };
            s.restarting = false;
            s.restartingEnabling = false;
            s.recheckRemote = false;
        }
        return settle(s, out);
    } else if (t === "service.changed") {
        const restarting = e.restarting === true;
        const enabling = e.enabling === true;
        const epoch = typeof e.epoch === "number" ? e.epoch : s.restartEpoch;
        const remote = typeof e.remote === "boolean" ? e.remote : null;
        const bumped = !e.initial && epoch !== s.restartEpoch;
        const canSyncRemote =
            !restarting &&
            remote != null &&
            (s.remote.status === "ready" || (bumped && (s.remote.status === "failed" || s.remote.status === "loading")));
        const remoteChanged = canSyncRemote && (s.remote.status !== "ready" || s.remote.enabled !== remote);
        const needRecheck = bumped && !restarting && remote == null && s.remote.status === "ready";
        if (
            s.restarting === restarting &&
            s.restartingEnabling === enabling &&
            s.restartEpoch === epoch &&
            !remoteChanged &&
            !needRecheck
        ) {
            return [];
        }
        const out = [];
        const wasEnabled = s.remote.status === "ready" ? s.remote.enabled : null;
        s.restarting = restarting;
        s.restartingEnabling = enabling;
        s.restartEpoch = epoch;
        if (remoteChanged) {
            abortSetting(s.remote, out);
            s.remote = { status: "ready", enabled: remote };
            s.recheckRemote = false;
        } else if (needRecheck) {
            s.recheckRemote = false;
            read(s, "remote", 0, out, true);
        } else if (bumped && !restarting && remote != null) {
            s.recheckRemote = false;
        }
        const turnedOff =
            !s.devices &&
            !e.initial &&
            !restarting &&
            s.address == null &&
            s.remote.status === "ready" &&
            !s.remote.enabled &&
            ((bumped && remote === false) || (remoteChanged && wasEnabled === true));
        if (turnedOff && d.status !== "closed") {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        }
        return bumped ? invalidateDialog(s, out, false, 0, null) : settle(s, out);
    } else if (t === "service.restarted") {
        if (d.status === "code-error" || d.status === "paired" || d.status === "cancelled") {
            return [];
        }
        const out = [];
        const nextPid = e.pid ?? null;
        if (!isServiceChanging(s)) {
            if (nextPid != null && s.remote.status === "ready") {
                s.recheckRemote = false;
                read(s, "remote", 0, out, true);
            } else if (!s.devices && nextPid == null && s.address == null) {
                s.recheckRemote = true;
            }
        }
        return invalidateDialog(s, out, e.delayed === true, 0, nextPid);
    } else if (t === "server.changed") {
        if (s.server === e.available) {
            return [];
        }
        s.server = e.available;
        return settle(s, []);
    } else if (t === "read.done") {
        return readDone(s, "remote", e.attempt, e.enabled);
    } else if (t === "screen.read.done") {
        return readDone(s, "screen", e.attempt, e.enabled);
    } else if (t === "wait.ended" && (e.kind === "remote" || e.kind === "screen")) {
        const set = s[e.kind];
        if (set.status !== "loading" || !set.waiting || set.attempt !== e.attempt) {
            return [];
        }
        return read(s, e.kind, set.failures, [{ type: "abort", attempt: e.attempt }], set.recheck === true);
    } else if (t === "toggled") {
        const r = s.remote;
        // A change reads the setting before it writes, so the switch also works after a read
        // that never answered.
        if ((r.status === "ready" && r.enabled !== e.enabled) || r.status === "failed") {
            return settle(s, change(s, [], e.enabled, false));
        }
        return [];
    } else if (t === "change.done") {
        const r = s.remote;
        if (r.status !== "changing" || r.attempt !== e.attempt) {
            return [];
        }
        s.remote = e.ok ? { status: "ready", enabled: r.enabled } : { status: "failed", previous: r.previous };
        return settle(s, [{ type: "abort", attempt: e.attempt }]);
    } else if (t === "screen.retry") {
        if (s.screen.status !== "failed") {
            return [];
        }
        return read(s, "screen", 0, []);
    } else if (t === "screen.toggled") {
        const c = s.screen;
        let previous = null;
        if (c.status === "ready") {
            if (c.enabled === e.enabled) {
                return [];
            }
            previous = c.enabled;
        } else if (c.status === "failed") {
            previous = c.previous ?? null;
        } else {
            return [];
        }
        const a = nextAttempt(s);
        s.screen = { status: "changing", attempt: a, enabled: e.enabled, restart: false, previous };
        return [{ type: "set-screen", attempt: a, enabled: e.enabled, timeout: machine.SCREEN_TIMEOUT }];
    } else if (t === "screen.change.done") {
        const c = s.screen;
        if (c.status !== "changing" || c.attempt !== e.attempt) {
            return [];
        }
        s.screen = e.ok ? { status: "ready", enabled: c.enabled } : { status: "failed", previous: c.previous };
        return [{ type: "abort", attempt: e.attempt }];
    } else if (t === "dialog.opened") {
        if (d.status !== "closed") {
            return [];
        }
        const out = [{ type: "open-dialog" }];
        if (s.devices) {
            // Never auto-enable Remote access when `devices` is on.
            s.dialog = { status: "restarting" };
            return settle(s, out);
        }
        s.dialog = { status: "turning-on" };
        // Pairing through remote access tries it again after a failure; a chosen address never touches it.
        if (s.remote.status === "failed" && s.address == null) {
            change(s, out, true, false);
        }
        return settle(s, out);
    } else if (t === "dialog.closed") {
        s.recheckRemote = false;
        const out = [];
        cancelActivePair(s, out);
        return toDialog(s, out, { status: "closed" });
    } else if (t === "address.saved") {
        if (d.status === "closed") {
            return [];
        }
        const next = typeof e.address === "string" && e.address.length > 0 ? e.address : null;
        const pairing = d.status === "code" || d.status === "ready" || d.status === "code-error";
        if (pairing && next === s.address) {
            return [];
        }
        const out = [];
        cancelActivePair(s, out);
        abortDialog(s, out);
        out.push({ type: "store-address", address: next });
        s.address = next;
        s.dialog = { status: s.devices ? "restarting" : "turning-on" };
        return settle(s, out);
    } else if (t === "retry") {
        if (d.status !== "failed") {
            return [];
        }
        const tunnelFailed = d.tunnelFailed;
        s.dialog = { status: "turning-on" };
        const out = [];
        // A tunnel that never connected comes back when the service starts it again.
        if (!s.devices && (s.remote.status === "ready" || s.remote.status === "failed")) {
            change(s, out, true, tunnelFailed);
        }
        return settle(s, out);
    } else if (t === "tunnel.found") {
        if (d.status !== "tunnel" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        s.recheckRemote = false;
        return fetchCode(s, [], e.tunnel, e.pid ?? null, true, d.staleRetries ?? 0);
    } else if (t === "tunnel.missing") {
        if (d.status !== "tunnel" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        const out = [{ type: "abort", attempt: e.attempt }];
        if (e.alive && s.recheckRemote) {
            s.recheckRemote = false;
            if (s.remote.status === "ready") {
                read(s, "remote", 0, out, true);
            }
        }
        if (d.retries >= machine.TUNNEL_RETRIES) {
            s.dialog = { status: "failed", tunnelFailed: true };
            return out;
        }
        const a = nextAttempt(s);
        s.dialog = {
            status: "tunnel",
            attempt: a,
            waiting: true,
            retries: d.retries + 1,
            staleRetries: d.staleRetries ?? 0,
        };
        out.push({ type: "wait", kind: "tunnel", attempt: a, delay: machine.TUNNEL_RETRY_DELAY });
        return out;
    } else if (t === "server.ready") {
        if (d.status !== "waiting" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        return fetchCode(s, [], d.address, e.pid ?? null, false, d.staleRetries ?? 0);
    } else if (t === "server.missing") {
        if (d.status !== "waiting" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        if (d.retries >= machine.SERVER_WAIT_RETRIES) {
            s.dialog = { status: "code-error", address: d.address, message: null, statusCode: 0 };
            return [{ type: "abort", attempt: e.attempt }];
        }
        const a = nextAttempt(s);
        s.dialog = {
            status: "waiting",
            attempt: a,
            address: d.address,
            waiting: true,
            retries: d.retries + 1,
            staleRetries: d.staleRetries ?? 0,
        };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "wait", kind: "server", attempt: a, delay: machine.SERVER_WAIT_DELAY },
        ];
    } else if (t === "wait.ended" && e.kind === "server") {
        if (d.status !== "waiting" || !d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        const a = nextAttempt(s);
        s.dialog = {
            status: "waiting",
            attempt: a,
            address: d.address,
            waiting: false,
            retries: d.retries,
            staleRetries: d.staleRetries ?? 0,
        };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "poll-server", attempt: a, timeout: machine.TUNNEL_TIMEOUT },
        ];
    } else if (t === "wait.ended") {
        if (d.status !== "tunnel" || !d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        const a = nextAttempt(s);
        s.dialog = {
            status: "tunnel",
            attempt: a,
            waiting: false,
            retries: d.retries,
            staleRetries: d.staleRetries ?? 0,
        };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "poll-tunnel", attempt: a, timeout: machine.TUNNEL_TIMEOUT },
        ];
    } else if (t === "code.stale") {
        if (!currentCode(s, e.attempt)) {
            return [];
        }
        const nextPid = e.pid ?? null;
        const stale = (d.staleRetries ?? 0) + 1;
        if (!s.devices && s.address == null && !isServiceChanging(s) && stale < machine.STALE_CODE_RETRIES) {
            s.recheckRemote = true;
        }
        return invalidateDialog(s, [], nextPid == null, stale, nextPid);
    } else if (t === "code.loaded" || t === "code.failed") {
        if (!currentCode(s, e.attempt)) {
            return [];
        }
        const address = addressOf(s);
        if (t === "code.failed") {
            s.dialog = {
                status: "code-error",
                address,
                message: typeof e.message === "string" && e.message.length > 0 ? e.message : null,
                statusCode: typeof e.status === "number" ? e.status : 0,
            };
        } else {
            const rawUrls = Array.isArray(e.urls) ? e.urls : address ? [address] : [];
            const orderedUrls = s.devices ? machine.orderUrls(rawUrls, s.address) : address ? [stripTrailingSlash(address)] : [];
            const primary = orderedUrls[0] || stripTrailingSlash(address);
            const links = orderedUrls.length > 0 ? machine.formatLinks(orderedUrls, e.code) : primary ? [`${primary}/auth/connect/${e.code}`] : [];
            s.dialog = {
                status: "ready",
                id: typeof e.id === "string" && e.id.length > 0 ? e.id : null,
                p2p: e.p2p === true,
                address: primary,
                urls: orderedUrls,
                relays: Array.isArray(e.relays) ? e.relays : [],
                links,
                hostname: typeof e.hostname === "string" && e.hostname.length > 0 ? e.hostname : null,
                code: e.code,
                url: links[0] || `${primary}/auth/connect/${e.code}`,
                expiresIn: e.expiresIn,
                loadedAt: e.now,
                pid: e.pid ?? null,
                refreshing: null,
                staleRetries: 0,
            };
        }
        return [{ type: "abort", attempt: e.attempt }];
    } else if (t === "pair.completed") {
        if (d.status !== "ready" || (e.id != null && d.id != null && d.id !== e.id)) {
            return [];
        }
        const out = [];
        abortDialog(s, out);
        s.dialog = {
            status: "paired",
            device: e.device && typeof e.device === "object" ? e.device : null,
        };
        out.push({ type: "devices.refresh" });
        return out;
    } else if (t === "pair.cancelled") {
        if (d.status !== "ready" || (e.id != null && d.id != null && d.id !== e.id)) {
            return [];
        }
        if (e.reason === "expired") {
            if (d.refreshing == null) {
                return refresh(s);
            }
            return [];
        }
        const out = [];
        abortDialog(s, out);
        if (e.reason === "policy") {
            s.dialog = {
                status: "code-error",
                address: addressOf(s),
                message: typeof e.message === "string" && e.message.length > 0 ? e.message : null,
                statusCode: 403,
            };
        } else {
            // Guess limit or cancellation: NEVER auto-regenerate; wait for explicit Refresh click.
            s.dialog = {
                status: "cancelled",
                reason: typeof e.reason === "string" && e.reason.length > 0 ? e.reason : "guess_limit",
            };
        }
        return out;
    } else if (t === "code.refresh") {
        if (d.status === "code-error" || d.status === "paired" || d.status === "cancelled") {
            return fetchCode(s, [], s.devices ? (s.address ?? "") : (d.address || ""), null, s.devices ? false : s.address == null, 0);
        } else if (d.status === "ready" && d.refreshing == null) {
            return refresh(s);
        }
        return [];
    } else if (t === "tick") {
        // Codes are single-use, so the link is replaced as soon as the server forgets the code.
        // Never auto-refresh `cancelled` (burned), `paired`, or `code-error` states.
        if (d.status === "ready" && d.refreshing == null && remaining(s, e.now) === 0) {
            return refresh(s);
        }
        return [];
    }
    return [];
};

// What the page shows (`viewPairingPage`).
machine.page = function (s) {
    const r = s.remote;
    const c = s.screen;
    const mainActive = r.status !== "pending" && r.status !== "inactive";
    function checked(set) {
        return (
            ((set.status === "changing" || set.status === "ready") && set.enabled) ||
            (set.status === "failed" && set.previous === true)
        );
    }
    return {
        devicesEnabled: s.devices === true,
        mainActive,
        pairDisabled: s.devices
            ? !s.server || isServiceChanging(s)
            : !mainActive || !s.server || (r.status === "changing" && !r.enabled),
        // A change shows its target; a failed one shows the setting it left.
        remoteChecked: checked(r),
        remoteDisabled: r.status !== "ready" && r.status !== "failed",
        remoteError: r.status === "failed",
        screenChecked: checked(c),
        // A failed read or change keeps the switch enabled, so flipping it tries again.
        screenDisabled: c.status !== "ready" && c.status !== "failed",
        screenError: c.status === "failed",
        unavailable: s.devices ? !s.server : r.status === "inactive" || !s.server,
    };
};

module.exports = machine;