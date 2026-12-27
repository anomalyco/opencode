// Lazily loaded controller for the Site information popover (two-view cookie/cache state machine)
// and site-permission / preference mutation helpers used by Settings > Browser. Keeping these cold
// handlers out of `init.js` avoids parsing them until Site info or Settings is used.

let _site = null;
function getSite() {
    return _site || (_site = require("./site.js"));
}

const INITIAL_SITE_STATE = Object.freeze({ status: "closed", attempt: 0, detailed: false });

function create(deps) {
    const {
        I18n,
        Browser,
        Server,
        Servers,
        Toast,
        Popover,
        prefsStore,
        sitePermsStore,
        preferences,
        pageUrl,
        openSettings,
        refresh,
    } = deps;

    // Site information: the page it describes, and its two-view cookie/cache state machine.
    let siteState = INITIAL_SITE_STATE;
    let sitePage = null;

    // Engine capability probes (gracefully false on older engines without them).
    function engineHas(flag) {
        const eng = Browser.Engine();
        return eng != null && eng[flag] === true;
    }

    function syncSiteDetailed(detailed) {
        if (typeof Browser.SetSiteDetailed === "function") {
            Browser.SetSiteDetailed(detailed);
        }
    }

    function siteDispatch(event) {
        const siteMod = getSite();
        const [nextState, effects] = siteMod.step(siteState, event);
        siteState = nextState;
        syncSiteDetailed(siteState.detailed);
        for (const effect of effects) {
            const described = sitePage;
            if (effect.type === "notify-clear-failed") {
                Toast.Info(I18n.T("site.clearFailed"));
            } else if (described != null) {
                const attempt = effect.attempt;
                const tab = Browser.Get(described.tab);
                if (effect.type === "load") {
                    if (!siteMod.isWeb(described.url)) {
                        siteDispatch({ type: "load.succeeded", attempt, cookies: 0 });
                        continue;
                    }
                    task.delay(siteMod.LOAD_TIMEOUT, () => {
                        siteDispatch({ type: "timeout", phase: "loading", attempt });
                    });
                    task.spawn(async () => {
                        let ok = false;
                        let count = null;
                        try {
                            count = tab != null ? await tab.SiteCookiesAsync() : null;
                            ok = true;
                        } catch (_e) {
                            ok = false;
                        }
                        siteDispatch(ok && typeof count === "number"
                            ? { type: "load.succeeded", attempt, cookies: count }
                            : { type: "load.failed", attempt });
                    });
                } else if (effect.type === "clear-cache") {
                    task.delay(siteMod.CLEAR_TIMEOUT, () => {
                        siteDispatch({ type: "timeout", phase: "clearing", attempt });
                    });
                    task.spawn(async () => {
                        let ok = false;
                        try {
                            if (tab == null || typeof tab.ClearCacheAsync !== "function") {
                                throw new Error("unsupported");
                            }
                            await tab.ClearCacheAsync();
                            ok = true;
                        } catch (_e) {
                            ok = false;
                        }
                        siteDispatch(ok
                            ? { type: "clear.succeeded", attempt }
                            : { type: "clear.failed", attempt });
                    });
                } else {
                    task.delay(siteMod.CLEAR_TIMEOUT, () => {
                        siteDispatch({ type: "timeout", phase: "clearing", attempt });
                    });
                    task.spawn(async () => {
                        let ok = false;
                        try {
                            if (tab == null) {
                                throw new Error("gone");
                            }
                            await tab.ClearSiteAsync();
                            ok = true;
                        } catch (_e) {
                            ok = false;
                        }
                        siteDispatch(ok
                            ? { type: "clear.succeeded", attempt }
                            : { type: "clear.failed", attempt });
                    });
                }
            }
        }
        refresh();
    }

    const siteEnv = {
        I18n,
        state: () => siteState,
        dispatch: siteDispatch,
        server: () => {
            if (Server.IsLocal()) {
                return null;
            }
            for (const s of Servers.List()) {
                if (s.current) {
                    return s.name;
                }
            }
            return null;
        },
        canClearCache: () => engineHas("clearCache"),
        openSettings,
    };

    function updatePreferences(patch) {
        const nextPrefs = { ...preferences(), ...patch };
        prefsStore.Set(nextPrefs);
    }

    function sitePermissionsList() {
        const raw = sitePermsStore.Get();
        if (!Array.isArray(raw)) {
            return [];
        }
        const out = [];
        for (const item of raw) {
            if (
                item != null && typeof item === "object"
                && typeof item.origin === "string" && /^https?:\/\//i.test(item.origin)
                && typeof item.permission === "string"
                && (item.setting === "allow" || item.setting === "block")
            ) {
                out.push({
                    origin: item.origin,
                    permission: item.permission,
                    setting: item.setting,
                });
            }
        }
        return out;
    }

    function setSitePermission(origin, permission, setting) {
        if (!/^https?:\/\//i.test(origin)) {
            return;
        }
        const list = sitePermissionsList();
        let updated = false;
        for (const d of list) {
            if (d.origin === origin && d.permission === permission) {
                d.setting = setting;
                updated = true;
                break;
            }
        }
        if (!updated) {
            list.push({ origin, permission, setting });
        }
        sitePermsStore.Set(list);
    }

    function removeSitePermission(origin, permission) {
        const list = sitePermissionsList();
        const nextList = [];
        for (const d of list) {
            if (!(d.origin === origin && d.permission === permission)) {
                nextList.push(d);
            }
        }
        sitePermsStore.Set(nextList);
    }

    return {
        onSiteBack: () => {
            if (siteState.detailed) {
                siteDispatch({ type: "details", shown: false });
            }
        },
        render: (view, props) => {
            const data = (props != null && props.data != null && typeof props.data === "object") ? props.data : {};
            return getSite().render(siteEnv, view, typeof data.url === "string" ? data.url : "");
        },
        toggle: (tab) => {
            const url = pageUrl(tab);
            if (sitePage == null || sitePage.tab !== tab.Id || sitePage.url !== url) {
                siteState = INITIAL_SITE_STATE;
            }
            sitePage = { tab: tab.Id, url };
            if (!Popover.IsOpen("site")) {
                siteDispatch({ type: "opened" });
            } else {
                siteDispatch({ type: "closed" });
            }
            Popover.Toggle({ id: "site", anchorKey: "browser-site-anchor", side: "bottom", align: "start", gap: 8, data: { url, tab: tab.Id } });
        },
        updatePreferences,
        sitePermissionsList,
        setSitePermission,
        removeSitePermission,
    };
}

module.exports = { create };
