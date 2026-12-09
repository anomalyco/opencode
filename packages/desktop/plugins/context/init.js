// Built-in Context plugin: session header context ring (`session.header` slot, order 10)
// and the unified Context tab (compact proportional Map + temporal strip + granular Ledger).

const plugin = require("@opencode/plugin");
const indicator = require("./indicator");

let _tab = null;
function loadTab() {
    return _tab || (_tab = require("./tab.js"));
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    // Plugin-scoped redraw signal: avoids Contribution.Refresh()'s global plugin_host::EPOCH bump,
    // which otherwise invalidates every unrelated plugin surface and shell region on each hover.
    const changed = ctx.CreateSignal();
    let pendingHot = null;

    const env = {
        Sessions: ctx.GetService("Sessions"),
        Models: ctx.GetService("Models"),
        Server: ctx.GetService("Server"),
        Images: ctx.GetService("Images"),
        I18n,
        Theme: ctx.GetService("Theme"),
        Toast: ctx.GetService("Toast"),
        Workspace: ctx.GetService("Workspace"),
        Layout: ctx.GetService("Layout"),
        Popover: ctx.GetService("Popover"),
        Dialog: ctx.GetService("Dialog"),
        System: ctx.GetService("System"),
        // ⌘⇧K › Composer chrome › Ring and cost (`Diagnostics.Get("chrome.usage")`).
        Diagnostics: ctx.GetService("Diagnostics"),
        state: null,
        refresh: () => {
            changed.Fire();
        },
    };

    function applyHot(target, saved) {
        if (typeof saved.selectedCat === "string") target.selectedCat = saved.selectedCat;
        if (saved.timeMode === "added" || saved.timeMode === "total" || saved.timeMode === "cache") {
            target.timeMode = saved.timeMode;
        }
    }

    function ensureTab() {
        const mod = loadTab();
        if (env.state === null) {
            env.state = mod.newState();
            if (pendingHot !== null) {
                applyHot(env.state, pendingHot);
                pendingHot = null;
            }
        }
        return mod;
    }

    ctx.BindHotState(
        () => {
            if (env.state !== null) {
                return { selectedCat: env.state.selectedCat, timeMode: env.state.timeMode };
            }
            return {
                selectedCat: pendingHot && typeof pendingHot.selectedCat === "string" ? pendingHot.selectedCat : null,
                timeMode:
                    pendingHot &&
                    (pendingHot.timeMode === "added" || pendingHot.timeMode === "total" || pendingHot.timeMode === "cache")
                        ? pendingHot.timeMode
                        : "added",
            };
        },
        (saved) => {
            if (saved && typeof saved === "object") {
                if (env.state !== null) {
                    applyHot(env.state, saved);
                } else {
                    pendingHot = saved;
                }
            }
        }
    );

    ctx.AddSlot({
        id: "usage",
        at: "session.header",
        order: 10,
        render: (view, props) => indicator.header(env, view, props),
    });

    ctx.AddPopover({
        id: "usage",
        title: I18n.T("usage.view"),
        render: (view, props) => indicator.menu(env, view, props),
    });

    ctx.AddDialog({
        id: "raw",
        title: "Raw context",
        size: "x-large",
        render: (view) => ensureTab().rawDialog(env, view),
        onDismiss: () => {
            if (_tab !== null && env.state !== null) {
                _tab.closeRawModal(env);
            }
        },
    });

    ctx.AddPanel({
        id: "main",
        title: I18n.T("tab.title"),
        description: I18n.T("mobile.title"),
        icon: "status",
        launcher: false,
        first: true,
        fallback: true,
        mobile: { title: I18n.T("mobile.title"), order: 40, kind: "menu", icon: "status" },
        render: (view, props) => ensureTab().panel(env, view, props),
        label: (view, props) => indicator.label(env, view, props),
    });
});