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
    const stageMode = Store.Memory("stageMode", "avg");
    const cache = charts.createCache(Images);

    // Stay `null` until this window actually renders the panel so another window never clobbers
    // a saved `"side"` dock preference when closing or toggling.
    let lastSeenPane = null;

    function persistPaneIfChanged() {
        if (lastSeenPane === null) return;
        const stored = normalizePane(lastPaneStore.Get());
        if (lastSeenPane !== stored) {
            lastPaneStore.Set(lastSeenPane);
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
        notePane(pane) {
            if (pane === "bottom" || pane === "side" || pane === "split") {
                lastSeenPane = normalizePane(pane);
            }
        },
        setCompact(compact) {
            if (typeof Layout.SetPanelCompact === "function") {
                Layout.SetPanelCompact("main", !!compact);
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
            persistPaneIfChanged();
            lastSeenPane = null;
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
            persistPaneIfChanged();
            const target = normalizePane(lastPaneStore.Get());
            Layout.TogglePanel("main", { pane: target });
        },
    });

    ctx.Disposing.Connect(() => {
        persistPaneIfChanged();
        cache.releaseAll();
    });
});