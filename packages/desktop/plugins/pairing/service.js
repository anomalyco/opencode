// Remote access as Desktop's main process changes it (`main-machine.ts`): the background
// service's setting, read and written through `opencode service`, one command at a time. A
// change restarts the service, so its steps run as one job and no read lands between them. A
// change first reads the setting, so one that already matches restarts nothing, unless the
// caller asks for the restart a tunnel that never connected needs. `step` changes the state and
// returns the effects; `call` is the window's request id each job answers.

const service = {};

// Ceiling for `opencode service get remote`. Every command has one, so a hung command never
// holds the queue.
service.READ_TIMEOUT = 20;
// `opencode service set remote`, which creates the tunnel the first time it turns on.
service.SET_TIMEOUT = 180;
// `opencode service start`, after a change.
service.START_TIMEOUT = 60;

const STOPPED = "Pairing stopped";

service.create = function () {
    return { status: "open", issued: 0, restartEpoch: 0, remote: null, active: null, pending: [] };
};

function exec(s, active, args, timeout, effects) {
    s.issued += 1;
    active.attempt = s.issued;
    s.active = active;
    effects.push({ type: "exec", attempt: active.attempt, args, timeout });
}

function setArgs(enabled) {
    return ["set", "remote", enabled ? "true" : "false"];
}

function beginSetting(s, call, request, effects) {
    s.restartEpoch += 1;
    exec(s, { attempt: 0, call, request, step: "setting" }, setArgs(request.enabled), service.SET_TIMEOUT, effects);
}

// Starts the next pending job once none runs.
function advance(s, effects) {
    const head = s.pending[0];
    if (s.active || !head) {
        return effects;
    }
    s.pending.shift();
    const request = head.request;
    if (request.kind === "get-remote") {
        exec(
            s,
            { attempt: 0, call: head.call, request, step: "reading" },
            ["get", "remote"],
            service.READ_TIMEOUT,
            effects
        );
    } else if (request.restart) {
        beginSetting(s, head.call, request, effects);
    } else {
        exec(
            s,
            { attempt: 0, call: head.call, request, step: "checking" },
            ["get", "remote"],
            service.READ_TIMEOUT,
            effects
        );
    }
    return effects;
}

service.step = function (state, e) {
    if (state.status === "disposed") {
        if (e.type === "requested") {
            return [{ type: "reject", call: e.call, message: STOPPED }];
        }
        return [];
    }
    if (e.type === "disposed") {
        const effects = [];
        if (state.active) {
            effects.push({ type: "reject", call: state.active.call, message: STOPPED });
        }
        for (const item of state.pending) {
            effects.push({ type: "reject", call: item.call, message: STOPPED });
        }
        for (const k of Object.keys(state)) {
            delete state[k];
        }
        state.status = "disposed";
        return effects;
    }
    if (e.type === "requested") {
        state.pending.push({ call: e.call, request: e.request });
        return advance(state, []);
    }
    const active = state.active;
    if (!active || active.attempt !== e.attempt) {
        return [];
    }
    state.active = null;
    if (e.type === "failed") {
        if (active.step === "setting" || active.step === "starting") {
            state.remote = null;
            state.restartEpoch += 1;
        }
        return advance(state, [{ type: "reject", call: active.call, message: e.message }]);
    }
    const stdout = e.stdout;
    const request = active.request;
    if (active.step === "reading") {
        const enabled = stdout === "true";
        state.remote = enabled;
        return advance(state, [{ type: "resolve", call: active.call, value: enabled }]);
    } else if (active.step === "checking") {
        const enabled = stdout === "true";
        state.remote = enabled;
        if (enabled === request.enabled) {
            return advance(state, [{ type: "resolve", call: active.call }]);
        }
        const effects = [];
        beginSetting(state, active.call, request, effects);
        return effects;
    } else if (active.step === "setting") {
        // Changing the setting stops the service; starting it brings it back, with the tunnel
        // when remote access is on.
        state.remote = request.enabled;
        const effects = [];
        exec(
            state,
            { attempt: 0, call: active.call, request, step: "starting" },
            ["start"],
            service.START_TIMEOUT,
            effects
        );
        return effects;
    }
    state.remote = request.enabled;
    state.restartEpoch += 1;
    return advance(state, [{ type: "resolve", call: active.call }]);
};

module.exports = service;
