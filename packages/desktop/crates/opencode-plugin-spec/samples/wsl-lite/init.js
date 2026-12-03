// The window half: one per window. It adds the Add WSL server dialog and a settings section, and
// reaches the app half through its contract.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

/**
 * @typedef {{ refresh: () => void, start: (name: string) => void }} WslApi
 */

module.exports = plugin.defineWindow((ctx) => {
    const Dialog = ctx.GetService("Dialog");
    const Contracts = ctx.GetService("Contracts");
    const Store = ctx.GetService("Store");
    const Servers = ctx.GetService("Servers");
    const App = ctx.GetService("App");

    const wsl = Contracts.Use("wsl-lite");
    const autoStart = Store.Value("auto-start", false);
    const distro = ctx.CreateEditor("");

    /** @returns {WslApi | undefined} */
    function api() {
        if (wsl.State() !== "active") return undefined;
        return /** @type {WslApi} */ (wsl.Get());
    }

    function add() {
        const name = distro.Text();
        const target = api();
        if (target && name.length > 0) {
            target.start(name);
            distro.SetText("");
            Dialog.Close();
        }
    }

    ctx.AddMenuItem({
        menu: "server.add",
        id: "add",
        title: "Add WSL server",
        run: () => {
            Dialog.Open("add");
        },
    });

    ctx.AddMenuItem({
        menu: "server.row",
        id: "restart",
        title: "Restart",
        when: (key) => key.startsWith("wsl-lite:"),
        run: (key) => {
            const target = api();
            if (target && key) {
                target.start(key.slice("wsl-lite:".length));
            }
        },
    });

    ctx.AddDialog({
        id: "add",
        title: "Add WSL server",
        size: "normal",
        render: (view) =>
            view.Memo("add", distro.Version(), () =>
                ui.col({ gap: 12, w: "full" }, [
                    ui.text("Starts OpenCode inside a WSL distro and adds it to your servers.", {
                        color: "text-weak",
                        wrap: true,
                    }),
                    ui.field({
                        key: "wsl-distro",
                        editor: distro,
                        placeholder: "Ubuntu",
                        onSubmit: view.Handler(add),
                    }),
                    ui.row({ w: "full", gap: 8, justify: "end" }, [
                        ui.button({
                            text: "Cancel",
                            variant: "ghost",
                            onPress: view.Handler(() => {
                                Dialog.Close();
                            }),
                        }),
                        ui.button({
                            text: "Add",
                            variant: "primary",
                            disabled: distro.Text().length === 0,
                            onPress: view.Handler(add),
                        }),
                    ]),
                ])
            ),
    });

    ctx.AddSettingsPage({
        id: "wsl",
        title: "WSL",
        page: "servers",
        entries: [
            {
                id: "wsl-auto-start",
                title: "Start WSL servers with the app",
                keywords: "wsl linux distro server start",
            },
        ],
        render: (view) => {
            let count = 0;
            for (const server of Servers.List()) {
                if (server.label === "WSL") count += 1;
            }
            return ui.settingsList({ title: `WSL (${count} distros)` }, [
                ui.settingsRow(
                    {
                        id: "wsl-auto-start",
                        title: "Start WSL servers with the app",
                        description: App.Platform === "windows" ? undefined : "Only on Windows",
                    },
                    ui.switch({
                        checked: autoStart.Get(),
                        disabled: App.Platform !== "windows",
                        onChange: view.Handler((event) => {
                            autoStart.Set(event.checked === true);
                        }),
                    })
                ),
            ]);
        },
    });
});
