// An SSH server's row in Settings › Servers (Desktop's `row.tsx`): its health, its name and the
// SSH badge, its version (or Authentication required), Authenticate while it waits for a
// sign-in, and its menu (Connect or Authenticate, Delete).

const ui = require("@opencode/ui");
const command = require("./command");

const row = {};

row.render = function render(env, v, props) {
    const item = env.item(props.id);
    if (!item) {
        return null;
    }
    const id = props.id;
    const I18n = env.I18n;
    const pending = env.pending(id);
    const healthVersion = props.health && props.health.version ? props.health.version : "";
    return v.Memo(`row-${id}`, `${env.version()}|${healthVersion}`, () => {
        const stage = item.stage;
        let health = null;
        if (stage === "ready") {
            health = props.health || { healthy: true };
        } else if (stage === "failed") {
            health = { healthy: false };
        }
        const meta =
            stage === "authentication"
                ? I18n.T("stage.authentication")
                : props.health && props.health.version
                  ? `v${props.health.version}`
                  : "";
        const indicatorProps = { connecting: stage === "connecting", auth: stage === "authentication" };
        if (health !== null) {
            indicatorProps.health = health;
        }
        const lead = ui.row({ grow: 1, shrink: true, minW: 0, gap: 10 }, [
            ui.serverIndicator(indicatorProps),
            ui.col({ grow: 1, shrink: true, minW: 0, gap: 6 }, [
                ui.row({ gap: 4, align: "center", minW: 0 }, [
                    // A given name reads its own way; the host taken from the target stays left to right.
                    ui.text(command.name(item.config), {
                        size: 13,
                        weight: "medium",
                        lineHeight: 16,
                        color: "text-chrome",
                        truncate: true,
                        shrink: true,
                        dir: (item.config.name || "") !== "" ? "auto" : "ltr",
                    }),
                    ui.row({ px: 4, py: 2, radius: 3, border: "border-base", borderWidth: 1 }, [
                        ui.text(I18n.T("label"), { size: 9, weight: "regular", lineHeight: 9, color: "text-muted" }),
                    ]),
                ]),
                ui.text(meta, { size: 11, weight: "regular", lineHeight: 11, color: "text-muted" }),
            ]),
        ]);
        const actions = [];
        if (stage === "authentication" || pending) {
            actions.push(
                ui.button({
                    key: `ssh-row-auth-${id}`,
                    text: pending ? I18n.T("session.connecting") : I18n.T("action.authenticate"),
                    variant: "ghost-muted",
                    size: "small",
                    loading: pending,
                    disabled: pending,
                    onPress: () => {
                        env.connect(id);
                    },
                })
            );
        }
        const anchor = `ssh-row-menu-${id}`;
        actions.push(
            ui.iconButton({
                key: anchor,
                icon: "outline-dots",
                variant: "ghost-muted",
                size: "small",
                label: I18n.T("common.moreOptions"),
                menuTrigger: env.menuTrigger,
                onPress: async () => {
                    const now = env.item(id);
                    if (!now) {
                        return;
                    }
                    const items = [{ kind: "group", title: I18n.T("server.menu.label") }];
                    if (now.stage === "authentication") {
                        items.push({ id: "connect", title: I18n.T("authenticate"), enabled: !env.pending(id) });
                    } else if (now.stage !== "ready") {
                        items.push({ id: "connect", title: I18n.T("connect"), enabled: !env.pending(id) });
                    }
                    if (now.stage === "ready" && env.canUpdate(props.key)) {
                        items.push({ id: "update", title: I18n.T("menu.update") });
                    }
                    items.push({ kind: "separator" });
                    items.push({ id: "delete", title: I18n.T("menu.delete") });
                    const picked = await env.Menu.OpenAsync({
                        anchorKey: anchor,
                        items,
                        label: I18n.T("server.menu.label"),
                        align: "end",
                    });
                    if (picked === "connect") {
                        env.connect(id);
                    } else if (picked === "update") {
                        env.update(props.key);
                    } else if (picked === "delete") {
                        env.forget(id);
                    }
                },
            })
        );
        return ui.row({ key: `ssh-row-${id}`, w: "full", gap: 16, align: "center" }, [
            lead,
            ui.row({ gap: 8, align: "center" }, actions),
        ]);
    });
};

module.exports = row;
