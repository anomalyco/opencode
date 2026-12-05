// Built-in global Performance monitor plugin (`plugins/perf/`):
// - Renders into global window slots (`window.bottom` and `window.right`), available across Home,
//   Draft, Automations, inline Settings, popped-out Settings windows, and every Session.
// - ALWAYS starts closed in every window and on every launch (`visible = false`); wakes strictly
//   when the user invokes `perf.toggle` (`Ctrl/Cmd+Shift+F3`) or in deterministic `--snap` scenes.
// - Plain per-window JS closure state (NOT `Store.Memory`, which is shared across windows!) keeps
//   multi-window visibility, edge, compact, and Avg/Spike toggles completely isolated.
// - Inactive edge slot returns `null` immediately BEFORE calling `Diagnostics.Perf()` or touching
//   the SVG handle cache. Releases handles on hide/dispose (never during an edge flip).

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

    // Per-window isolated UI state (plain closure variables, never shared `Store.Memory`).
    let visible = false;
    let stageMode = "avg";
    let edge = "bottom";
    let compact = true;
    let seedApplied = false;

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
        visible = false;
        cache.releaseAll();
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
            stageMode = next === "spike" ? "spike" : "avg";
        },
        setEdge(next) {
            const target = next === "right" ? "right" : "bottom";
            if (edge !== target) {
                edge = target;
                edgeStore.Set(target);
            }
        },
        setCompact(next) {
            const flag = !!next;
            if (compact !== flag) {
                compact = flag;
                compactStore.Set(flag);
            }
        },
        hide,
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

    ctx.AddSlot({
        id: "bottom",
        at: "window.bottom",
        order: 90,
        render: (v, props) => renderEdge("bottom", v, props),
    });

    ctx.AddSlot({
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
            }
        },
    });

    ctx.Disposing.Connect(() => {
        cache.releaseAll();
    });
});
