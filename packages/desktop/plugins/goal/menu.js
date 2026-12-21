// Popover menu rendering for the Goal plugin, loaded lazily when the user opens the pill.

const ui = require("@opencode/ui");

// `goal.css`: the objective and reason in 13 pt body text, the status line in 12 pt.
const BODY = Object.freeze({ size: 13, lineHeight: 20, tracking: -0.04, color: "text-chrome", dir: "auto", wrap: true });
const STATUS = Object.freeze({ size: 12, lineHeight: 18, tracking: 0.05 });
// The host popover is 320 wide inside a 0.5 hairline, with a 4 pt inset; the panel pads 8 more.
const POPOVER_INNER = 319;
const INSET = 12;

const menu = {};

// The popover is all the plugin's (`renderer.tsx`, `goal.css`): the objective, then,
// once the goal has a reason, a hairline and the colored status over the reason, then
// Pause or Resume beside a red Clear, or only Dismiss once the goal is reached, each
// waiting while one runs.
menu.render = function (view, props, deps) {
    const I18n = deps.I18n;
    const Popover = deps.Popover;
    const changed = deps.changed;
    const VIEWS = deps.VIEWS;
    const sid = props.sessionId;
    const server = deps.readServer();
    const skey = deps.sessionKey(server, sid);
    return view.Memo(`goal-menu-${sid}`, `${changed.Version()}:${I18n.Locale().id}:${server}`, () => {
        const goal = deps.goal(skey);
        if (goal == null) {
            return null;
        }
        const busy = deps.busy(skey);
        function button(action, labelKey, variant) {
            const btnProps = {
                key: `goal-${labelKey}`,
                text: I18n.T(labelKey),
                size: "small",
                disabled: busy,
                onPress: () => {
                    Popover.Close();
                    deps.dispatch({ type: "command", key: skey, session: sid, action });
                },
            };
            if (variant != null) {
                btnProps.variant = variant;
            }
            return ui.button(btnProps);
        }
        const actions = [];
        if (goal.status === "active") {
            actions.push(button("pause", "pause"));
        } else if (goal.status === "paused") {
            actions.push(button("resume", "resume"));
        }
        // A reached goal has nothing left to stop, so clearing it only dismisses the pill.
        if (goal.status === "complete") {
            actions.push(button("clear", "dismiss"));
        } else {
            actions.push(button("clear", "clear", "danger"));
        }
        const look = VIEWS[goal.status];
        const statusText = look && look.status ? I18n.T(look.status) : "";
        const reason = goal.reason;
        const objectiveLabel = reason
            ? goal.objective
            : statusText
                ? `${statusText}: ${goal.objective}`
                : goal.objective;
        const summary = [
            ui.col({ key: "goal-objective", w: "full", maxH: 160, scrollY: true, role: "region", focusable: true, label: objectiveLabel }, [
                ui.text(goal.objective, BODY, { selectable: true }),
            ]),
        ];
        // Until the goal has a reason, the status is the pill's alone.
        if (reason) {
            summary.push(
                ui.col({ key: "goal-divider", w: POPOVER_INNER, h: 0.5, ml: -INSET, fill: "border-base" })
            );
            summary.push(
                ui.col({ key: "goal-why", w: "full" }, [
                    ui.text(statusText, STATUS, look && look.color ? { key: "goal-status", color: look.color } : { key: "goal-status" }),
                    // Bound the reason vertically like the objective so long reviewer verdicts
                    // never push the Dismiss / Clear action row out of the popover.
                    ui.col({ key: "goal-reason-scroll", w: "full", maxH: 160, scrollY: true, role: "region", focusable: true, label: reason }, [
                        ui.text(reason, BODY, { key: "goal-reason", selectable: true }),
                    ]),
                ])
            );
        }
        return ui.col({ key: "goal-panel", w: "full", gap: 8, pt: 4, px: INSET - 4, pb: 8 }, [
            ui.col({ key: "pill-summary", w: "full", gap: 8 }, summary),
            ui.row({ key: "goal-actions", w: "full", gap: 8, wrap: true, pt: 4 }, actions),
        ]);
    });
};

module.exports = menu;
