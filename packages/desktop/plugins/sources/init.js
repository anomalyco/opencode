// Desktop's built-in Sources plugin (`packages/gui-plugins/src/sources`): the Sources
// experiment's side panel, one transient tab per turn, keyed by the user message that opened it.
// The timeline's "N sources" chip opens it with a link only this plugin takes
// (`opencode-sources:<message id>`). Turning the experiment off stops listing the tabs, which
// closes them.

const plugin = require("@opencode/plugin");

let _panel = null;
function getPanel() {
    return _panel || (_panel = require("./panel"));
}

// The links the timeline's chip opens: the turn's user message id after it.
const LINK = "opencode-sources:";

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Diagnostics = ctx.GetService("Diagnostics");
    const Layout = ctx.GetService("Layout");
    // Window-half redraw signal: bumps only this plugin half's epoch without invalidating unrelated plugins.
    const changed = ctx.CreateSignal();
    const env = {
        Sessions: ctx.GetService("Sessions"),
        Server: ctx.GetService("Server"),
        Links: ctx.GetService("Links"),
        I18n,
        Theme: ctx.GetService("Theme"),
        Images: ctx.GetService("Images"),
        Diagnostics,
        state: { expand: {}, expandOrder: [], parsed: {}, parsedOrder: [], sessionOrder: [] },
        refresh() {
            changed.Fire();
        },
    };

    function enabled() {
        return Diagnostics.Get("sources.enabled") === "on";
    }

    ctx.AddLinkHandler({
        id: "turn",
        match(link) {
            return enabled() && link.href.startsWith(LINK);
        },
        open(link) {
            Layout.OpenPanel("turn", { instance: link.href.slice(LINK.length) });
        },
    });

    // One tab per turn while the experiment is on, titled "Sources · N" (`tab.count`).
    ctx.AddPanel({
        id: "turn",
        title: I18n.T("title"),
        icon: "globe",
        transient: true,
        list(_session, open) {
            if (!enabled()) {
                return [];
            }
            const tabs = [];
            for (const id of open) {
                tabs.push({ instance: id, title: I18n.T("title") });
            }
            return tabs;
        },
        render(view, props) {
            if (!enabled()) {
                return null;
            }
            return getPanel().render(env, view, props);
        },
        label(view, props) {
            return getPanel().label(env, view, props);
        },
    });
});
