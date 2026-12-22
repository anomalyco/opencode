// Desktop's built-in Debug plugin (`packages/gui-plugins/src/debug`): the debug bar across the
// window's foot (Toggle debug bar), Capture heap snapshots, and in local and Beta builds memory
// diagnostics and the motion tools: COMPONENTS the components lab, SPEED and SLOW the app's
// animation clock, KNOBS the tuning panel. Those builds also get CONSOLE, the plugin console with
// its command bar (Roblox Studio's Output).

const plugin = require("@opencode/plugin");

let _consolePanel = null;
function loadConsolePanel() {
    return _consolePanel || (_consolePanel = require("./console"));
}

let _actions = null;
function getActions() {
    return _actions || (_actions = require("./actions"));
}

let _bar = null;
function getBar() {
    return _bar || (_bar = require("./bar"));
}

// Lightweight boot-time initial states mirroring `./machine` so cold startup never parses
// `./machine` or `./actions` until heap capture or FOCUS is used.
const HEAP_IDLE = Object.freeze({ status: "idle", attempt: 0 });
const FOCUS_IDLE = Object.freeze({ status: "idle", attempt: 0, enabled: false });

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const App = ctx.GetService("App");
    const Store = ctx.GetService("Store");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const System = ctx.GetService("System");
    const Diagnostics = ctx.GetService("Diagnostics");
    const Toast = ctx.GetService("Toast");
    const Theme = ctx.GetService("Theme");
    const Layout = ctx.GetService("Layout");
    // Whether the bar, and the Knobs panel with it, are open; kept across launches.
    const bar = Store.Value("bar", { visible: false, motion: false });
    // Whether the bar's MEMLOG turned memory diagnostics on, kept across launches.
    const memory = Store.Value("memory", false);
    // Local and Beta builds run memory diagnostics and have the motion tools; local builds (the
    // dev server's) also the layout tools, DIR and FOCUS.
    const debugBuild = App.Channel === "local" || App.Channel === "beta";
    const devTools = App.Channel === "local";
    const runtime = { heap: HEAP_IDLE, focus: FOCUS_IDLE };
    const changed = ctx.CreateSignal();
    const state = { target: null };
    let editor = null;
    const consoleEnv = {
        Console: ctx.GetService("Console"),
        Diagnostics,
        Links: ctx.GetService("Links"),
        I18n,
        editor: null,
        state,
        own: ctx.id,
        refresh: () => changed.Fire(),
    };
    const actionsEnv = {
        I18n,
        Diagnostics,
        Toast,
        changed,
        state: runtime,
    };

    // Allocate the console's sole editor lazily on first open so index 0 stays stable across
    // hot reloads while sessions that never open the console pay no host TextEdit entry.
    function getConsolePanel() {
        const panel = loadConsolePanel();
        if (editor === null) {
            editor = ctx.CreateEditor();
            consoleEnv.editor = editor;
            editor.Submitted.Connect((text) => {
                panel.submit(consoleEnv, text);
            });
        }
        return panel;
    }

    if (debugBuild) {
        Diagnostics.Set("memoryLog", memory.Get());
    }

    function memoryLogActive(logState) {
        return logState === "on" || logState === "env";
    }

    // How the bar shows (`debugBarView`): running diagnostics pin it open, without its close
    // button, so they're never silently on.
    function barView() {
        const pinned = debugBuild && memoryLogActive(Diagnostics.Get("memoryLog"));
        const visible = pinned || bar.Get().visible;
        return [visible, visible && !pinned];
    }

    let barSlot = null;

    // The Knobs panel shows while the bar does.
    function show(visible) {
        const b = bar.Get();
        bar.Set({ visible, motion: b.motion });
        if (debugBuild && b.motion) {
            Diagnostics.Set("knobs", visible);
        }
        syncBarSlot();
    }

    if (debugBuild && barView()[0] && bar.Get().motion) {
        Diagnostics.Set("knobs", true);
    }

    function runHeap(event) {
        getActions().runHeap(actionsEnv, event);
    }

    function runFocus(event) {
        getActions().runFocus(actionsEnv, event);
    }

    const barEnv = {
        I18n,
        Sessions,
        Server,
        System,
        Diagnostics,
        Toast,
        Theme,
        Layout,
        bar,
        memory,
        debugBuild,
        devTools,
        memoryLogActive,
        show,
        isFocused: () =>
            runtime.focus === FOCUS_IDLE || runtime.focus.status === "disposed"
                ? false
                : getActions().focusActive(runtime.focus),
        runFocus,
    };

    ctx.Disposing.Connect(() => {
        if (runtime.focus === FOCUS_IDLE || runtime.focus.status === "disposed") {
            runtime.focus = { status: "disposed" };
            return;
        }
        runFocus({ type: "disposed" });
    });

    ctx.AddCommand({
        id: "toggle",
        title: I18n.T("command.toggle"),
        group: I18n.T("category.view"),
        keywords: "dev bar developer tools diagnostics",
        // Running diagnostics keep the bar open.
        enabled: () => {
            const [visible, closable] = barView();
            return closable || !visible;
        },
        run: () => {
            show(!bar.Get().visible);
            return null;
        },
    });

    ctx.AddCommand({
        id: "heap",
        title: I18n.T("command.heap"),
        description: I18n.T("command.heap.description"),
        group: I18n.T("category.settings"),
        // One capture at a time.
        enabled: () => runtime.heap.status === "idle",
        run: () => {
            runHeap({ type: "requested" });
            return null;
        },
    });

    // The plugin console, as a side tab: local and Beta builds open it from the bar's CONSOLE.
    ctx.AddPanel({
        id: "console",
        title: I18n.T("console.title"),
        icon: "console",
        launcher: false,
        transient: true,
        render: (v, props) => getConsolePanel().render(consoleEnv, v, props),
    });

    // The bar (`bar.tsx`, inline): across the window's foot in the mono face, the close button,
    // the latest turn's TIME and TPS, MEMLOG in debug builds, and at the far end the motion tools.
    // Register only while visible so a hidden debug bar leaves `window.bottom` unmounted.
    function syncBarSlot() {
        if (barView()[0]) {
            if (barSlot === null) {
                barSlot = ctx.AddSlot({
                    id: "bar",
                    at: "window.bottom",
                    render: (v, props) => {
                        const [visible, closable] = barView();
                        // `hidden md:block`: the bar shows from 768 points up.
                        if (!visible || Layout.Narrow()) {
                            return null;
                        }
                        return getBar().render(barEnv, v, props, closable);
                    },
                });
            }
            return;
        }
        if (barSlot !== null) {
            barSlot.Withdraw();
            barSlot = null;
        }
    }

    syncBarSlot();
    bar.Changed.Connect(() => {
        syncBarSlot();
    });
    if (debugBuild) {
        memory.Changed.Connect(() => {
            syncBarSlot();
        });
    }
});
