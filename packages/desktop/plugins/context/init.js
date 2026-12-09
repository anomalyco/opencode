// Built-in Context plugin: session header context ring (`session.header` slot, order 10)
// and the unified Context tab (compact proportional Map + temporal strip + granular Ledger).

const plugin = require("@opencode/plugin");
const indicator = require("./indicator");
const tab = require("./tab");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    // Plugin-scoped redraw signal: avoids Contribution.Refresh()'s global plugin_host::EPOCH bump,
    // which otherwise invalidates every unrelated plugin surface and shell region on each hover.
    const changed = ctx.CreateSignal();
    const state = tab.newState();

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
        state,
        refresh: () => {
            changed.Fire();
        },
    };

    ctx.BindHotState(
        () => ({ selectedCat: state.selectedCat, timeMode: state.timeMode }),
        (saved) => {
            if (saved && typeof saved === "object") {
                if (typeof saved.selectedCat === "string") state.selectedCat = saved.selectedCat;
                if (saved.timeMode === "added" || saved.timeMode === "total" || saved.timeMode === "cache") state.timeMode = saved.timeMode;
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
        render: (view) => tab.rawDialog(env, view),
        onDismiss: () => {
            tab.closeRawModal(env);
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
        render: (view, props) => tab.panel(env, view, props),
        label: (view, props) => indicator.label(env, view, props),
    });
});