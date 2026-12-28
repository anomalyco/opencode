// Lazily loaded background sync and badge-publishing controller for the Usage plugin. Keeping
// workspace-signature hashing, badge emission, and picker fetches out of `init.js` avoids loading
// them during cold startup until a Console-served model, model picker, or catalog update runs.

// Mirrors `machine.TIMEOUT_S` (`USAGE_LOAD_TIMEOUT_MS`) so background picker fetches avoid
// loading `machine.js` until the user opens the Usage dialog.
const TIMEOUT_S = 15;

function create(deps) {
    const {
        I18n,
        Composer,
        Models,
        Sessions,
        Server,
        state,
        readServer,
        readLocale,
        cacheKey,
        isServedEntry,
        clearCache,
        publishBadges,
        reloadOpenDialog,
        ensureLimitsForActiveModel,
        getLimits,
    } = deps;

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

    function publishBadgesFor(directory, server, locale) {
        const key = `${server}\n${directory}`;
        const info = state.cache[key];
        if (info == null) {
            if (!state.resolvedAny) {
                return;
            }
            state.lastPublished = null;
            if (state.badgesPublished) {
                state.badgesPublished = false;
                Models.SetBadges([]);
            }
            if (state.goPublished) {
                state.goPublished = false;
                Models.SetGoUsage(null);
            }
            return;
        }
        const resolvedLocale = locale != null ? locale : readLocale();
        if (
            state.lastPublished != null &&
            state.lastPublished.key === key &&
            state.lastPublished.info === info &&
            state.lastPublished.epoch === state.catalogEpoch &&
            state.lastPublished.locale === resolvedLocale
        ) {
            return;
        }
        const badges = [];
        if (info.budgets.length > 0) {
            const limits = getLimits();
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
            state.servedProviders = { server, epoch: state.catalogEpoch, set: servedSet, any: anyServed };
        }
        if (badges.length > 0 || state.badgesPublished) {
            state.badgesPublished = badges.length > 0;
            Models.SetBadges(badges);
        }
        const go = info.go;
        if (go != null || state.goPublished) {
            state.goPublished = go != null;
            Models.SetGoUsage(go);
        }
        state.lastPublished = { key, info, epoch: state.catalogEpoch, locale: resolvedLocale };
    }

    function refreshForPicker() {
        if (!Server.IsLive()) {
            return;
        }
        const directory = Composer.Directory();
        const key = cacheKey(directory);
        const gen = state.invalidationGen;
        const sigAtFetch = state.workspaceSig ?? computeWorkspaceSig(Models.List());
        state.syncedKeys[key] = true;
        task.spawn(async () => {
            // Pass explicit timeout to bypass `get_text_ready`'s 503 retry loop and fail fast on
            // declared `503 ServiceUnavailableError` (`packages/app/src/usage/dialog.tsx:93-106`).
            const path = `/api/experimental/usage/limits?location%5Bdirectory%5D=${Server.EncodeUri(directory)}`;
            const res = await Server.RequestAsync("GET", path, null, { timeout: TIMEOUT_S });
            if (gen !== state.invalidationGen || !res.ok) {
                return;
            }
            state.resolvedAny = true;
            const parsed = getLimits().parseInfo(res.json);
            if (parsed != null) {
                state.workspaceSig = sigAtFetch;
                state.cache[key] = parsed;
            } else {
                delete state.cache[key];
            }
            publishBadges();
        });
    }

    function onModelsChanged() {
        state.catalogEpoch++;
        state.servedProviders = null;
        const nextSig = computeWorkspaceSig(Models.List());
        const workspaceChanged = state.workspaceSig != null && nextSig !== state.workspaceSig;
        state.workspaceSig = nextSig;
        if (workspaceChanged) {
            clearCache(true);
            reloadOpenDialog();
        } else {
            publishBadges();
        }
        if (state.modelPickerOpen) {
            refreshForPicker();
        } else {
            ensureLimitsForActiveModel();
        }
    }

    function onSessionSucceeded(event) {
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
        if (state.cache[key] != null || (!state.resolvedAny && !state.syncedKeys[key])) {
            refreshForPicker();
        }
    }

    return {
        computeWorkspaceSig,
        publishBadgesFor,
        refreshForPicker,
        onModelsChanged,
        onSessionSucceeded,
    };
}

module.exports = { create };
