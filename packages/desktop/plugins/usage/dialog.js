// Lazily loaded controller for the Usage dialog: opening, closing, retrying, reloading on account
// or workspace changes, timed limits fetches, minute-boundary Go countdown scheduling, preview
// fixture resolution, and memoized body rendering.

function create(deps) {
    const {
        I18n,
        Composer,
        Models,
        Sessions,
        Server,
        Dialog,
        Commands,
        System,
        Theme,
        changed,
        state,
        cacheKey,
        computeWorkspaceSig,
        publishBadges,
        getLimits,
        getMachine,
        getView,
    } = deps;

    let openState = null;
    let timeoutHandle = null;
    let tickHandle = null;
    let tickDueMs = null;

    function cancelHandle(h) {
        if (h != null) {
            try {
                task.cancel(h);
            } catch {
                // Already settled.
            }
        }
    }

    function clearTimeout() {
        cancelHandle(timeoutHandle);
        timeoutHandle = null;
    }

    function clearTicker() {
        cancelHandle(tickHandle);
        tickHandle = null;
        tickDueMs = null;
    }

    function syncUsage(effect) {
        const current = openState;
        if (current == null) {
            return;
        }
        const machine = getMachine();
        const directory = current.directory;
        const attempt = effect.attempt;
        clearTimeout();

        // Offline / fixture window: no live Console server to query, so show signed out at once.
        if (!Server.IsLive()) {
            machine.step(current, { type: "loaded", attempt, info: null });
            changed.Fire();
            return;
        }

        const key = cacheKey(directory);
        const gen = state.invalidationGen;
        const sigAtFetch = state.workspaceSig ?? computeWorkspaceSig(Models.List());

        timeoutHandle = task.delay(machine.TIMEOUT_S, () => {
            timeoutHandle = null;
            if (gen !== state.invalidationGen) {
                return;
            }
            const cur = openState;
            if (cur == null) {
                return;
            }
            const before = cur.load.status;
            machine.step(cur, { type: "timed-out", attempt });
            if (cur.load.status !== before) {
                changed.Fire();
            }
        });

        task.spawn(async () => {
            // Pass explicit timeout to bypass `get_text_ready`'s 503 retry loop and fail fast on
            // declared `503 ServiceUnavailableError` (`packages/app/src/usage/dialog.tsx:93-106`).
            const path = `/api/experimental/usage/limits?location%5Bdirectory%5D=${Server.EncodeUri(directory)}`;
            const res = await Server.RequestAsync("GET", path, null, { timeout: machine.TIMEOUT_S });
            if (gen !== state.invalidationGen) {
                return;
            }
            const limits = res.ok ? getLimits() : null;
            const parsed = limits != null ? limits.parseInfo(res.json) : null;
            if (parsed != null) {
                state.resolvedAny = true;
                state.workspaceSig = sigAtFetch;
                state.cache[key] = parsed;
                publishBadges();
            } else if (limits != null && limits.isSignedOutResponse(res)) {
                state.resolvedAny = true;
                delete state.cache[key];
                publishBadges();
            }
            const cur = openState;
            if (cur == null || cur.directory !== directory) {
                return;
            }
            let event;
            if (limits != null && limits.isSignedOutResponse(res)) {
                event = { type: "loaded", attempt, info: null };
            } else if (parsed != null) {
                event = { type: "loaded", attempt, info: parsed };
            } else {
                event = { type: "failed", attempt };
            }
            const before = cur.load;
            machine.step(cur, event);
            if (cur.load !== before) {
                clearTimeout();
                changed.Fire();
            }
        });
    }

    function closeState() {
        openState = null;
        clearTimeout();
        clearTicker();
    }

    function openDialog() {
        const directory = Composer.Directory();
        const cm = Composer.Model();
        const model = cm != null ? { provider: cm.providerId, model: cm.modelId, name: cm.name } : null;
        const session = Sessions.Routed();
        const credits = session != null && session.lastErrorStatus === 402;
        const cached = state.cache[cacheKey(directory)] ?? null;
        const [nextState, effect] = getMachine().open(directory, model, credits, cached);
        openState = nextState;
        changed.Fire();
        Dialog.Open("main");
        syncUsage(effect);
    }

    function retry() {
        const cur = openState;
        if (cur == null) {
            openDialog();
            return;
        }
        const effect = getMachine().step(cur, { type: "retry" });
        changed.Fire();
        if (effect != null) {
            syncUsage(effect);
        }
    }

    // Schedules a single wake at the next minute boundary where a Go countdown text changes.
    function scheduleCountdown(go, nowMs) {
        if (go == null) {
            clearTicker();
            return;
        }
        let earliest = null;
        for (const m of [go.rolling, go.weekly, go.monthly]) {
            const diff = m.resetsAt - nowMs;
            if (diff > 60000) {
                const rem = diff % 60000;
                // Wait for the next minute boundary so open dialogs tick down without extra
                // frame wakeups right after opening on an exact minute.
                const waitMs = rem === 0 ? 60000 : rem + 1;
                const due = nowMs + waitMs;
                if (earliest == null || due < earliest) {
                    earliest = due;
                }
            }
        }
        if (earliest == null) {
            clearTicker();
            return;
        }
        if (tickHandle != null && tickDueMs === earliest) {
            return;
        }
        clearTicker();
        tickDueMs = earliest;
        const delayS = Math.max(0.01, (earliest - nowMs) / 1000);
        tickHandle = task.delay(delayS, () => {
            tickHandle = null;
            tickDueMs = null;
            if (Dialog.IsOpen("main")) {
                changed.Fire();
            }
        });
    }

    // Resolves preview fixture data passed directly to `OpenDialog.data` (stories and scenes).
    function previewState(data) {
        if (!data || typeof data !== "object" || typeof data.load !== "string") {
            return [null, null, false];
        }
        let model = null;
        if (
            data.model &&
            typeof data.model === "object" &&
            typeof data.model.provider === "string" &&
            typeof data.model.model === "string" &&
            typeof data.model.name === "string"
        ) {
            model = { provider: data.model.provider, model: data.model.model, name: data.model.name };
        }
        const credits = data.credits === true;
        const kind = data.load;
        if (kind === "ready") {
            const info = getLimits().parseInfo(data.info);
            if (info != null) {
                return [{ status: "ready", info }, model, credits];
            }
            return [{ status: "failed" }, model, credits];
        } else if (kind === "signed-out") {
            return [{ status: "signed-out" }, model, credits];
        } else if (kind === "loading") {
            return [{ status: "loading", attempt: 0 }, model, credits];
        } else {
            return [{ status: "failed" }, model, credits];
        }
    }

    function reloadOpenDialog() {
        const cur = openState;
        if (cur == null || !Dialog.IsOpen("main")) {
            return;
        }
        clearTimeout();
        clearTicker();
        const [nextState, effect] = getMachine().open(cur.directory, cur.model, cur.credits, null);
        openState = nextState;
        changed.Fire();
        syncUsage(effect);
    }

    function render(v, props) {
        let load;
        let model;
        let credits;
        const [pLoad, pModel, pCredits] = previewState(props.data);
        if (pLoad != null) {
            load = pLoad;
            model = pModel;
            credits = pCredits;
        } else if (openState != null) {
            load = openState.load;
            model = openState.model;
            credits = openState.credits;
        } else {
            return null;
        }

        const nowMs = System.Now();
        const go = load.status === "ready" || load.status === "refreshing" ? load.info.go : null;
        scheduleCountdown(go, nowMs);

        const minuteBucket =
            go != null
                ? `${Math.max(1, Math.floor((go.rolling.resetsAt - nowMs) / 60000))}:${Math.max(1, Math.floor((go.weekly.resetsAt - nowMs) / 60000))}:${Math.max(1, Math.floor((go.monthly.resetsAt - nowMs) / 60000))}`
                : "";
        const previewKey =
            props.data && typeof props.data === "object" && props.data.key != null
                ? String(props.data.key)
                : "";
        const memoVersion = `${changed.Version()}:${previewKey}:${load.status}:${minuteBucket}:${Theme.Current().id}:${Theme.IsDark()}:${I18n.Locale().id}`;

        const usageUrl =
            load.status === "ready" || load.status === "refreshing"
                ? load.info.workspace.usageUrl
                : "";

        return v.Memo("usage-dialog-body", memoVersion, () => {
            return getView().render(I18n, load, model, credits, nowMs, {
                onRetry: retry,
                onSignIn: () => {
                    closeState();
                    Dialog.Close();
                    Commands.Run("provider.connect", "opencode");
                },
                onSwitch: () => {
                    closeState();
                    Dialog.Close();
                    Commands.Run("model");
                },
                onDetails: () => {
                    if (usageUrl !== "") {
                        System.OpenExternal(usageUrl);
                    }
                },
            });
        });
    }

    return {
        openDialog,
        closeState,
        reloadOpenDialog,
        render,
    };
}

module.exports = { create };
