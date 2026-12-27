// Desktop's built-in BTW plugin (`packages/gui-plugins/src/btw`): `/btw <question>` asks the
// session's model a one-shot side question (`POST /api/session/:id/generate`), without adding
// to the conversation, and shows it in a tab of its own: the question as a prompt, Working while
// it runs, then the answer as a reply, or why it failed with Retry. Each tab's chat is kept in
// the session's store until the tab closes.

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
    const Store = ctx.GetService("Store");
    const chats = Store.SessionValue("chats", { chats: [] });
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
                createEditor: () => ctx.CreateEditor(""),
                Composer: ctx.GetService("Composer"),
                Popover: ctx.GetService("Popover"),
                Models,
                Theme,
                chats,
                changed,
            });
        }
        return controller;
    }

    ctx.AddCommand({
        id: "ask",
        title: I18n.T("command.title"),
        description: I18n.T("command.description"),
        group: I18n.T("category.session"),
        section: "session",
        slash: { name: "btw", arguments: true },
        hidden: true,
        // Offered only while a session is open in a desktop-width window.
        requiresSession: true,
        enabled: () => !Layout.Narrow(),
        run: (input) => getController().run(input),
    });

    ctx.AddPopover({
        id: "models",
        title: I18n.T("ui.promptInput.chooseModel"),
        render: (view, props) => getController().models(view, props.data),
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
        onClose: (props) => {
            if (props.instance) {
                getController().onClose(props);
            }
        },
    });
});
