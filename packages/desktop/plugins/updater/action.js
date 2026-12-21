// The one update action the settings row offers for a state (`action.ts`).
// The window's own check or install shows as running at once, before the host reports it, so a
// second click has nothing to start.

function main(state) {
    if (!state) {
        return { label: "action.checkNow" };
    }
    const phase = state.phase;
    if (phase === "checking") {
        return { label: "action.checking" };
    } else if (phase === "downloading") {
        return { label: "action.downloading" };
    } else if (phase === "ready") {
        return { label: "action.installRestart", run: "install" };
    } else if (phase === "download-required") {
        return { label: "action.download", run: "install" };
    } else if (phase === "installing") {
        return { label: "action.installing" };
    } else if (phase === "disabled") {
        // The host says `isolated` when it keeps updates off in a scratch-root run.
        return {
            label: "action.unavailable",
            description: state.error === "isolated" ? "check.isolated" : "check.unavailable",
        };
    }
    return { label: "action.checkNow", run: "check" };
}

module.exports = function (state, window) {
    const action = main(state);
    if (window && window.status === "checking" && action.run === "check") {
        return { label: "action.checking" };
    }
    if (window && window.status === "installing" && action.run === "install") {
        return { label: "action.installing" };
    }
    return action;
};
