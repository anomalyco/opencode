// The Pairing plugin's app half (Desktop's `main.ts`): once per process. Remote access is a
// setting of the background service, so it changes through `opencode service` as `opencode
// pair --remote` changes it, one command at a time (`service.js`). Keep screen active holds the
// display awake (`Power.KeepAwake`) while the app runs, from launch when the remembered setting
// is on. Windows reach it through the `pairing` contract: a request returns a call id, and its
// outcome lands in `results` under it.

const plugin = require("@opencode/plugin");

let _service = null;
function getService() {
    return _service || (_service = require("./service.js"));
}

const RESULTS_KEPT = 64;

module.exports = plugin.defineApp((ctx) => {
    const Process = ctx.GetService("Process");
    const Store = ctx.GetService("Store");
    const Contracts = ctx.GetService("Contracts");
    const Console = ctx.GetService("Console");
    const Power = ctx.GetService("Power");

    // Whether the display is kept awake, remembered across launches. Earlier versions saved it
    // as JSON text.
    const stored = Store.Value("keepScreenActive", false);
    let lock = null;
    let state = null;
    let disposed = false;
    const results = {};
    const order = [];
    let calls = 0;
    let provided = null;

    function publish() {
        const active = state ? state.active : null;
        const restarting = active != null && (active.step === "setting" || active.step === "starting");
        provided = Contracts.Provide("pairing", {
            screenActive: lock != null,
            remote: state && typeof state.remote === "boolean" ? state.remote : null,
            restarting,
            enabling: restarting && active.request.enabled === true,
            restartEpoch: state ? state.restartEpoch ?? 0 : 0,
            results,
            request: (kind, payload) => request(kind, payload),
        });
    }

    function finish(call, value, err) {
        const key = String(call);
        results[key] = { value, error: err };
        order.push(key);
        while (order.length > RESULTS_KEPT) {
            const oldest = order.shift();
            if (oldest != null) {
                delete results[oldest];
            }
        }
    }

    // Holds or releases the display; false when the system refused.
    function hold(enabled) {
        if (!enabled) {
            if (lock) {
                lock.Release();
                lock = null;
            }
            return true;
        }
        if (lock) {
            return true;
        }
        try {
            lock = Power.KeepAwake("Keep screen active");
            return true;
        } catch (err) {
            Console.Error(`[pairing] keep screen active failed: ${err}`);
            return false;
        }
    }

    function run(effect) {
        if (effect.type === "resolve") {
            finish(effect.call, effect.value ?? null, null);
        } else if (effect.type === "reject") {
            finish(effect.call, null, effect.message);
        } else {
            const attempt = effect.attempt;
            const args = effect.args;
            task.spawn(async () => {
                const all = ["service", ...args];
                // The desktop host resolves bare "opencode" to the bundled/staged CLI and its service
                // environment, matching Desktop's `ctx.cli` (`packages/gui-plugins/src/pairing/main.ts:76-81`).
                const out = await Process.RunAsync({ program: "opencode", args: all, timeout: effect.timeout });
                if (out.ok) {
                    dispatch({ type: "succeeded", attempt, stdout: (out.stdout || "").trim() });
                    return;
                }
                const message = out.error || (out.timedOut ? "timed out" : `exit code ${out.code}`);
                Console.Error(
                    `[pairing] service command failed: ${args.join(" ")}: ${message} ${(out.stderr || "").trim()}`
                );
                dispatch({ type: "failed", attempt, message });
            });
        }
    }

    const queue = [];
    let draining = false;
    function dispatch(event) {
        if (state === null) {
            if (event.type === "disposed") {
                disposed = true;
                publish();
                return;
            }
            state = getService().create();
            if (disposed) {
                getService().step(state, { type: "disposed" });
            }
        }
        queue.push(event);
        if (draining) {
            return;
        }
        draining = true;
        try {
            while (queue.length > 0) {
                for (const effect of getService().step(state, queue.shift())) {
                    run(effect);
                }
            }
        } finally {
            draining = false;
        }
        publish();
    }

    // `remote` reads the setting; `setRemote` turns it on or off (`{enabled, restart}`);
    // `setScreen` holds or releases the display (`{enabled}`) and remembers the choice.
    function request(kind, payload) {
        calls += 1;
        const call = calls;
        if (kind === "remote") {
            dispatch({ type: "requested", call, request: { kind: "get-remote" } });
        } else if (kind === "setRemote") {
            dispatch({
                type: "requested",
                call,
                request: {
                    kind: "set-remote",
                    enabled: payload.enabled === true,
                    restart: payload.restart === true,
                },
            });
        } else if (kind === "setScreen") {
            const enabled = payload.enabled === true;
            if (hold(enabled)) {
                stored.Set(enabled);
                finish(call, enabled, null);
            } else {
                finish(call, null, "Keep screen active failed");
            }
            publish();
        } else {
            finish(call, null, `unknown request ${kind}`);
            publish();
        }
        return call;
    }

    const saved = stored.Get();
    if (saved === true || saved === "true") {
        hold(true);
    }
    publish();

    ctx.Disposing.Connect(() => {
        dispatch({ type: "disposed" });
        hold(false);
        if (provided) {
            provided.Withdraw();
        }
    });
});
