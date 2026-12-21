// Desktop's built-in Goal plugin (`packages/gui-plugins/src/goal`): the session's `/goal` as a
// pill above its composer with its own glyph, Following goal, Goal paused or Goal reached, and a
// popover with the objective, the last reason and the actions that apply. The server's goal
// plugin owns the goal and serves it over its RPC (`opencode.goal`): `get` reads it, `changed`
// keeps it current, and the actions run `/goal pause|resume|clear` as the session's command.

const plugin = require("@opencode/plugin");

let _machine = null;
function getMachine() {
    return _machine || (_machine = require("./machine.js"));
}
let _controllerMod = null;
function getControllerMod() {
    return _controllerMod || (_controllerMod = require("./controller.js"));
}
let _menuMod = null;
function getMenuMod() {
    return _menuMod || (_menuMod = require("./menu.js"));
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Toast = ctx.GetService("Toast");
    const Popover = ctx.GetService("Popover");
    // Fired on every real change: it redraws the window and keys the menu's memo.
    const changed = ctx.CreateSignal();
    // Write-through cache kept fresh by `Server.Connected` (sorted ahead of
    // `Sessions.RoutedChanged` in `fire_watched`) when that signal exists.
    const tracksServer = Server.Connected != null;
    // `machine.goal` is only ever non-null for `state.target.key` (detached entries become
    // `stale` or `empty`), so `shared.hasGoal` tracks `shown()[1] != null` across every `dispatch`.
    const shared = { disposed: false, hasGoal: false, cachedServer: null };
    let controller = null;

    function getController() {
        if (controller === null) {
            controller = getControllerMod().create({
                I18n,
                Sessions,
                Server,
                Servers,
                Toast,
                Popover,
                changed,
                machine: getMachine(),
                shared,
                tracksServer,
            });
        }
        return controller;
    }

    ctx.Disposing.Connect(() => {
        shared.disposed = true;
        if (controller !== null) {
            controller.dispose();
        }
    });

    function attach(session) {
        if (controller !== null || (session && session.id !== "")) {
            getController().attach(session);
        }
    }
    Sessions.RoutedChanged.Connect(attach);
    if (tracksServer) {
        Server.Connected.Connect((up) => {
            if (controller !== null) {
                controller.onServerConnected(up);
                return;
            }
            shared.cachedServer = Servers && typeof Servers.Current === "function" ? Servers.Current() || "" : "";
            const routed = Sessions.Routed();
            if (up && routed && routed.id !== "") {
                getController().attach(routed);
            }
        });
    }
    attach(Sessions.Routed());

    Server.OnEvent("rpc.opencode.goal.changed").Connect((event) => {
        getController().onGoalChanged(event);
    });

    ctx.AddComposerPill({
        id: "goal",
        show(props) {
            if (!shared.hasGoal || !props.sessionId) {
                return null;
            }
            return getController().show(props);
        },
        renderMenu(view, props) {
            return getMenuMod().render(view, props, getController());
        },
    });

    ctx.AddCommand({
        id: "clear",
        title: I18n.T("clearCommand"),
        description: I18n.T("clearDescription"),
        keywords: "goal clear dismiss reached remove",
        section: "session",
        requiresSession: true,
        hidden: () => !shared.hasGoal || getController().isClearHidden(),
        enabled: () => shared.hasGoal && getController().isClearEnabled(),
        run: () => (shared.hasGoal ? getController().runClear() : false),
    });
});
