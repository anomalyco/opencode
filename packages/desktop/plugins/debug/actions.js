// Lazily loaded state-machine runners for the Debug plugin: heap snapshot capture and the bar's
// FOCUS toggle. Keeping these handlers (and `./machine`) out of `init.js` avoids parsing them
// until the user starts a heap capture or toggles FOCUS.

const machine = require("./machine");

const actions = {};

actions.focusActive = machine.focusActive;

actions.runHeap = function (env, event) {
    const { I18n, Diagnostics, Toast, changed, state } = env;
    const [nextState, effects] = machine.heap(state.heap, event);
    const moved = (state.heap.status === "idle") !== (nextState.status === "idle");
    state.heap = nextState;
    if (moved) changed.Fire();
    for (const effect of effects) {
        if (effect.type === "toast-loading") {
            Toast.Show({ variant: "loading", title: I18n.T("heap.loading"), persistent: true });
        } else if (effect.type === "capture") {
            const attempt = effect.attempt;
            task.spawn(async () => {
                const saved = await Diagnostics.HeapSnapshotAsync();
                actions.runHeap(env, { type: "settled", attempt, path: saved.path, error: saved.error });
            });
        } else if (effect.type === "toast-saved" || effect.type === "toast-partial") {
            const saved = effect.type === "toast-saved";
            Toast.Show({
                variant: saved ? "success" : "error",
                title: I18n.T(saved ? "heap.done" : "heap.partial"),
                description: effect.path,
                persistent: true,
                actions: [{ label: I18n.T("heap.reveal"), revealPath: effect.path }],
            });
        } else if (effect.type === "toast-failed") {
            Toast.Show({ variant: "error", title: I18n.T("heap.failed"), persistent: true });
        }
    }
};

// FOCUS: every control draws its focus ring (Desktop forces `:focus-visible` over CDP).
actions.runFocus = function (env, event) {
    const { I18n, Diagnostics, Toast, changed, state } = env;
    const [nextState, effects] = machine.focus(state.focus, event);
    const moved = machine.focusActive(state.focus) !== machine.focusActive(nextState);
    state.focus = nextState;
    if (moved) changed.Fire();
    for (const effect of effects) {
        if (effect.type === "set") {
            Diagnostics.Set("forceFocus", effect.enabled);
            const attempt = effect.attempt;
            task.defer(() => {
                actions.runFocus(env, { type: "set.succeeded", attempt });
            });
        } else if (effect.type === "reset") {
            Diagnostics.Set("forceFocus", false);
        } else if (effect.type === "notify-failed") {
            Toast.Info(I18n.T("requestFailed"));
        }
    }
};

module.exports = actions;
