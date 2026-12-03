// Saved browser tab metadata for immediate side-strip restore and loading hold matching upstream
// `UP-100` (`#65067`, `packages/gui-plugins/src/browser/saved-tabs.ts`).

const savedTabs = {};

const MAX_SESSIONS = 50;
const MAX_SAVED_ICON = 6000;

function site(url) {
    const match = /^([A-Za-z][A-Za-z0-9+.-]*:\/\/)([^/?#]+)/.exec(url);
    if (match) {
        const lower = match[1].toLowerCase();
        if (lower === "http://" || lower === "https://") {
            return `${lower}${match[2].toLowerCase()}`;
        }
    }
    return url;
}

savedTabs.normalize = function (raw) {
    if (typeof raw !== "object" || raw === null || !Array.isArray(raw.sessions)) {
        return { sessions: [] };
    }
    return raw;
};

savedTabs.find = function (saved, session, id) {
    for (const entry of saved.sessions) {
        if (entry.session === session) {
            for (const tab of entry.tabs) {
                if (tab.id === id) {
                    return tab;
                }
            }
            return null;
        }
    }
    return null;
};

// Title drawn on the tab strip: the live page's title, else the saved title while on the saved URL
// or still loading (redirecting from the saved URL).
savedTabs.tabTitle = function (url, title, loading, saved) {
    if (title != null && title !== "" && title !== "New tab") {
        return title;
    }
    if (saved != null && saved.title != null && saved.title !== "" && (saved.url === url || loading === true)) {
        return saved.title;
    }
    return null;
};

// Icon drawn on the tab strip: the live page's `data:image/` icon, else the saved icon while on
// the same site/origin.
savedTabs.tabIcon = function (url, icon, saved) {
    if (typeof icon === "string" && icon.startsWith("data:image/")) {
        return icon;
    }
    if (saved != null && typeof saved.icon === "string" && saved.icon.startsWith("data:image/") && site(saved.url) === site(url)) {
        return saved.icon;
    }
    return null;
};

function sameTabs(a, b) {
    if (a.length !== b.length) {
        return false;
    }
    for (let i = 0; i < a.length; i++) {
        const x = a[i];
        const y = b[i];
        if (
            x.id !== y.id ||
            x.url !== y.url ||
            (x.title ?? null) !== (y.title ?? null) ||
            (x.icon ?? null) !== (y.icon ?? null)
        ) {
            return false;
        }
    }
    return true;
}

// Replaces `session`'s saved tabs with `tabs`, keeping existing saved titles/icons while loading.
// Returns `null` when unchanged so callers avoid redundant persistence writes.
savedTabs.save = function (saved, session, tabs) {
    let earlier = [];
    for (const entry of saved.sessions) {
        if (entry.session === session) {
            earlier = entry.tabs;
            break;
        }
    }
    const nextList = [];
    for (const tab of tabs) {
        const lower = tab.url.toLowerCase();
        // Only persist regular HTTP(S) web tabs; never previews, artifacts, or local `file://`.
        if (/^https?:\/\//.test(lower)) {
            let before = null;
            for (const item of earlier) {
                if (item.id === tab.id) {
                    before = item;
                    break;
                }
            }
            const entry = { id: tab.id, url: tab.url };
            const t = savedTabs.tabTitle(tab.url, tab.title, tab.loading, before);
            const ic = savedTabs.tabIcon(tab.url, null, before);
            if (t) {
                entry.title = t;
            }
            if (ic) {
                entry.icon = ic;
            }
            nextList.push(entry);
        }
    }
    if (sameTabs(earlier, nextList)) {
        return null;
    }
    const out = [];
    if (nextList.length > 0) {
        out.push({ session, tabs: nextList });
    }
    for (const entry of saved.sessions) {
        if (entry.session !== session && out.length < MAX_SESSIONS) {
            const copyTabs = [];
            for (const tab of entry.tabs) {
                copyTabs.push({ ...tab });
            }
            out.push({ session: entry.session, tabs: copyTabs });
        }
    }
    return { sessions: out };
};

// Records a bounded `data:image/` favicon on an already-saved tab. Returns `null` when unchanged.
savedTabs.saveIcon = function (saved, session, id, icon) {
    if (!icon.startsWith("data:image/") || icon.length > MAX_SAVED_ICON) {
        return null;
    }
    const current = savedTabs.find(saved, session, id);
    if (current == null || current.icon === icon) {
        return null;
    }
    const out = [];
    for (const entry of saved.sessions) {
        const copyTabs = [];
        for (const tab of entry.tabs) {
            const copy = { ...tab };
            if (entry.session === session && tab.id === id) {
                copy.icon = icon;
            }
            copyTabs.push(copy);
        }
        out.push({ session: entry.session, tabs: copyTabs });
    }
    return { sessions: out };
};

module.exports = savedTabs;
