// The Updater plugin's app half (Desktop's `main.ts`): once per process. The host's updater
// checks, downloads and verifies on its own schedule; this half adds Check for Updates… to the
// app menu, after About, disabled when no updater runs (`main.ts:123`). On beta builds, a click
// asks the focused window to check with in-app toasts (windows follow the `updater` contract,
// whose `checks` grows with each click); on non-beta builds, the host intercepts `updater.check`
// and shows the native OS dialog (`main.ts:69-128`).

const plugin = require("@opencode/plugin");

module.exports = plugin.defineApp((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Contracts = ctx.GetService("Contracts");
    const Updater = ctx.GetService("Updater");
    let checks = 0;

    function publish() {
        Contracts.Provide("updater", { checks });
    }

    publish();

    function isEnabled(state) {
        return state != null && state.phase !== "disabled";
    }

    let currentEnabled = isEnabled(Updater.State());

    function register(enabled) {
        ctx.AddMenubarItem({
            menu: "app",
            id: "check",
            label: I18n.T("menu.check"),
            enabled,
            run() {
                checks += 1;
                publish();
            },
        });
    }

    register(currentEnabled);

    Updater.StateChanged.Connect((state) => {
        const next = isEnabled(state);
        if (next !== currentEnabled) {
            currentEnabled = next;
            register(next);
        }
    });
});
