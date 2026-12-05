// Built-in Performance monitor plugin (`plugins/perf/`):
// - Hidden from every launcher, + menu, New Tab option stack, mobile drawer, and Recently closed.
// - Exactly ONE command (`perf.toggle`, `Toggle Performance`, `mod+shift+f3`) and ONE panel (`perf:main`).
// - Remembers the last docked pane (`bottom` vs `side`, defaulting to `bottom`) across toggle cycles
//   without letting another window that never rendered the panel overwrite the saved preference.
// - Never starts telemetry from `onFocus` or outside display: host gates strictly on real visibility.

const plugin = require("@opencode/plugin");
const charts = require("./charts");
const view = require("./view");

function normalizePane(pane) {
    if (pane === "side" || pane === "split") return "side";
    return "bottom";
}

module.exports = plugin.defineWindow((ctx) => {
    const Diagnostics = ctx.GetService("Diagnostics");
    const Images = ctx.GetService("Images");
    const Layout = ctx.GetService("Layout");
    const Store = ctx.GetService("Store");
    const System = ctx.GetService("System");
    const Theme = ctx.GetService("Theme");
    const Toast = ctx.GetService("Toast");

    const lastPaneStore = Store.Value("lastPane", "bottom");
    const compactStore = Store.Value("compact", true);
    const stageMode = Store.Memory("stageMode", "avg");
    const cache = charts.createCache(Images);

    // Stay `null` until this window actually renders the panel so another window never clobbers
    // a saved `"side"` dock or compact preference when closing or toggling.
    let lastSeenPane = null;
    let lastSeenCompact = null;
    let sawCompactActive = false;

    function persistPrefsIfChanged() {
        if (lastSeenPane !== null) {
            const storedPane = normalizePane(lastPaneStore.Get());
            if (lastSeenPane !== storedPane) {
                lastPaneStore.Set(lastSeenPane);
            }
        }
        // Only persist observed `compact = false` when this window actually promoted out of compact
        // (e.g. via divider drag), never from an ineligible Split / multi-tab Side render.
        if (lastSeenCompact === true) {
            if (compactStore.Get() !== true) compactStore.Set(true);
        } else if (lastSeenCompact === false && sawCompactActive && lastSeenPane === "bottom") {
            if (compactStore.Get() !== false) compactStore.Set(false);
        }
    }

    const env = {
        Diagnostics,
        Images,
        Layout,
        System,
        Theme,
        Toast,
        stageMode,
        cache,
        notePane(pane, compact) {
            if (pane === "bottom" || pane === "side" || pane === "split") {
                lastSeenPane = normalizePane(pane);
            }
            if (typeof compact === "boolean") {
                if (compact) sawCompactActive = true;
                lastSeenCompact = compact;
            }
        },
        setCompact(compact) {
            const next = !!compact;
            if (!next) {
                compactStore.Set(false);
                sawCompactActive = false;
                lastSeenCompact = false;
            } else if (lastSeenPane === "bottom") {
                compactStore.Set(true);
            }
            if (typeof Layout.SetPanelCompact === "function") {
                Layout.SetPanelCompact("main", next);
            }
        },
    };

    ctx.AddPanel({
        id: "main",
        title: "Performance",
        description: "Live frame timing, stage breakdown, cache hit rates, and process memory",
        icon: "activity",
        pane: "bottom",
        launcher: false,
        closedTab: () => null,
        render: (v, props) => view.renderPane(env, v, props),
        onClose: () => {
            persistPrefsIfChanged();
            lastSeenPane = null;
            lastSeenCompact = null;
            sawCompactActive = false;
            cache.releaseAll();
        },
    });

    ctx.AddCommand({
        id: "toggle",
        title: "Toggle Performance",
        description: "Show or hide the live Performance monitor pane",
        keywords: "perf performance telemetry frame p99 memory fps cache",
        section: "general",
        bind: "mod+shift+f3",
        requiresSession: true,
        run: () => {
            persistPrefsIfChanged();
            const wasClosed = Layout.PanelState("main") === "closed";
            const target = normalizePane(lastPaneStore.Get());
            Layout.TogglePanel("main", { pane: target });
            if (wasClosed && compactStore.Get() !== false && typeof Layout.SetPanelCompact === "function") {
                Layout.SetPanelCompact("main", true);
            }
        },
    });

    ctx.Disposing.Connect(() => {
        persistPrefsIfChanged();
        cache.releaseAll();
    });
});