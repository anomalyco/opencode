// Each Office file the viewers show, as Desktop's file view and its worker machine take one
// (`artifact-view.tsx` `ArtifactViewer`, `worker-machine.ts`): its bytes are read, bytes no
// engine can open show the binary placeholder with why (`problem`), the rest open on a thread of
// their own, and an engine that fails shows the placeholder too. Only the files shown last stay
// open, so their threads give their memory back.

const machine = {};

// Files kept open: the one showing and the one before it, so switching back is instant.
machine.KEPT = 2;

machine.new = function () {
    return { issued: 0, files: {}, order: [] };
};

function forget(state, path, effects) {
    const file = state.files[path];
    if (file && file.status.kind === "open") {
        effects.push({ type: "close", document: file.status.document });
    }
    delete state.files[path];
    const at = state.order.indexOf(path);
    if (at !== -1) {
        state.order.splice(at, 1);
    }
}

// File path is shown again: it becomes the most recent, which stays open longest.
machine.touch = function (state, path) {
    const at = state.order.indexOf(path);
    if (at !== -1 && at !== state.order.length - 1) {
        state.order.splice(at, 1);
        state.order.push(path);
    }
};

machine.step = function (state, event) {
    const effects = [];
    if (event.type === "shown") {
        const file = state.files[event.path];
        const at = state.order.indexOf(event.path);
        if (file && file.kind === event.kind && file.directory === event.directory) {
            if (at !== -1 && at !== state.order.length - 1) {
                state.order.splice(at, 1);
                state.order.push(event.path);
            }
            return effects;
        }
        if (file) {
            forget(state, event.path, effects);
        }
        state.issued += 1;
        state.files[event.path] = {
            kind: event.kind,
            directory: event.directory,
            status: { kind: "reading", attempt: state.issued },
        };
        state.order.push(event.path);
        effects.push({
            type: "open",
            path: event.path,
            directory: event.directory,
            kind: event.kind,
            attempt: state.issued,
        });
        while (state.order.length > machine.KEPT) {
            forget(state, state.order[0], effects);
        }
    } else if (event.type === "read") {
        const file = state.files[event.path];
        const found = event.file;
        // A file shown again or let go since: its answer settles nothing, and its document goes.
        if (!file || file.status.kind !== "reading" || file.status.attempt !== event.attempt) {
            if (found.document) {
                effects.push({ type: "close", document: found.document });
            }
            return effects;
        }
        if (found.document) {
            file.status = { kind: "open", document: found.document, size: found.size };
        } else if (found.signature === "compound") {
            file.status = { kind: "binary", size: found.size, reason: "problem.compound" };
        } else if (found.signature === "other") {
            file.status = { kind: "binary", size: found.size, reason: "problem.format" };
        } else if (
            found.error &&
            (found.error.includes("Depth") ||
                found.error.includes("nesting") ||
                found.error.includes("recursion limit") ||
                found.error.includes("levels deep"))
        ) {
            file.status = { kind: "binary", size: found.size, reason: "problem.depth" };
        } else {
            file.status = { kind: "binary", size: found.size, reason: "problem.openFailed" };
        }
    } else if (event.type === "disposed") {
        for (const path of Object.keys(state.files)) {
            forget(state, path, effects);
        }
    }
    return effects;
};

module.exports = machine;
