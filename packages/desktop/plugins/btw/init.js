// /btw opens a durable side thread when enabled, otherwise a one-shot question.

const plugin = require("@opencode/plugin");

let _controller = null;

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Servers = ctx.GetService("Servers");
    const Tabs = ctx.GetService("Tabs");
    const Server = ctx.GetService("Server");
    const Layout = ctx.GetService("Layout");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    const Store = ctx.GetService("Store");
    const chats = Store.SessionValue("chats", { chats: [] });
    const titles = Store.SessionValue("titles", {});
    const handoffTip = Store.Value("handoffTip", true);
    // Window-half redraw signal: bumps only this plugin half's epoch without invalidating unrelated plugins.
    const changed = ctx.CreateSignal();
    const Models = ctx.GetService("Models");
    const Theme = ctx.GetService("Theme");

    let controller = null;
    function getController() {
        if (controller === null) {
            if (_controller === null) {
                _controller = require("./controller.js");
            }
            controller = _controller.create({
                I18n,
                Sessions,
                Servers,
                Tabs,
                Server,
                Layout,
                System,
                Toast,
                Models,
                Theme,
                chats,
                titles,
                handoffTip,
                changed,
            });
        }
        return controller;
    }

    ctx.AddCommand({
        id: "ask",
        title: I18n.T("command.title"),
        description: I18n.T("thread.description"),
        group: I18n.T("category.session"),
        section: "session",
        slash: { name: "btw", aliases: ["side"], arguments: true },
        hidden: true,
        // Offered only while a session is open in a desktop-width window.
        requiresSession: true,
        enabled: () => !Layout.Narrow(),
        run: (input) => getController().run(input),
    });

    // One tab per question, titled by it.
    ctx.AddPanel({
        id: "main",
        title: I18n.T("tab.title"),
        icon: "comment",
        transient: true,
        list: (session, open) => (open.length === 0 ? [] : getController().list(session, open)),
        render: (view, props) => getController().render(view, props),
        label: (view, props) => getController().label(view, props),
        onFocus: (props) => getController().onFocus(props),
        onClose: (props) => {
            if (props.instance) {
                getController().onClose(props);
            }
        },
    });
});
