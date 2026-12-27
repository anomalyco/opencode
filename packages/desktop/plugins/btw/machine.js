// The side questions of every session (`machine.ts`): one chat per tab, each asked once and
// retried on demand. `step` takes an event and returns the effects to run against the server and
// the session store; chats this window never touched are read from the store.

const machine = {};

machine.new = function () {
    return { issued: 0, sessions: {} };
};

function live(state, session, id) {
    const chats = state.sessions[session];
    return chats ? (chats[id] ?? null) : null;
}

function put(state, session, id, chat) {
    const chats = state.sessions[session] || {};
    chats[id] = chat;
    state.sessions[session] = chats;
}

function trim(s) {
    return (s || "").trim();
}

// The running chat of `attempt`, if it still is.
function running(state, session, id, attempt) {
    const c = live(state, session, id);
    if (c && c.status.kind === "running" && c.status.attempt === attempt) {
        return [c.info, c.status.started];
    }
    return [null, 0];
}

machine.step = function (state, event) {
    if (event.type === "drafted") {
        const status = { kind: "draft", editor: event.editor, title: event.title, initial: event.info.model };
        put(state, event.session, event.id, { status, info: event.info });
        return [{ type: "open-tab", id: event.id, editor: event.editor }];
    } else if (event.type === "model-selected") {
        const current = live(state, event.session, event.id);
        if (current?.status.kind !== "draft") {
            return [];
        }
        put(state, event.session, event.id, {
            status: current.status,
            info: { ...current.info, model: event.model },
        });
        // An effort picked in the open picker keeps the keyboard there.
        return event.tuning ? [] : [{ type: "focus", editor: current.status.editor }];
    } else if (event.type === "asked" || event.type === "submitted") {
        const current = live(state, event.session, event.id);
        if (event.type === "submitted" ? current?.status.kind !== "draft" : current) {
            return [];
        }
        const question = trim(current ? event.question : event.info.question);
        if (question === "") {
            return [];
        }
        state.issued += 1;
        const attempt = state.issued;
        const info = current
            ? { ...current.info, question, created: event.now, pinned: !!current.info.model }
            : { ...event.info, question };
        put(state, event.session, event.id, {
            info,
            status: { kind: "running", attempt, started: info.created ?? 0 },
        });
        return [
            { type: "persist-question", id: event.id, info },
            ...(current ? [] : [{ type: "open-tab", id: event.id }]),
            { type: "generate", id: event.id, attempt, info },
        ];
    } else if (event.type === "retried") {
        // A stored chat this window never asked (one restored after a reload) is retryable too.
        const c = live(state, event.session, event.id);
        let info;
        if (c) {
            if (c.status.kind !== "failed") {
                return [];
            }
            info = { ...c.info };
        } else if (event.saved && trim(event.saved.answer || "") === "") {
            const s = event.saved;
            info = { question: s.question, created: s.created, agent: s.agent, model: s.model, target: s.target, pinned: s.pinned };
        } else {
            return [];
        }
        state.issued += 1;
        const attempt = state.issued;
        if (event.agent && event.agent !== "") {
            info.agent = event.agent;
        }
        if (!info.pinned) {
            info.model = event.model ?? info.model;
        }
        put(state, event.session, event.id, {
            info,
            status: { kind: "running", attempt, started: event.now },
        });
        return [{ type: "generate", id: event.id, attempt, info }];
    } else if (event.type === "succeeded") {
        const [info, started] = running(state, event.session, event.id, event.attempt);
        if (info == null) {
            return [];
        }
        const answer = trim(event.text);
        // A reply without visible text is a failure the user can retry, not an empty answer.
        if (answer === "") {
            put(state, event.session, event.id, {
                info,
                status: { kind: "failed", failure: { reason: "empty" } },
            });
            return [];
        }
        const duration = Math.max(event.now - started, 0);
        put(state, event.session, event.id, {
            info,
            status: { kind: "answered", answer, duration },
        });
        return [
            {
                type: "persist-answer",
                id: event.id,
                answer,
                duration,
                agent: info.agent,
                model: info.model,
            },
        ];
    } else if (event.type === "failed") {
        const [info] = running(state, event.session, event.id, event.attempt);
        if (info) {
            put(state, event.session, event.id, {
                info,
                status: { kind: "failed", failure: event.failure },
            });
        }
        return [];
    }
    // A request still running answers into no chat (its attempt is gone), so it needs no abort.
    const chats = state.sessions[event.session];
    const draft = chats?.[event.id]?.status.kind === "draft";
    if (chats) {
        delete chats[event.id];
        if (Object.keys(chats).length === 0) {
            delete state.sessions[event.session];
        }
    }
    return draft ? [] : [{ type: "delete-chat", id: event.id }];
};

function find(saved, id) {
    for (const s of saved) {
        if (s.id === id) {
            return s;
        }
    }
    return null;
}

machine.find = find;

// The question `id`'s tab shows: the live chat's, else the stored one's; null when it has none.
machine.tab = function (state, saved, session, id) {
    const c = live(state, session, id);
    if (c) {
        return c.status.kind === "draft" ? c.status.title : c.info.question;
    }
    const s = find(saved, id);
    return s ? s.question : null;
};

// What `id`'s panel shows, with what the chat was asked with.
machine.view = function (state, saved, session, id) {
    const c = live(state, session, id);
    if (c) {
        return [c.status, c.info];
    }
    const s = find(saved, id);
    if (s == null) {
        return [{ kind: "missing" }, null];
    }
    const info = { question: s.question, created: s.created, agent: s.agent, model: s.model, target: s.target || null };
    if (s.answer == null) {
        return [{ kind: "failed", failure: { reason: "interrupted" } }, info];
    }
    const answer = trim(s.answer);
    // Builds before this machine stored a blank reply as the answer.
    if (answer === "") {
        return [{ kind: "failed", failure: { reason: "empty" } }, info];
    }
    return [{ kind: "answered", answer, duration: s.duration }, info];
};

module.exports = machine;
