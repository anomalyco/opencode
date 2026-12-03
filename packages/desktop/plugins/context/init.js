// Desktop's built-in Context plugin (`packages/gui-plugins/src/context`): the session header's
// context ring (its `session.header` slot, order 10) with the session's tokens and spend, which
// opens the Context tab; and that tab, with the session's token and cost figures, its system
// prompt and its raw messages, which it exports.

const plugin = require("@opencode/plugin");
const indicator = require("@self/indicator");
const tab = require("@self/tab");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    let handle = null;
    const state = {
        open: {},
        toggles: 0,
        export: { kind: "idle" },
        session: null,
        parsed: {},
        pages: {},
    };
    const env = {
        Sessions: ctx.GetService("Sessions"),
        Models: ctx.GetService("Models"),
        Server: ctx.GetService("Server"),
        I18n,
        Theme: ctx.GetService("Theme"),
        Toast: ctx.GetService("Toast"),
        Workspace: ctx.GetService("Workspace"),
        Layout: ctx.GetService("Layout"),
        Popover: ctx.GetService("Popover"),
        state,
        refresh: () => {
            if (handle) handle.Refresh();
        },
    };

    // The raw messages shown open survive a reload.
    ctx.BindHotState(
        () => state.open,
        (saved) => {
            if (saved && typeof saved === "object") {
                state.open = saved;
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

    // Opened from its header button, so it has no New tab card (Desktop gives it no menu item).
    handle = ctx.AddPanel({
        id: "main",
        title: I18n.T("tab.title"),
        description: I18n.T("mobile.title"),
        icon: "status",
        launcher: false,
        first: true,
        fallback: true,
        // A narrow window offers it as More > Usage.
        mobile: { title: I18n.T("mobile.title"), order: 40, kind: "menu", icon: "status" },
        render: (view, props) => tab.panel(env, view, props),
        label: (view, props) => indicator.label(env, view, props),
    });
});
