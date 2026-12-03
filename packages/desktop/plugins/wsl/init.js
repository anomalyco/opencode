// Desktop's built-in WSL plugin (`packages/gui-plugins/src/wsl`), the window half
// (`renderer.tsx`): each WSL server's row in Settings › Servers, Add WSL server (`server.add`),
// Retry start (`server.row`) and the add dialog. The app half (`app.js`) runs the servers and
// answers through the `wsl` contract.

const plugin = require("@opencode/plugin");
const dialog = require("@self/dialog");
const view = require("@self/view");
const row = require("@self/row");
const model = require("@self/model");

function wslDistro(key) {
    if (typeof key !== "string") {
        return null;
    }
    const m = key.match(/^wsl:(.+)$/);
    return m ? m[1] : null;
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Toast = ctx.GetService("Toast");
    const Dialog = ctx.GetService("Dialog");
    const Menu = ctx.GetService("Menu");
    const App = ctx.GetService("App");
    const Contracts = ctx.GetService("Contracts");
    const wsl = Contracts.Use("wsl");
    const search = ctx.CreateEditor("");
    const rev = ctx.CreateSignal();

    // The app half's `wsl` contract while it answers.
    function api() {
        if (wsl.State() !== "active") {
            return null;
        }
        return wsl.Get();
    }

    const env = {
        I18n,
        Toast,
        Dialog,
        Menu,
        menuTrigger: true,
        api,
        search,
        changed: () => {
            rev.Fire();
        },
        version: () => `${wsl.Generation()}|${rev.Version()}`,
    };
    env.controller = dialog.controller(env);
    env.close = () => {
        env.controller.dispose();
        Dialog.Close();
    };

    // What a row can do follows the app half's state; a request only reports its failure.
    const pending = {};
    env.run = (kind, arg) => {
        const a = api();
        if (!a) {
            Toast.Error(I18n.T("common.requestFailed"), I18n.T("error.unavailable"));
            return;
        }
        pending[String(a.request(kind, arg))] = true;
    };

    function settleRows() {
        const a = api();
        if (!a) {
            return;
        }
        for (const id of Object.keys(pending)) {
            const result = a.results[id];
            if (result) {
                delete pending[id];
                if (result.error) {
                    Toast.Error(I18n.T("common.requestFailed"), result.error);
                }
            }
        }
    }

    let available = false;
    wsl.Changed.Connect(() => {
        const now = wsl.State() === "active";
        if (now !== available) {
            available = now;
            env.controller.availability(now);
        }
        settleRows();
        if (Dialog.IsOpen("add")) {
            env.controller.refresh();
        }
    });
    search.Changed.Connect(() => {
        env.controller.refresh();
    });

    ctx.AddServerSource({
        id: "wsl",
        title: I18n.T("server.label"),
        order: 1,
        row: (v, props) => row.render(env, v, props),
    });

    ctx.AddMenuItem({
        menu: "server.add",
        id: "add",
        title: I18n.T("server.add"),
        order: 2,
        run: () => {
            search.SetText("");
            env.controller.open();
            Dialog.Open("add");
        },
    });

    ctx.AddMenuItem({
        menu: "server.row",
        id: "retry",
        title: I18n.T("server.retryStart"),
        when: (key) => {
            const distro = wslDistro(key);
            const a = api();
            return distro !== null && model.row(a ? a.state : null, distro).retry;
        },
        run: (key) => {
            const distro = wslDistro(key);
            if (distro !== null) {
                env.run("startServer", `wsl:${distro}`);
            }
        },
    });

    ctx.AddDialog({
        id: "add",
        title: I18n.T("server.add"),
        render: (v) =>
            v.Memo("dialog", `${env.version()}|${search.Version()}`, () => view.dialog(env, v)),
        onDismiss: () => {
            env.controller.dispose();
        },
    });

    void App;
});
