// A WSL server's row in Settings › Servers (Desktop's `row.tsx`): its health, the distro's name
// and the WSL badge, the OpenCode version it runs, Install or Update OpenCode when it needs it,
// and its menu (Retry start, Remove).

const ui = require("@opencode/ui");
const model = require("./model");

const row = {};

// `.settings-servers-row`: the lead (indicator, name over meta) and the actions, 16 apart.
row.render = function render(env, v, props) {
    const api = env.api();
    if (!api) {
        return null;
    }
    const distro = props.id;
    const state = api.state;
    const r = model.row(state, distro);
    const I18n = env.I18n;
    const healthVersion = props.health && props.health.version ? props.health.version : "";
    return v.Memo(`row-${distro}`, `${env.version()}|${healthVersion}`, () => {
        const name = ui.row({ gap: 4, align: "center", minW: 0 }, [
            ui.text(distro, {
                size: 13,
                weight: "medium",
                lineHeight: 16,
                color: "text-chrome",
                truncate: true,
                shrink: true,
            }),
            ui.row({ px: 4, py: 2, radius: 3, border: "border-base", borderWidth: 1 }, [
                ui.text(I18n.T("server.label"), { size: 9, weight: "regular", lineHeight: 9, color: "text-muted" }),
            ]),
        ]);
        const copyChildren = [name];
        if (r.version || !r.error) {
            copyChildren.push(
                ui.text(r.version ? `v${r.version}` : "", { size: 11, weight: "regular", lineHeight: 11, color: "text-muted" })
            );
        }
        if (r.error) {
            copyChildren.push(
                ui.text(r.error.replace(/[\r\n]+/g, " — "), {
                    size: 11,
                    weight: "regular",
                    lineHeight: 14,
                    color: "status-danger",
                    truncate: true,
                    shrink: true,
                    minW: 0,
                    role: "status",
                })
            );
        }
        const copy = ui.col({ grow: 1, shrink: true, minW: 0, gap: 6 }, copyChildren);
        const indicatorProps = {
            connecting: r.runtime === "starting" || (r.runtime === "ready" && props.health == null),
        };
        if (props.health != null) {
            indicatorProps.health = props.health;
        }
        const lead = ui.row({ grow: 1, shrink: true, minW: 0, gap: 10 }, [ui.serverIndicator(indicatorProps), copy]);
        const actions = [];
        if (r.button) {
            actions.push(
                ui.button({
                    key: `wsl-row-install-${distro}`,
                    text: I18n.T(r.button.label),
                    variant: "neutral",
                    size: "small",
                    disabled: r.button.disabled,
                    onPress: () => {
                        env.run("installOpencode", distro);
                    },
                })
            );
        }
        const anchor = `wsl-row-menu-${distro}`;
        actions.push(
            ui.iconButton({
                key: anchor,
                icon: "outline-dots",
                variant: "ghost-muted",
                size: "small",
                label: I18n.T("common.moreOptions"),
                menuTrigger: env.menuTrigger,
                onPress: async () => {
                    const cur = env.api();
                    const now = model.row(cur ? cur.state : null, distro);
                    const items = [{ kind: "group", title: I18n.T("server.menu.label") }];
                    if (now.retry) {
                        items.push({ id: "retry", title: I18n.T("server.retryStart") });
                    }
                    items.push({ kind: "separator" });
                    items.push({ id: "remove", title: I18n.T("menu.remove"), enabled: now.removable });
                    const picked = await env.Menu.OpenAsync({
                        anchorKey: anchor,
                        items,
                        label: I18n.T("server.menu.label"),
                        align: "end",
                    });
                    if (picked === "retry") {
                        env.run("startServer", `wsl:${distro}`);
                    } else if (picked === "remove") {
                        env.run("removeServer", `wsl:${distro}`);
                    }
                },
            })
        );
        return ui.row({ key: `wsl-row-${distro}`, w: "full", gap: 16, align: "center" }, [
            lead,
            ui.row({ gap: 8, align: "center" }, actions),
        ]);
    });
};

module.exports = row;
