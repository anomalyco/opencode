// Desktop's built-in Pairing plugin (`packages/gui-plugins/src/pairing`), the window half
// (`renderer.tsx`, `page.tsx`): Settings > Pairing (Pair a device, Remote access, Keep screen
// active, and Devices when the `devices` flag is enabled) and the Pair device command.
// Remote access and the display setting go through the app half (`app.js`) and its `pairing`
// contract; pairing codes and device management talk to the local server itself.

const plugin = require("@opencode/plugin");

let _controller = null;
function getControllerModule() {
    return _controller || (_controller = require("./controller.js"));
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Dialog = ctx.GetService("Dialog");
    const Layout = ctx.GetService("Layout");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const System = ctx.GetService("System");
    const Store = ctx.GetService("Store");
    const Qr = ctx.GetService("Qr");
    const Contracts = ctx.GetService("Contracts");
    const live = Contracts.Use("pairing");
    const rev = ctx.CreateSignal();
    // Persists the custom HTTPS pairing address across sessions (`index.ts:8-9`, `opencode#67733`).
    const addressStore = Store.Value("address", { url: null });
    // Allocated in fixed setup order so editor handles stay stable across hot reloads.
    const addressEditor = ctx.CreateEditor("");
    let controller = null;

    function getController() {
        if (controller === null) {
            controller = getControllerModule().create({
                I18n,
                Dialog,
                Layout,
                Server,
                Servers,
                System,
                Qr,
                live,
                rev,
                addressStore,
                addressEditor,
            });
        }
        return controller;
    }

    addressEditor.Changed.Connect(() => {
        if (controller !== null) {
            controller.onEditorChanged();
        }
        rev.Fire();
    });

    live.Changed.Connect(() => {
        if (controller !== null) {
            controller.onLiveChanged();
        }
        rev.Fire();
    });

    function version() {
        return `${live.Generation()}|${rev.Version()}|${addressEditor.Version()}`;
    }

    ctx.AddSettingsPage({
        id: "pairing",
        icon: "pair",
        title: I18n.T("title"),
        description: I18n.T("description"),
        entries: [
            { id: "pairing", title: I18n.T("title"), keywords: "pair device qr phone remote code" },
            {
                id: "settings-remote-access",
                title: I18n.T("remote.title"),
                description: I18n.T("remote.description"),
                keywords: "internet tunnel opentunnel",
            },
            {
                id: "settings-keep-screen-active",
                title: I18n.T("screenActive.title"),
                description: I18n.T("screenActive.description"),
                keywords: "display sleep awake local",
            },
            {
                id: "settings-devices",
                title: I18n.T("devices.title"),
                description: I18n.T("devices.description"),
                keywords: "devices workers clients paired remove",
            },
        ],
        render: (v) => v.Memo("page", version(), () => getController().renderPage(v)),
    });

    ctx.AddDialog({
        id: "pair",
        title: I18n.T("pair.title"),
        size: "normal",
        render: (v) => v.Memo("dialog", version(), () => (controller !== null ? controller.renderDialog(v) : null)),
        onDismiss: () => {
            getController().onDismiss();
        },
    });

    ctx.AddCommand({
        id: "open",
        title: I18n.T("command.title"),
        group: I18n.T("command.category.server"),
        slash: { name: "pair" },
        run: () => {
            if (controller !== null) {
                controller.closeIfOpen();
            }
            Layout.OpenSettings("pairing");
        },
    });

    ctx.Disposing.Connect(() => {
        if (controller !== null) {
            controller.dispose();
        }
    });
});
