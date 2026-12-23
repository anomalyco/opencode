// Lazily loaded controller for the browser address bar: editing state machine, inline completion
// selection, history-search effects, per-tab report epochs, and typed-navigation tracking. Keeping
// these cold handlers out of `init.js` avoids parsing them until a tab updates or the address bar
// is interacted with.

let _address = null;
function getAddress() {
    return _address || (_address = require("./address.js"));
}

const ADDRESS_NEW_TAB_ID = "__new_tab__";
const ADDRESS_HISTORY_ANSWER = 8;
const ADDRESS_BLANK_EPOCH = Object.freeze({ url: "", loading: false, settled: 0, followed: 0, rejected: 0, moved: 0 });

function utf8ByteLen(s) {
    let n = 0;
    for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        if (c < 0x80) {
            n += 1;
        } else if (c < 0x800) {
            n += 2;
        } else if (c >= 0xd800 && c <= 0xdbff) {
            n += 4;
            i += 1;
        } else {
            n += 3;
        }
    }
    return n;
}

function codepointLen(s) {
    let n = 0;
    for (const _ of s) {
        n += 1;
    }
    return n;
}

function create(deps) {
    const {
        Browser,
        editor,
        visits,
        forgetVisit,
        ensureAdopted,
        pageUrl,
        refresh,
    } = deps;

    let state = { asked: 0, edit: { status: "rest" }, holds: {} };
    const epochs = {};
    const typedNavs = {};
    let syncingEditor = false;
    let newTabTarget = { sessionId: null, pane: null };
    let lastEditorField = "";
    let editorFocused = false;

    // Page `tab`'s report counts, folded with what it reports now.
    function epoch(tab) {
        const e = getAddress().fold(epochs[tab.Id], pageUrl(tab), tab.Loading(), tab.Rejected());
        epochs[tab.Id] = e;
        return e;
    }

    function setEditorText(text) {
        lastEditorField = text;
        syncingEditor = true;
        editor.SetText(text);
        syncingEditor = false;
    }

    // Select the whole address backward (`anchor = #text, focus = 0`) so Rune's single-line
    // horizontal scroll keeps the caret at byte 0 and shows the beginning of a long URL.
    function selectAllAddress() {
        const text = editor.Text();
        if (text === "") {
            editor.SelectAll();
            return;
        }
        syncingEditor = true;
        editor.SetSelection(utf8ByteLen(text), 0);
        syncingEditor = false;
    }

    function editingNewTab() {
        const e = state.edit;
        return e.status === "editing" && e.tab === ADDRESS_NEW_TAB_ID;
    }

    function editing() {
        const e = state.edit;
        return (e.status === "editing" && e.tab !== ADDRESS_NEW_TAB_ID) ? Browser.Get(e.tab) : null;
    }

    function editingEpoch() {
        if (editingNewTab()) {
            return [ADDRESS_NEW_TAB_ID, ADDRESS_BLANK_EPOCH];
        }
        const tab = editing();
        if (tab != null) {
            return [tab.Id, epoch(tab)];
        }
        return [null, null];
    }

    function run(effects) {
        for (const effect of effects) {
            if (effect.type === "select") {
                selectAllAddress();
            } else if (effect.type === "select-completion") {
                const [editId, editEp] = editingEpoch();
                if (editId != null && editEp != null && typeof Browser.SetAddressSelection === "function") {
                    const bar = getAddress().view(state, editId, editEp, visits());
                    if (bar.completion !== "") {
                        syncingEditor = true;
                        const fieldLen = utf8ByteLen(bar.field);
                        Browser.SetAddressSelection(fieldLen, fieldLen - utf8ByteLen(bar.completion));
                        syncingEditor = false;
                    }
                }
            } else if (effect.type === "blur") {
                editor.Blur();
            } else if (effect.type === "prepare") {
                ensureAdopted();
                if (typeof Browser.HistoryPrepare === "function") {
                    Browser.HistoryPrepare();
                }
            } else if (effect.type === "set-text") {
                setEditorText(effect.text);
            } else if (effect.type === "ask") {
                ensureAdopted();
                let pages = [];
                if (typeof Browser.HistorySearch === "function") {
                    const raw = Browser.HistorySearch(effect.query, ADDRESS_HISTORY_ANSWER);
                    if (Array.isArray(raw)) {
                        pages = raw;
                    }
                }
                dispatch({ type: "answered", attempt: effect.attempt, pages, visits: visits() });
            } else if (effect.type === "forget") {
                if (typeof Browser.HistoryForget === "function") {
                    Browser.HistoryForget(effect.url);
                }
                forgetVisit(effect.url);
            } else if (effect.type === "navigate") {
                if (effect.tab === ADDRESS_NEW_TAB_ID) {
                    const targetSid = newTabTarget.sessionId;
                    const targetPane = newTabTarget.pane;
                    const navUrl = effect.url;
                    const wasTyped = effect.typed;
                    task.spawn(async () => {
                        const openOpts = { url: navUrl };
                        if (targetSid != null) openOpts.sessionId = targetSid;
                        if (targetPane != null) openOpts.pane = targetPane;
                        const opened = await Browser.OpenAsync(openOpts);
                        if (opened != null && wasTyped) {
                            typedNavs[opened.Id] = navUrl;
                        }
                    });
                } else {
                    const tab = Browser.Get(effect.tab);
                    if (tab != null) {
                        if (effect.typed) {
                            typedNavs[effect.tab] = effect.url;
                        }
                        tab.Navigate(effect.url);
                    }
                }
            }
        }
    }

    function dispatch(event) {
        const addr = getAddress();
        const [nextState, effects] = addr.step(state, event);
        state = nextState;
        const [editId, editEp] = editingEpoch();
        if (editId != null && editEp != null) {
            const bar = addr.view(state, editId, editEp, visits());
            if (editor.Text() !== bar.field) {
                setEditorText(bar.field);
            } else {
                lastEditorField = bar.field;
            }
        }
        run(effects);
        refresh();
    }

    // Puts the side panel New tab's address bar into editing mode.
    function editNewTab(sid, pane) {
        newTabTarget = { sessionId: sid ?? null, pane: pane ?? null };
        Browser.Prepare();
        const already = state.edit.status === "editing" && state.edit.tab === ADDRESS_NEW_TAB_ID;
        const [nextState, effects] = getAddress().step(state, { type: "focused", tab: ADDRESS_NEW_TAB_ID, epoch: ADDRESS_BLANK_EPOCH });
        state = nextState;
        const e = state.edit;
        if (!already && e.status === "editing") {
            setEditorText(e.text);
        }
        editor.Focus();
        if (already) {
            selectAllAddress();
        }
        run(effects);
        refresh();
    }

    // Puts page `tab`'s address in the field and the keyboard there, the whole address selected.
    function edit(tab) {
        const already = state.edit.status === "editing" && state.edit.tab === tab.Id;
        const [nextState, effects] = getAddress().step(state, { type: "focused", tab: tab.Id, epoch: epoch(tab) });
        state = nextState;
        const e = state.edit;
        if (!already && e.status === "editing") {
            setEditorText(e.text);
        }
        editor.Focus();
        if (already) {
            selectAllAddress();
        }
        run(effects);
        refresh();
    }

    return {
        getState: () => state,
        epoch,
        peekEpoch: (id) => epochs[id],
        followTab: (id, curEpoch) => {
            if (state.edit.status === "editing" && state.edit.tab === id && !state.edit.typed) {
                dispatch({ type: "page.followed", tab: id, epoch: curEpoch });
            }
        },
        takeTypedNav: (id) => {
            const typedTarget = typedNavs[id];
            delete typedNavs[id];
            return typedTarget;
        },
        deleteTab: (id) => {
            delete epochs[id];
            delete typedNavs[id];
        },
        dispatch,
        edit,
        editNewTab,
        onFocusChanged: (focused) => {
            editorFocused = focused;
            if (!focused) {
                task.delay(0.12, () => {
                    if (!editorFocused && state.edit.status !== "rest") {
                        dispatch({ type: "blurred" });
                    }
                });
            }
        },
        onChanged: (value) => {
            if (syncingEditor) {
                return;
            }
            const e = state.edit;
            if (e.status !== "editing" || value === lastEditorField) {
                return;
            }
            const sel = typeof Browser.AddressSelection === "function" ? Browser.AddressSelection() : null;
            const atEnd = sel == null || (!sel.composing && sel.start === sel.len && sel.end === sel.len);
            const pasted = sel != null && sel.pasted === true;
            const prevTyped = e.typed ? e.text : "";
            const deletedCompletion = lastEditorField !== e.text && value === e.text;
            const prevLen = codepointLen(prevTyped);
            const curLen = codepointLen(value);
            const singleAppend = curLen === prevLen + 1 && value.startsWith(prevTyped);
            const deleting = deletedCompletion || pasted || !singleAppend || !atEnd;
            lastEditorField = value;
            dispatch({ type: "input", value, deleting, visits: visits() });
        },
        onSelectionChanged: (sel) => {
            if (syncingEditor || sel == null || typeof sel !== "object" || sel.focused !== true) {
                return;
            }
            const [editId, editEp] = editingEpoch();
            if (editId == null || editEp == null) {
                return;
            }
            const bar = getAddress().view(state, editId, editEp, visits());
            if (!bar.completing) {
                return;
            }
            const value = editor.Text();
            if (value !== bar.field || sel.len !== utf8ByteLen(value)) {
                return;
            }
            if (!sel.composing && sel.start === utf8ByteLen(bar.field) - utf8ByteLen(bar.completion) && sel.end === sel.len) {
                return;
            }
            dispatch({
                type: "input",
                value,
                deleting: Boolean(sel.composing) || !(sel.start === sel.len && sel.end === sel.len),
                visits: visits(),
            });
        },
        onSubmitted: () => {
            const [editId, editEp] = editingEpoch();
            if (editId != null && editEp != null) {
                dispatch({ type: "submitted", tab: editId, epoch: editEp, visits: visits() });
            }
        },
        onKeyPressed: (key) => {
            const [editId, editEp] = editingEpoch();
            if (editId != null && editEp != null) {
                dispatch({ type: "key", key, epoch: editEp, visits: visits() });
            }
        },
    };
}

module.exports = { create };
