// Each STL file the viewer shows. A file is read, then drawn by the WebGL page of an embed
// (`page.js`), or by the CPU rasterizer where no embed can draw it. Only the files shown last
// stay open, so their embeds and surfaces give their memory back.
//
//   reading(gpu) -> creating -> waiting -> sending -> shown
//        any of those, on an embed that can't draw -> reading(cpu) -> parsing -> drawn
//        any of those, on bytes that are no mesh   -> failed

const machine = {};

// The host allows 16 embeds per plugin; each holds a web view and its mesh.
machine.KEPT = 4;

const MESSAGES = {
    unreadable: "Could not read this file.",
    "too-large": "This STL has too many triangles to preview.",
    malformed: "This file is not a readable STL mesh.",
};

machine.new = function () {
    return { issued: 0, files: {}, order: [] };
};

machine.key = function (path, directory) {
    return `${directory}:${path}`;
};

// The embed a file holds, while it holds one.
machine.embed = function (file) {
    return file.status.embed;
};

machine.byEmbed = function (state, embed) {
    return Object.values(state.files).find((file) => file.status.embed === embed);
};

// File `key` is shown again: it becomes the most recent, which stays open longest.
machine.touch = function (state, key) {
    const at = state.order.indexOf(key);
    if (at !== -1 && at !== state.order.length - 1) {
        state.order.splice(at, 1);
        state.order.push(key);
    }
};

function release(file, effects) {
    if (file.status.embed != null) effects.push({ type: "close", embed: file.status.embed });
}

function forget(state, key, effects) {
    const file = state.files[key];
    release(file, effects);
    effects.push({ type: "forgotten", file });
    delete state.files[key];
    state.order.splice(state.order.indexOf(key), 1);
}

function fallback(file, reason, effects) {
    release(file, effects);
    file.status = { kind: "reading", route: "cpu" };
    effects.push({ type: "log", text: `drawing on the CPU: ${reason}` }, { type: "read", file });
}

function fail(file, reason, effects) {
    release(file, effects);
    file.status = { kind: "failed", message: MESSAGES[reason] || MESSAGES.malformed };
}

machine.step = function (state, event) {
    const effects = [];
    if (event.type === "opened") {
        const key = machine.key(event.path, event.directory);
        if (state.files[key]) return effects;
        state.issued += 1;
        const file = {
            key,
            id: state.issued,
            path: event.path,
            status: { kind: "reading", route: event.gpu ? "gpu" : "cpu" },
        };
        state.files[key] = file;
        state.order.push(key);
        effects.push({ type: "read", file });
        while (state.order.length > machine.KEPT) forget(state, state.order[0], effects);
        return effects;
    }
    if (event.type === "disposed") {
        for (const key of state.order.slice()) forget(state, key, effects);
        return effects;
    }

    // Everything else answers for one file; one let go since settles nothing.
    const file = event.file;
    const live = file && state.files[file.key] === file;
    const kind = live ? file.status.kind : "gone";
    if (event.type === "read" && kind === "reading") {
        if (event.bytes == null) {
            fail(file, "unreadable", effects);
        } else if (file.status.route === "gpu") {
            file.status = { kind: "creating", bytes: event.bytes };
            effects.push({ type: "create", file });
        } else {
            file.status = { kind: "parsing" };
            effects.push({ type: "parse", file, bytes: event.bytes });
        }
    } else if (event.type === "created") {
        if (kind !== "creating") {
            effects.push({ type: "close", embed: event.embed });
        } else {
            file.status = { kind: "waiting", embed: event.embed, bytes: file.status.bytes };
            effects.push({ type: "greet", file, embed: event.embed });
        }
    } else if (event.type === "ready" && kind === "waiting") {
        const { embed, bytes } = file.status;
        file.status = { kind: "sending", embed };
        effects.push({ type: "send", file, embed, bytes });
    } else if (event.type === "loaded" && kind === "sending") {
        file.status = { kind: "shown", embed: file.status.embed };
    } else if (event.type === "rejected" && kind === "sending") {
        fail(file, event.reason, effects);
    } else if (event.type === "timeout" && (kind === "waiting" || kind === "sending")) {
        fallback(file, "the page did not answer in time", effects);
    } else if (event.type === "broken" && (kind === "creating" || file?.status.embed != null) && live) {
        fallback(file, event.reason, effects);
    } else if (event.type === "parsed" && kind === "parsing") {
        if (event.error) {
            fail(file, event.error, effects);
        } else {
            file.status = { kind: "drawn" };
            effects.push({ type: "draw", file, mesh: event.mesh });
        }
    }
    return effects;
};

module.exports = machine;
