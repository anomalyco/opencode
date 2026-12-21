// View usage (`composer/commands.tsx:90-130`, `usage/dialog.tsx`, `usage/machine.ts`): the
// location's OpenCode Go allowance and Console budgets, read from the server each time the
// dialog opens. Limits read before show while the new read runs; a read that fails, or takes
// longer than 15 s, offers Try again; a server not signed in to Console says so.

const plugin = require("@opencode/plugin");
const limits = require("./limits");
const machine = require("./machine");
let _view = null;
function getView() {
    return _view || (_view = require("./view.js"));
}

// Canonical palette slot matching the former `commands::order::USAGE_VIEW`.
const PALETTE_ORDER = 560;

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Composer = ctx.GetService("Composer");
    const Models = ctx.GetService("Models");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Dialog = ctx.GetService("Dialog");
    const Commands = ctx.GetService("Commands");
    const System = ctx.GetService("System");
    const Theme = ctx.GetService("Theme");

    const changed = ctx.CreateSignal();
    const cache = {};
    const syncedKeys = {};
    // Start `true` so the first resolved fetch after waking from dormancy authoritatively clears
    // host-retained badges/Go usage when signed out or limits are empty; skip clearing on a
    // pre-fetch cache miss until this VM has resolved a read.
    let badgesPublished = true;
    let goPublished = true;
    let resolvedAny = false;
    let modelPickerOpen = false;
    let openState = null;
    let timeoutHandle = null;
    let tickHandle = null;
    let tickDueMs = null;
    let catalogEpoch = 0;
    // Monotonic invalidation counter so in-flight responses from a prior account or workspace
    // never repopulate the cache after an account switch or sign-out.
    let invalidationGen = 0;
    // Compact signature of Console/Go providers & workspace names (never retains `Models.List()`).
    let workspaceSig = null;
    // Compact per-catalog set of Console-served provider IDs (never retains `Models.List()`).
    let servedProviders = null;
    let lastPublished = null;
    // Write-through caches kept fresh by `Server.Connected` and `I18n.Changed` (both sort ahead of
    // `Sessions.RoutedChanged` in `fire_watched`) so `RoutedChanged` skips redundant bridge reads.
    let currentServer = null;
    let currentLocale = null;

    function readServer() {
        currentServer = Servers.Current() || "";
        return currentServer;
    }

    function readLocale() {
        currentLocale = I18n.Locale().id;
        return currentLocale;
    }

    function computeWorkspaceSig(models) {
        const map = {};
        for (const m of models) {
            if (
                m.providerId === "opencode" ||
                m.providerId === "opencode-go" ||
                m.integration === "opencode"
            ) {
                let cur = map[m.providerId];
                if (cur == null) {
                    cur = {
                        name: m.providerName || "",
                        integration: m.integration || "",
                        free: false,
                        paid: false,
                    };
                    map[m.providerId] = cur;
                }
                if (m.free) {
                    cur.free = true;
                } else {
                    cur.paid = true;
                }
            }
        }
        const ids = Object.keys(map).sort();
        let out = `${readServer()}`;
        for (const id of ids) {
            const c = map[id];
            out += `\n${id}=${c.name}|${c.integration}|${c.free ? "f" : ""}${c.paid ? "p" : ""}`;
        }
        return out;
    }

    function clearCache(clearPublished) {
        invalidationGen++;
        for (const k of Object.keys(cache)) {
            delete cache[k];
        }
        for (const k of Object.keys(syncedKeys)) {
            delete syncedKeys[k];
        }
        lastPublished = null;
        if (clearPublished) {
            resolvedAny = true;
            publishBadges();
        }
    }

    function cacheKey(directory) {
        return `${readServer()}\n${directory}`;
    }

    function isServedEntry(m) {
        return (
            m.providerId !== "opencode-go" &&
            (m.providerId === "opencode" || m.integration === "opencode")
        );
    }

    function recordServedProviders(models, server, epoch) {
        const set = {};
        let any = false;
        for (const m of models) {
            if (isServedEntry(m)) {
                set[m.providerId] = true;
                any = true;
            }
        }
        servedProviders = { server, epoch, set, any };
        return set;
    }

    function hasNoServedModels(server) {
        return (
            servedProviders != null &&
            servedProviders.server === server &&
            servedProviders.epoch === catalogEpoch &&
            !servedProviders.any
        );
    }

    function isServedProvider(providerId, server) {
        if (providerId === "opencode-go") {
            return false;
        }
        if (providerId === "opencode") {
            return true;
        }
        const srv = server != null ? server : readServer();
        if (
            servedProviders != null &&
            servedProviders.server === srv &&
            servedProviders.epoch === catalogEpoch
        ) {
            return servedProviders.set[providerId] === true;
        }
        const set = recordServedProviders(Models.List(), srv, catalogEpoch);
        return set[providerId] === true;
    }

    function publishBadgesFor(directory, server, locale) {
        const key = `${server}\n${directory}`;
        const info = cache[key];
        if (info == null) {
            if (!resolvedAny) {
                return;
            }
            lastPublished = null;
            if (badgesPublished) {
                badgesPublished = false;
                Models.SetBadges([]);
            }
            if (goPublished) {
                goPublished = false;
                Models.SetGoUsage(null);
            }
            return;
        }
        const resolvedLocale = locale != null ? locale : readLocale();
        if (
            lastPublished != null &&
            lastPublished.key === key &&
            lastPublished.info === info &&
            lastPublished.epoch === catalogEpoch &&
            lastPublished.locale === resolvedLocale
        ) {
            return;
        }
        const badges = [];
        if (info.budgets.length > 0) {
            const models = Models.List();
            const servedSet = {};
            let anyServed = false;
            for (const m of models) {
                const served = isServedEntry(m);
                if (served) {
                    servedSet[m.providerId] = true;
                    anyServed = true;
                }
                if (!m.free) {
                    const left = limits.modelLeft(info, m.providerId, m.modelId, served);
                    if (left != null) {
                        const reached = left <= 0;
                        const label = reached
                            ? I18n.T("usage.budget.reached")
                            : I18n.T("usage.budget.left", { amount: limits.money(I18n, left, false) });
                        badges.push({
                            providerId: m.providerId,
                            modelId: m.modelId,
                            label,
                            critical: reached,
                            left,
                        });
                    }
                }
            }
            servedProviders = { server, epoch: catalogEpoch, set: servedSet, any: anyServed };
        }
        if (badges.length > 0 || badgesPublished) {
            badgesPublished = badges.length > 0;
            Models.SetBadges(badges);
        }
        const go = info.go;
        if (go != null || goPublished) {
            goPublished = go != null;
            Models.SetGoUsage(go);
        }
        lastPublished = { key, info, epoch: catalogEpoch, locale: resolvedLocale };
    }

    function publishBadges() {
        publishBadgesFor(Composer.Directory(), readServer(), null);
    }

    function refreshForPicker() {
        if (!Server.IsLive()) {
            return;
        }
        const directory = Composer.Directory();
        const key = cacheKey(directory);
        const gen = invalidationGen;
        const sigAtFetch = workspaceSig ?? computeWorkspaceSig(Models.List());
        syncedKeys[key] = true;
        task.spawn(async () => {
            // Pass explicit timeout to bypass `get_text_ready`'s 503 retry loop and fail fast on
            // declared `503 ServiceUnavailableError` (`packages/app/src/usage/dialog.tsx:93-106`).
            const path = `/api/experimental/usage/limits?location%5Bdirectory%5D=${Server.EncodeUri(directory)}`;
            const res = await Server.RequestAsync("GET", path, null, { timeout: machine.TIMEOUT_S });
            if (gen !== invalidationGen || !res.ok) {
                return;
            }
            resolvedAny = true;
            const parsed = limits.parseInfo(res.json);
            if (parsed != null) {
                workspaceSig = sigAtFetch;
                cache[key] = parsed;
            } else {
                delete cache[key];
            }
            publishBadges();
        });
    }

    // Match `createUsageLimits` (`packages/app/src/usage/model.tsx`, `opencode#66845`): only
    // OpenCode Console limits models, so load limits automatically once a Console model is active.
    function ensureLimitsForActiveModel(directory, server) {
        const hasTarget = directory != null && server != null;
        if (!hasTarget && !Server.IsLive()) {
            return;
        }
        const dir = hasTarget ? directory : Composer.Directory();
        const srv = hasTarget ? server : readServer();
        const key = `${srv}\n${dir}`;
        if (cache[key] != null || syncedKeys[key] || hasNoServedModels(srv)) {
            return;
        }
        if (hasTarget && !Server.IsLive()) {
            return;
        }
        const cm = Composer.Model();
        if (cm == null) {
            return;
        }
        if (isServedProvider(cm.providerId, srv)) {
            refreshForPicker();
        }
    }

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
        const gen = invalidationGen;
        const sigAtFetch = workspaceSig ?? computeWorkspaceSig(Models.List());

        timeoutHandle = task.delay(machine.TIMEOUT_S, () => {
            timeoutHandle = null;
            if (gen !== invalidationGen) {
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
            if (gen !== invalidationGen) {
                return;
            }
            const parsed = res.ok ? limits.parseInfo(res.json) : null;
            if (parsed != null) {
                resolvedAny = true;
                workspaceSig = sigAtFetch;
                cache[key] = parsed;
                publishBadges();
            } else if (res.ok && limits.isSignedOutResponse(res)) {
                resolvedAny = true;
                delete cache[key];
                publishBadges();
            }
            const cur = openState;
            if (cur == null || cur.directory !== directory) {
                return;
            }
            let event;
            if (res.ok && limits.isSignedOutResponse(res)) {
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
        const cached = cache[cacheKey(directory)] ?? null;
        const [state, effect] = machine.open(directory, model, credits, cached);
        openState = state;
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
        const effect = machine.step(cur, { type: "retry" });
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
            const info = limits.parseInfo(data.info);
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

    let commandReg = null;
    let dialogReg = null;

    function register() {
        if (commandReg != null) {
            commandReg.Withdraw();
        }
        if (dialogReg != null) {
            dialogReg.Withdraw();
        }

        commandReg = ctx.AddCommand({
            id: "view",
            title: I18n.T("command.usage.view"),
            description: I18n.T("command.usage.view.description"),
            order: PALETTE_ORDER,
            slash: { name: "usage" },
            enabled: () => Composer.Active() || Server.IsLive(),
            run: () => {
                openDialog();
            },
        });

        dialogReg = ctx.AddDialog({
            id: "main",
            title: I18n.T("usage.title"),
            size: "normal",
            layer: "standard",
            radius: 12,
            hideScrollbar: true,
            render: (v, props) => {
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
                    (load.status === "ready" || load.status === "refreshing") && load.info.workspace != null
                        ? load.info.workspace.usageUrl
                        : "";

                return v.Memo("usage-dialog-body", memoVersion, () => {
                    return getView().render(I18n, load, model, credits, nowMs, {
                        onRetry: retry,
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
            },
            onDismiss: closeState,
        });
    }

    register();
    I18n.Changed.Connect((localeId) => {
        currentLocale = typeof localeId === "string" ? localeId : I18n.Locale().id;
        register();
        publishBadges();
    });
    Composer.PickerChanged.Connect((kind) => {
        modelPickerOpen = kind === "model";
        if (modelPickerOpen) {
            publishBadges();
            refreshForPicker();
        } else if (kind == null) {
            ensureLimitsForActiveModel();
        }
    });
    function reloadOpenDialog() {
        const cur = openState;
        if (cur == null || !Dialog.IsOpen("main")) {
            return;
        }
        clearTimeout();
        clearTicker();
        const [state, effect] = machine.open(cur.directory, cur.model, cur.credits, null);
        openState = state;
        changed.Fire();
        syncUsage(effect);
    }

    function onAccountChanged() {
        catalogEpoch++;
        servedProviders = null;
        workspaceSig = null;
        clearCache(true);
        reloadOpenDialog();
        if (modelPickerOpen) {
            refreshForPicker();
        } else {
            ensureLimitsForActiveModel();
        }
    }

    Models.Changed.Connect(() => {
        catalogEpoch++;
        servedProviders = null;
        const nextSig = computeWorkspaceSig(Models.List());
        const workspaceChanged = workspaceSig != null && nextSig !== workspaceSig;
        workspaceSig = nextSig;
        if (workspaceChanged) {
            clearCache(true);
            reloadOpenDialog();
        } else {
            publishBadges();
        }
        if (modelPickerOpen) {
            refreshForPicker();
        } else {
            ensureLimitsForActiveModel();
        }
    });
    Sessions.RoutedChanged.Connect((s) => {
        const dir =
            s != null && typeof s.directory === "string" && s.directory !== ""
                ? s.directory
                : Composer.Directory();
        const server = currentServer != null ? currentServer : readServer();
        publishBadgesFor(dir, server, currentLocale);
        ensureLimitsForActiveModel(dir, server);
    });
    Server.Connected.Connect(() => {
        readServer();
        catalogEpoch++;
        servedProviders = null;
        workspaceSig = null;
        clearCache(false);
        reloadOpenDialog();
        publishBadges();
        ensureLimitsForActiveModel();
    });
    Server.OnEvent("credential.switched").Connect(onAccountChanged);
    Server.OnEvent("credential.updated").Connect(onAccountChanged);
    Server.OnEvent("integration.updated").Connect(onAccountChanged);
    Server.OnEvent("session.execution.succeeded").Connect((event) => {
        const routed = Sessions.Routed();
        if (routed == null) {
            return;
        }
        const payload = event.data;
        const data =
            payload && typeof payload === "object" && payload.sessionID == null ? payload.data : payload;
        if (!data || typeof data !== "object" || data.sessionID !== routed.id) {
            return;
        }
        const key = cacheKey(Composer.Directory());
        if (cache[key] != null || (!resolvedAny && !syncedKeys[key])) {
            refreshForPicker();
        }
    });
    ensureLimitsForActiveModel();

    ctx.Disposing.Connect(closeState);
});
