// The Copy link / Copy words button (Desktop's `copy-machine.ts`). Every phase but `idle` names
// the text it copied, so a code that replaces the text never shows "Copied" or the copy error
// for it. `attempt` is the last copy handed out.

const copy = {};

// Seconds "Copied" shows after a copy.
copy.FEEDBACK = 2;

copy.create = function () {
    return { status: "idle", attempt: 0 };
};

copy.transition = function (state, e) {
    if (state.status === "disposed") {
        return [state, []];
    }
    if (e.type === "disposed") {
        return [{ status: "disposed" }, [{ type: "cancel-timer" }]];
    } else if (e.type === "copy.requested") {
        if (state.status === "copying" && state.url === e.url) {
            return [state, []];
        }
        const attempt = state.attempt + 1;
        return [
            { status: "copying", attempt, url: e.url },
            [{ type: "cancel-timer" }, { type: "write", attempt, url: e.url }],
        ];
    } else if (e.type === "copy.succeeded" || e.type === "copy.failed") {
        if (state.status !== "copying" || state.attempt !== e.attempt) {
            return [state, []];
        }
        if (e.type === "copy.failed") {
            return [{ status: "failed", attempt: state.attempt, url: state.url }, [{ type: "cancel-timer" }]];
        }
        return [
            { status: "copied", attempt: state.attempt, url: state.url },
            [{ type: "cancel-timer" }, { type: "schedule-feedback", attempt: state.attempt, delay: copy.FEEDBACK }],
        ];
    } else if (e.type === "feedback.ended") {
        if (state.status !== "copied" || state.attempt !== e.attempt) {
            return [state, []];
        }
        return [{ status: "idle", attempt: state.attempt }, []];
    }
    if (state.status === "idle") {
        return [state, []];
    }
    return [{ status: "idle", attempt: state.attempt }, [{ type: "cancel-timer" }]];
};

// What the copy button shows for the text on screen now (`viewCopy`).
copy.view = function (state, url, idleLabel) {
    const label = typeof idleLabel === "string" && idleLabel.length > 0 ? idleLabel : "copyLink";
    const phase =
        state.status !== "idle" && state.status !== "disposed" && state.url === url ? state.status : "idle";
    if (phase === "copied") {
        return { icon: "check", label: "common.copied", disabled: false, error: false };
    }
    return { icon: "copy", label, disabled: phase === "copying", error: phase === "failed" };
};

module.exports = copy;