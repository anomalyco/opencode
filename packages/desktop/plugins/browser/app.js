// The browser's app half: once per process, whatever the number of windows. It keeps the pages
// the browser showed (Desktop's `Store.global(History)`: one list for every session and server,
// kept on this device) and is its only writer, so windows that record at once don't overwrite
// each other. Windows read the list from the store and change it through the `browser.history`
// contract.

const plugin = require("@opencode/plugin");
const history = require("./history");

module.exports = plugin.defineApp((ctx) => {
    const Store = ctx.GetService("Store");
    const Contracts = ctx.GetService("Contracts");
    const stored = Store.Value("history", { visits: [] });

    function visits() {
        const value = stored.Get();
        return typeof value === "object" && value !== null && Array.isArray(value.visits) ? value.visits : [];
    }

    Contracts.Provide("browser.history", {
        // A page a window showed, once loaded: first in the list, replacing an earlier visit of
        // its address.
        remember(url, title, icon) {
            if (history.recordable(url)) {
                stored.Set({ visits: history.remember(visits(), { url, title, icon }) });
            }
        },
        forget(url) {
            stored.Set({ visits: history.forget(visits(), url) });
        },
        clear() {
            stored.Set({ visits: [] });
        },
    });
});
