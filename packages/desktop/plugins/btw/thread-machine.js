// Each tab has one transition function. Only an explicit submit can start a model
// execution. Mounting a panel, reconnecting and receiving server events only read.
const titles = require("./titles");

/** Recover an unconfirmed submission from record without overwriting a newer draft. */
function recover(record) {
    if (!record.outgoing || record.draft) return;
    record.draft = record.outgoing.text;
    record.pills = record.outgoing.pills;
}

/** Finish record's confirmed submission. Even without files the receipt must
 * reach storage: commands use a server-assigned ID that cannot be matched
 * against the local request on restart. Only inline files go with a command. */
function confirmed(record) {
    const outgoing = record.outgoing;
    delete record.outgoing;
    const keep = !outgoing.file ? "draft" : outgoing.command ? "paths" : undefined;
    return { type: "clear", files: record.files || record.id, keep };
}

/** Open the draft in record and reconcile its last delivery before accepting new work. */
function create(record) {
    if (!record.sessionID || record.setup) recover(record);
    return {
        record, rows: [], revision: "initial", notice: "",
        phase: { kind: record.sessionID && !record.setup ? "unloaded" : "ready" },
    };
}

/** Return the visible part of chat, excluding each reversed prompt and its successors. */
function visible(chat) {
    const stack = chat.record.reversals;
    if (!stack?.length) return chat.rows;
    const index = chat.rows.findIndex((row) => row.id === stack[stack.length - 1].before.id);
    return index < 0 ? [] : chat.rows.slice(0, index);
}

/** Return the original editable text and timestamp of each delivered prompt in chat. */
function prompts(chat) {
    return visible(chat).filter((row) => row.type === "user").map((row) => ({
        id: row.id, question: row.metadata?.displayText ?? row.text, created: row.time.created,
        filename: row.metadata?.attachments?.[0]?.name || row.files?.[0]?.name,
        // Session references in the stored body carry identifiers rather than display titles.
        body: row.metadata?.displayText != null ? row.text : undefined,
    }));
}

/** Return whether a chat can accept a user action while its last request is settled. */
function editable(chat) {
    return chat.phase.kind === "ready" || chat.phase.kind === "failed";
}

/** Deletion requires a settled editor and a server check after confirmation. */
function removable(chat) {
    return editable(chat);
}

/** A chat needs a saved, visible exchange both when the menu opens and when
 * the user selects a destination. A draft alone has no history to copy. */
function canContinue(chat) {
    return editable(chat) && !!chat.record.sessionID && !chat.record.setup && visible(chat).length > 0;
}

