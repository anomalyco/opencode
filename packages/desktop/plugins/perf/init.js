// Built-in global Performance monitor plugin (`plugins/perf/`):
// - Renders into global window slots (`window.bottom` and `window.right`), available across Home,
//   Draft, Automations, inline Settings, popped-out Settings windows, and every Session.
// - ALWAYS starts closed in every window and on every launch (`visible = false`); wakes strictly
//   when the user invokes `perf.toggle` (`Ctrl/Cmd+Shift+F3`) or in deterministic `--snap` scenes.
// - Plain per-window JS closure state (NOT `Store.Memory`, which is shared across windows!) keeps
//   multi-window visibility, edge, compact, and Avg/Spike toggles completely isolated.
// - Inactive edge slot returns `null` immediately BEFORE calling `Diagnostics.Perf()` or touching
//   the RGBA surface cache. Releases handles on hide/dispose (never during an edge flip).
// - Explicit redraws (`LIVE`): fires `changed` on every closure state mutation (`visible`,
//   `stageMode`, `edge`, `compact`). Snapshot/control refreshes flow through `Dep::Perf`.

const plugin = require("@opencode/plugin");
const charts = require("./charts");
const view = require("./view");

function normalizeEdge(raw) {
    if (raw === "right" || raw === "side" || raw === "split") return "right";
    if (raw === "bottom") return "bottom";
    return null;
}

module.exports = plugin.defineWindow((ctx) => {
    const Diagnostics = ctx.GetService("Diagnostics");
    const I18n = ctx.GetService("I18n");
    const Images = ctx.GetService("Images");
    const Store = ctx.GetService("Store");
    const System = ctx.GetService("System");
    const Theme = ctx.GetService("Theme");
    const Toast = ctx.GetService("Toast");

    const edgeStore = Store.Value("edge", "");
    const compactStore = Store.Value("compact", true);
    // Legacy preference from `dev-538/539` session panels: migrated one-way (`side|split -> right`).
    const lastPaneStore = Store.Value("lastPane", "bottom");
    const cache = charts.createCache(Images);
    // Fired on every per-window UI state mutation so explicit (`LIVE`) redraws stay exact.
    const changed = ctx.CreateSignal();

    // Per-window isolated UI state (plain closure variables, never shared `Store.Memory`).
    let visible = false;
    let stageMode = "avg";
    let edge = "bottom";
    let compact = true;
    let seedApplied = false;
    /** @type {"idle" | "saving"} */
    let exportState = "idle";
    let disposed = false;
    let bottomHandle = null;
    let rightHandle = null;

    function refresh() {
        const active = edge === "right" ? rightHandle : bottomHandle;
        if (active && typeof active.Refresh === "function") {
            active.Refresh();
        }
    }

    function resolveInitialEdge() {
        const saved = normalizeEdge(edgeStore.Get());
        if (saved !== null) return saved;
        const legacy = normalizeEdge(lastPaneStore.Get());
        if (legacy === "right") {
            edgeStore.Set("right");
            return "right";
        }
        return "bottom";
    }

    function applySeedIfAny() {
        if (seedApplied) return;
        seedApplied = true;
        const seed = Diagnostics.Get("perf.seed");
        if (!seed || typeof seed !== "object") return;
        edge = normalizeEdge(seed.edge) || "bottom";
        compact = seed.compact === true;
        stageMode = seed.stageMode === "spike" ? "spike" : "avg";
        visible = true;
    }

    function hide() {
        const wasVisible = visible;
        visible = false;
        cache.releaseAll();
        if (wasVisible) {
            changed.Fire();
        }
    }

    const env = {
        Diagnostics,
        I18n,
        Images,
        System,
        Theme,
        Toast,
        cache,
        getStageMode() {
            return stageMode;
        },
        setStageMode(next) {
            const target = next === "spike" ? "spike" : "avg";
            if (stageMode !== target) {
                stageMode = target;
                changed.Fire();
            }
        },
        setEdge(next) {
            const target = next === "right" ? "right" : "bottom";
            if (edge !== target) {
                edge = target;
                edgeStore.Set(target);
                changed.Fire();
            }
        },
        setCompact(next) {
            const flag = !!next;
            if (compact !== flag) {
                compact = flag;
                compactStore.Set(flag);
                changed.Fire();
            }
        },
        hide,
        refresh,
        canExport() {
            return typeof Diagnostics.PerfExportAsync === "function";
        },
        getExportState() {
            return exportState;
        },
        async exportTrace() {
            if (disposed || exportState === "saving") return;
            if (typeof Diagnostics.PerfExportAsync !== "function") return;
            exportState = "saving";
            if (visible) refresh();
            let saved = null;
            let err = null;
            try {
                saved = await Diagnostics.PerfExportAsync();
            } catch (e) {
                err = e && e.message ? String(e.message) : "Could not export trace";
            } finally {
                exportState = "idle";
                if (!disposed && visible) refresh();
            }
            if (disposed) return;
            const reason = err || (saved && saved.error ? String(saved.error) : null);
            const trimmed =
                !reason && saved && typeof saved.path === "string" ? saved.path.trim() : "";
            const file = trimmed.length > 0 ? trimmed.split(/[\\/]/).pop() || "" : "";
            if (!file) {
                const msg = reason || "Could not export trace";
                if (Toast && typeof Toast.Error === "function") {
                    Toast.Error("Export failed", msg);
                } else if (Toast && typeof Toast.Show === "function") {
                    Toast.Show({ title: "Export failed", description: msg, variant: "error" });
                }
                return;
            }
            if (Toast && typeof Toast.Info === "function") {
                Toast.Info(`Saved ${file}`);
            } else if (Toast && typeof Toast.Show === "function") {
                Toast.Show({ title: `Saved ${file}` });
            }
        },
    };

    function renderEdge(slotEdge, v, props) {
        applySeedIfAny();
        // Inactive edge (or hidden monitor) MUST return `null` before reading `Diagnostics.Perf()`
        // or touching `cache`, avoiding wasted snapshot decoding and preserving handles on flip.
        if (!visible || edge !== slotEdge) {
            return null;
        }
        return view.renderSlot(env, v, props, slotEdge, compact);
    }

    bottomHandle = ctx.AddSlot({
        id: "bottom",
        at: "window.bottom",
        order: 90,
        render: (v, props) => renderEdge("bottom", v, props),
    });

    rightHandle = ctx.AddSlot({
        id: "right",
        at: "window.right",
        order: 90,
        render: (v, props) => renderEdge("right", v, props),
    });

    ctx.AddCommand({
        id: "toggle",
        title: "Toggle Performance",
        description: "Show or hide the live Performance monitor",
        keywords: "perf performance telemetry frame p99 memory fps cache",
        section: "general",
        bind: "mod+shift+f3",
        requiresSession: false,
        run: () => {
            if (visible) {
                hide();
            } else {
                edge = resolveInitialEdge();
                compact = compactStore.Get() !== false;
                visible = true;
                changed.Fire();
            }
        },
    });

    ctx.Disposing.Connect(() => {
        disposed = true;
        cache.releaseAll();
    });
});
