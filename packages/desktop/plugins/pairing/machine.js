// The pairing page (Desktop's `machine.ts`): the remote access setting, the Pair a device
// dialog that turns it on, and the display sleep setting. One transition owns them, so the dialog
// follows every change of remote access in the same event. `issued` is the last attempt handed
// out; each request and timer carries its attempt, and a stale one changes nothing. `step`
// changes the state and returns the effects.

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
machine.CODE_TIMEOUT = 15;
machine.SCREEN_TIMEOUT = 15;

// The wait before read retry `failures`: 1, 2, then 4 seconds.
machine.readDelay = function (failures) {
    return Math.min(2 ** Math.min(failures, 5), 30);
};

machine.create = function (server, address) {
    return {
        issued: 0,
        server,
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
    if (d.status === "tunnel" || d.status === "code") {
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

function toDialog(s, out, d) {
    const cur = s.dialog;
    if (
        cur.status === d.status &&
        cur.tunnelFailed === d.tunnelFailed &&
        (cur.status === "closed" ||
            cur.status === "unavailable" ||
            cur.status === "turning-on" ||
            cur.status === "failed")
    ) {
        return out;
    }
    abortDialog(s, out);
    s.dialog = d;
    return out;
}

function startTunnel(s, out) {
    abortDialog(s, out);
    const attempt = nextAttempt(s);
    s.dialog = { status: "tunnel", attempt, waiting: false, retries: 0 };
    out.push({ type: "poll-tunnel", attempt, timeout: machine.TUNNEL_TIMEOUT });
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

function fetchAddressCode(s, out, address) {
    abortDialog(s, out);
    const attempt = nextAttempt(s);
    s.dialog = { status: "code", attempt, address };
    out.push({ type: "fetch-code", attempt, timeout: machine.CODE_TIMEOUT });
    return out;
}

function setUp(s, out) {
    const r = s.remote;
    if (r.status === "inactive") {
        return toDialog(s, out, { status: "unavailable" });
    } else if (r.status === "failed") {
        return toDialog(s, out, { status: "failed", tunnelFailed: false });
    } else if (r.status === "ready" && r.enabled) {
        return startTunnel(s, out);
    } else if (r.status === "ready") {
        return toDialog(s, change(s, out, true, false), { status: "turning-on" });
    }
    return toDialog(s, out, { status: "turning-on" });
}

// Moves an open dialog to the phase that follows from remote access and the server
// (`packages/gui-plugins/src/pairing/machine.ts`, `opencode#67733`).
function settle(s, out) {
    const d = s.dialog;
    const r = s.remote;
    if (d.status === "closed") {
        return out;
    }
    // Codes and the tunnel address come from the local server.
    if (!s.server) {
        return toDialog(s, out, { status: "unavailable" });
    }
    if (d.status === "tunnel" || d.status === "code" || d.status === "ready" || d.status === "code-error") {
        // A chosen address needs only the server.
        if (s.address != null) {
            return out;
        }
        if (r.status === "failed") {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        } else if (r.status === "changing" || (r.status === "ready" && !r.enabled)) {
            return setUp(s, out);
        }
        // Main going away or restarting is a suspension: the code needs only the server.
        return out;
    }
    if (d.status === "failed") {
        if (r.status === "inactive") {
            return toDialog(s, out, { status: "unavailable" });
        } else if (r.status === "changing") {
            return toDialog(s, out, { status: "turning-on" });
        } else if (r.status === "failed") {
            return toDialog(s, out, { status: "failed", tunnelFailed: false });
        } else if (r.status === "ready" && r.enabled && !d.tunnelFailed) {
            // A tunnel that never connected waits for Try again, which restarts the service.
            return startTunnel(s, out);
        }
        return out;
    }
    if (s.address != null) {
        return fetchAddressCode(s, out, s.address);
    }
    return setUp(s, out);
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
    const attempt = nextAttempt(s);
    s.dialog.refreshing = attempt;
    return [{ type: "fetch-code", attempt, timeout: machine.CODE_TIMEOUT }];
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
    } else if (set.failures >= machine.REMOTE_READ_RETRIES) {
        s[which] = { status: "failed" };
    } else {
        const a = nextAttempt(s);
        s[which] = { status: "loading", attempt: a, waiting: true, failures: set.failures + 1 };
        out.push({ type: "wait", kind: which, attempt: a, delay: machine.readDelay(set.failures) });
        return out;
    }
    return which === "remote" ? settle(s, out) : out;
}

function read(s, which, failures, out) {
    const a = nextAttempt(s);
    s[which] = { status: "loading", attempt: a, waiting: false, failures };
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
    if (t === "main.changed") {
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
        }
        return settle(s, out);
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
        return read(s, e.kind, set.failures, [{ type: "abort", attempt: e.attempt }]);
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
        s.dialog = { status: "turning-on" };
        const out = [{ type: "open-dialog" }];
        // Pairing through remote access tries it again after a failure; a chosen address never touches it.
        if (s.remote.status === "failed" && s.address == null) {
            change(s, out, true, false);
        }
        return settle(s, out);
    } else if (t === "dialog.closed") {
        return toDialog(s, [], { status: "closed" });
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
        abortDialog(s, out);
        out.push({ type: "store-address", address: next });
        s.address = next;
        s.dialog = { status: "turning-on" };
        return settle(s, out);
    } else if (t === "retry") {
        if (d.status !== "failed") {
            return [];
        }
        const tunnelFailed = d.tunnelFailed;
        s.dialog = { status: "turning-on" };
        const out = [];
        // A tunnel that never connected comes back when the service starts it again.
        if (s.remote.status === "ready" || s.remote.status === "failed") {
            change(s, out, true, tunnelFailed);
        }
        return settle(s, out);
    } else if (t === "tunnel.found") {
        if (d.status !== "tunnel" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        const a = nextAttempt(s);
        s.dialog = { status: "code", attempt: a, address: e.tunnel };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "fetch-code", attempt: a, timeout: machine.CODE_TIMEOUT },
        ];
    } else if (t === "tunnel.missing") {
        if (d.status !== "tunnel" || d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        if (d.retries >= machine.TUNNEL_RETRIES) {
            s.dialog = { status: "failed", tunnelFailed: true };
            return [{ type: "abort", attempt: e.attempt }];
        }
        const a = nextAttempt(s);
        s.dialog = { status: "tunnel", attempt: a, waiting: true, retries: d.retries + 1 };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "wait", kind: "tunnel", attempt: a, delay: machine.TUNNEL_RETRY_DELAY },
        ];
    } else if (t === "wait.ended") {
        if (d.status !== "tunnel" || !d.waiting || d.attempt !== e.attempt) {
            return [];
        }
        const a = nextAttempt(s);
        s.dialog = { status: "tunnel", attempt: a, waiting: false, retries: d.retries };
        return [
            { type: "abort", attempt: e.attempt },
            { type: "poll-tunnel", attempt: a, timeout: machine.TUNNEL_TIMEOUT },
        ];
    } else if (t === "code.loaded" || t === "code.failed") {
        if (!currentCode(s, e.attempt)) {
            return [];
        }
        const address = addressOf(s);
        if (t === "code.failed") {
            s.dialog = { status: "code-error", address };
        } else {
            const base = address.replace(/\/+$/, "");
            s.dialog = {
                status: "ready",
                address,
                code: e.code,
                url: `${base}/auth/connect/${e.code}`,
                expiresIn: e.expiresIn,
                loadedAt: e.now,
                refreshing: null,
            };
        }
        return [{ type: "abort", attempt: e.attempt }];
    } else if (t === "code.refresh") {
        if (d.status === "code-error") {
            const a = nextAttempt(s);
            s.dialog = { status: "code", attempt: a, address: d.address };
            return [{ type: "fetch-code", attempt: a, timeout: machine.CODE_TIMEOUT }];
        } else if (d.status === "ready" && d.refreshing == null) {
            return refresh(s);
        }
        return [];
    } else if (t === "tick") {
        // Codes are single-use, so the link is replaced as soon as the server forgets the code.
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
        mainActive,
        pairDisabled: !mainActive || !s.server || (r.status === "changing" && !r.enabled),
        // A change shows its target; a failed one shows the setting it left.
        remoteChecked: checked(r),
        remoteDisabled: r.status !== "ready" && r.status !== "failed",
        remoteError: r.status === "failed",
        screenChecked: checked(c),
        // A failed read or change keeps the switch enabled, so flipping it tries again.
        screenDisabled: c.status !== "ready" && c.status !== "failed",
        screenError: c.status === "failed",
        unavailable: r.status === "inactive" || !s.server,
    };
};

module.exports = machine;
