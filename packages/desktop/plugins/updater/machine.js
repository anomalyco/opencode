// The update action this window asked for (`window-machine.ts`). The host's updater state says
// what the app is doing; this says what the window is doing about it, so a second request joins
// the first instead of showing a second "Checking…" toast and result.
// - `idle`: nothing asked; `issued` is the last attempt handed out.
// - `checking`: a check runs, with its toast, until it reports what it found.
// - `installing`: the install is being handed to the host.
// - `disposed`: the window let the updater go.

const machine = {};

machine.initial = { status: "idle", issued: 0 };

machine.transition = function (state, event) {
    if (state.status === "disposed") {
        return [state, []];
    }
    if (event.type === "disposed") {
        return [{ status: "disposed" }, []];
    }
    if (event.type === "action.requested") {
        if (state.status === "installing") {
            return [state, []];
        }
        // No updater runs here: nothing can check or install.
        if (!event.available) {
            return [state, state.status === "idle" ? [{ type: "toast-failed" }] : []];
        }
        if (state.status === "checking" && event.action === "check") {
            return [state, []];
        }
        // An install asked for during a check takes over; the check's answer settles nothing.
        const attempt = (state.status === "idle" ? state.issued : state.attempt) + 1;
        const next =
            event.action === "check"
                ? { status: "checking", attempt }
                : { status: "installing", attempt };
        return [next, [{ type: "run", action: event.action, attempt }]];
    }
    if (state.status === "idle" || event.attempt !== state.attempt) {
        return [state, []];
    }
    return [{ status: "idle", issued: state.attempt }, []];
};

module.exports = machine;
