// Desktop's `SshCover` (`packages/gui-plugins/src/ssh/cover.tsx`): over a session or draft tab
// of an SSH host that isn't connected, the lock, "SSH connection inactive", the host's name,
// why to reconnect, the last error, and Reconnect (Authenticate while it waits for a sign-in;
// a spinner and "Connecting to SSH server" while it connects). The tab stays mounted under it.

const ui = require("@opencode/ui");
const command = require("./command");

const cover = {};

function diagnosticDetail(raw) {
    if (typeof raw !== "string") {
        return null;
    }
    const text = raw
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*?OPENCODE_SSH_REGISTRATION_END/g, "")
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*$/, "")
        .replace(/\r\n?/g, "\n")
        .trim();
    if (text.length === 0 || /^\{"exitCode":(?:-?\d+|null)\}$/.test(text)) {
        return null;
    }
    return text;
}

// Desktop's panel text inherits 13/24 (`text-13-regular` is no utility class there), and its
// heading draws 16 on 28.8 (measured over CDP).
const MUTED = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 24,
    color: "text-muted",
    textAlign: "center",
    wrap: true,
});

cover.render = function render(env, v, props) {
    const item = env.item(props.id);
    if (!item) {
        return null;
    }
    const id = props.id;
    const I18n = env.I18n;
    // Offers the sign-in once per server and visit to a tab (`cover.canOffer` / `cover.offer`):
    // only while the host waits for a sign-in nobody answers and no dialog shows. Cancelling
    // doesn't open it again on this visit; a later visit offers it again.
    if (env.canOffer(id, props.visit, props.dialog)) {
        env.offer(id, props.visit);
    }
    const connecting = env.pending(id);
    return v.Memo(`cover-${id}`, `${env.version()}|${props.tab}`, () => {
        const status = [
            ui.text(I18n.T("session.disconnected"), {
                size: 16,
                weight: "medium",
                lineHeight: 28.8,
                color: "text-chrome",
                textAlign: "center",
            }),
            ui.text(command.name(item.config), {
                size: 13,
                weight: "regular",
                lineHeight: 24,
                color: "text-muted",
                textAlign: "center",
                wrap: true,
                maxW: 384,
                dir: "auto",
            }),
            ui.text(I18n.T("session.reconnectDescription"), {
                size: 13,
                weight: "regular",
                lineHeight: 24,
                color: "text-muted",
                textAlign: "center",
                wrap: true,
                maxW: 384,
            }),
        ];
        const children = [
            ui.icon("lock", { size: 20, color: "icon-weak" }),
            ui.col({ maxW: 384, gap: 8, align: "center", role: "status" }, status),
        ];
        if (item.error) {
            const errorText = ui.text(I18n.T(`error.${item.error}`), MUTED);
            const detail = diagnosticDetail(item.detail);
            if (detail !== null) {
                children.push(
                    ui.col({ w: "full", maxW: 480, gap: 8, align: "center" }, [
                        errorText,
                        ui.col(
                            {
                                key: `ssh-cover-error-detail-${id}`,
                                w: "full",
                                maxH: 120,
                                scrollY: true,
                                py: 8,
                                px: 12,
                                radius: 6,
                                fill: "surface-3",
                            },
                            [
                                ui.text(detail, {
                                    mono: true,
                                    size: 11,
                                    weight: "regular",
                                    lineHeight: 16,
                                    wrap: true,
                                    selectable: true,
                                    color: "text-muted",
                                    w: "full",
                                    dir: "auto",
                                }),
                            ]
                        ),
                    ])
                );
            } else {
                children.push(errorText);
            }
        }
        const label = connecting
            ? I18n.T("session.connecting")
            : item.stage === "authentication"
              ? I18n.T("action.authenticate")
              : I18n.T("session.reconnect");
        children.push(
            ui.button({
                key: `ssh-cover-connect-${id}`,
                text: label,
                variant: "neutral",
                loading: connecting,
                disabled: connecting,
                onPress: () => {
                    env.connect(id);
                },
            })
        );
        return ui.col(
            {
                key: `ssh-connection-panel-${id}`,
                w: "full",
                h: "full",
                fill: "bg-base",
                px: 24,
                py: 32,
                gap: 16,
                align: "center",
                justify: "center",
            },
            children
        );
    });
};

module.exports = cover;