/** Decide how an event changes a chat and return the work to run outside the transition. */
function step(chat, event) {
    const phase = chat.phase;
    const record = chat.record;
    if (event.attempt && event.attempt !== phase) return [];
    switch (event.type) {
        case "read":
            if (!record.sessionID || record.setup) return [];
            if (phase.kind === "loading") {
                phase.next = "refresh";
                return [];
            }
            if (!editable(chat) && !["unloaded", "running", "queued"].includes(phase.kind)) return [];
            // Preserve progress while refreshing a running exchange. An ordinary
            // tab refresh should not look as if a question was just submitted.
            chat.phase = {
                kind: "loading", from: event.from || phase.kind, next: "settle", pending: phase.pending,
                permission: phase.permission, outgoing: event.outgoing,
            };
            return [{ type: "read" }];
        case "loaded": {
            const result = event.result;
            chat.rows = result.rows;
            chat.revision = event.revision;
            chat.notice = result.notice;
            record.updated = result.updated;
            if (!record.choice && result.choice.model?.id) record.choice = result.choice;
            const effects = step(chat, { type: "named", title: result.title });
            if (record.outgoing && (result.rows.some((m) => m.id === record.outgoing.id) ||
                result.pending.some((m) => m.id === record.outgoing.id))) {
                // A lost response can leave a submitted question in the local draft.
                if (record.draft === record.outgoing.text) {
                    record.draft = "";
                    delete record.pills;
                }
                if (!effects.some((effect) => effect.type === "save")) effects.push({ type: "save" });
                effects.push(confirmed(record));
            } else if (record.outgoing && phase.from === "unloaded") {
                recover(record);
                if (record.outgoing.command) {
                    delete record.outgoing;
                    effects.push({ type: "uncertain" });
                }
                effects.push({ type: "save" });
            }
            if (result.active) chat.phase = { kind: "running", permission: result.permission, pending: result.pending };
            else if (result.pending.length) chat.phase = { kind: "queued", pending: result.pending };
            else chat.phase = { kind: "ready" };
            if (phase.next === "refresh") effects.push({ type: "refresh" });
            else if (result.active) effects.push({ type: "later" });
            return effects;
        }
        case "named":
            if (!event.title || event.title === record.title || phase.kind === "deleted") return [];
            record.title = event.title;
            return [{ type: "save" }];
        case "edit":
            if (["sending", "branching"].includes(phase.kind)) return [];
            if (record.draft === event.text && !event.pills && !record.pills) return [];
            record.draft = event.text;
            record.pills = event.pills;
            record.edited = event.time;
            if (record.outgoing?.text !== event.text) delete record.outgoing;
            return [{ type: "save" }];
        case "selection":
            if (!editable(chat)) return [];
            record.choice = event.choice;
            return [{ type: "save" }];
        case "rename":
        case "compact":
            if (!editable(chat) || !record.sessionID) return [];
            chat.phase = { kind: event.type };
            return [event];
        case "branch":
            if (!editable(chat)) return [];
            chat.phase = { kind: "branching" };
            return [event];
        case "revert": {
            if (!editable(chat)) return [];
            const saved = {
                before: event.before, draft: record.draft || "", files: record.files || record.id,
                choice: record.choice, outgoing: record.outgoing, pills: record.pills,
            };
            record.reversals = (record.reversals || []).concat([saved]);
            record.draft = event.before.question;
            record.files = event.files;
            delete record.outgoing;
            return [{ type: "restore", before: event.before }, { type: "save" }];
        }
        case "redo": {
            if (!editable(chat) || !record.reversals?.length) return [];
            // As in the main conversation, /redo restores the entire timeline
            // and keeps the current editor, including its current attachments.
            const clear = record.reversals.map((row) => ({ type: "clear", files: row.files }));
            delete record.reversals;
            return [...clear, { type: "clear", files: record.files, keep: "draft" }, { type: "save" }];
        }
        case "restore": {
            if (!editable(chat) || !record.reversals?.length) return [];
            // Undo on the notification puts back the draft from one reversal.
            const saved = record.reversals.pop();
            const files = record.files;
            record.draft = saved.draft;
            record.pills = saved.pills;
            record.files = saved.files;
            record.choice = saved.choice;
            record.outgoing = saved.outgoing;
            return [{ type: "clear", files }, { type: "save" }];
        }
        case "submit": {
            const text = event.text;
            if (!editable(chat) || (!text.trim() && !event.file)) return [];
            if (record.reversals?.length) return step(chat, {
                type: "branch", before: record.reversals[record.reversals.length - 1].before,
                submission: event,
            });
            if (!record.title || record.setup) record.title = titles.preview(event);
            if (record.outgoing?.text !== text || record.outgoing.file !== event.file) {
                record.outgoing = { id: event.id, text, file: event.file, command: event.command, pills: event.pills };
            }
            // Save the request independently of the editor. It supplies the
            // temporary timeline row and survives a restart before admission.
            record.draft = "";
            delete record.pills;
            chat.notice = "";
            chat.phase = { kind: "sending", outgoing: record.outgoing };
            return [{ type: "save" }, { type: "send", outgoing: record.outgoing }];
        }
        case "uncertain":
            // Unlike prompts, commands have no caller-supplied id for retries.
            // Refresh history and leave the text for a deliberate new submission.
            recover(record);
            delete record.outgoing;
            chat.phase = { kind: "ready" };
            return [{ type: "save" }, { type: "uncertain" }, { type: "refresh" }];
        case "sent":
            chat.phase = { kind: "ready" };
            return [
                { type: "save" }, confirmed(record),
                { type: "refresh", from: "sending", outgoing: phase.outgoing },
            ];
        case "chooseRevert": {
            if (!editable(chat)) return [];
            const options = prompts(chat);
            if (!options.length) return [{ type: "empty" }];
            chat.phase = { kind: "choosingRevert" };
            return [{ type: "chooseRevert", options }];
        }
        case "revertChosen":
            if (!event.before) return step(chat, { type: "settled" });
            chat.phase = { kind: "ready" };
            return step(chat, { type: "revert", before: event.before, files: event.files });
        case "continue":
            if (!canContinue(chat)) return [];
            chat.phase = { kind: "forking" };
            return [{ type: "fork", destination: event.destination }];
        case "remove":
            if (!removable(chat)) return [];
            chat.phase = { kind: "removing", previous: phase };
            return [{ type: "remove" }];
        case "removed":
            if (!event.confirmed) {
                chat.phase = phase.previous;
                return record.sessionID ? [{ type: "refresh" }] : [];
            }
            chat.phase = { kind: "deleted" };
            return [{ type: "forget" }];
        case "cancel":
            if (phase.kind !== "queued" || !phase.pending.some((item) => item.id === event.id)) return [];
            chat.phase = { kind: "cancelling", pending: phase.pending };
            return [{ type: "cancel", id: event.id }];
        case "respond":
            if (phase.kind !== "running") return [];
            chat.phase = { kind: "responding" };
            return [{ type: "respond", action: event.action, permission: phase.permission }];
        case "settled":
            if (phase.kind === "sending") recover(record);
            chat.phase = { kind: "ready" };
            return phase.kind === "sending" ? [{ type: "save" }, { type: "refresh" }] : [{ type: "refresh" }];
        case "failed":
            chat.phase = { kind: "failed" };
            return [{ type: "error", message: event.message, operation: phase.kind }];
        case "recover":
            if (!editable(chat) || record.outgoing?.id !== event.id || record.draft) return [];
            recover(record);
            return [{ type: "save" }];
    }
    return [];
}

module.exports = { create, editable, removable, canContinue, step, visible, prompts };
