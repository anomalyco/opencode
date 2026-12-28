// Lazily loaded controller for Find in page (`find.js`, matching `page-find.ts`). Keeping these
// cold handlers out of `init.js` avoids parsing them until the user opens Find.

let _find = null;
function getFind() {
    return _find || (_find = require("./find.js"));
}

const CLOSED_FIND = Object.freeze({ status: "closed", query: "" });

function create(deps) {
    const {
        Browser,
        findEditor,
        refresh,
    } = deps;

    const findStates = {};
    let activeFindTab = null;
    let findSeq = 0;

    function getFindState(tabId) {
        return findStates[tabId] || CLOSED_FIND;
    }

    function runFind(tab, query, forward, findNext) {
        if (typeof tab.Find === "function") {
            tab.Find(query, forward, findNext);
        }
    }

    function stopFind(tab) {
        if (typeof tab.StopFinding === "function") {
            tab.StopFinding(true);
        }
    }

    function open(tab) {
        const cur = getFindState(tab.Id);
        const wasOpen = cur.status !== "closed";
        const next = getFind().step(cur, { type: "open" });
        findStates[tab.Id] = next;
        activeFindTab = tab.Id;
        if (findEditor.Text() !== next.query) {
            findEditor.SetText(next.query);
        }
        findEditor.Focus();
        findEditor.SelectAll();
        if (!wasOpen && next.query !== "") {
            findSeq += 1;
            // CEF's `Find` forwards `findNext` to Chromium's `FindTabHelper::StartFinding(..., find_match)`,
            // so `true` selects match #1 on a fresh search and advances on repeats.
            runFind(tab, next.query, true, true);
        }
        refresh();
    }

    function close(tab, restoreFocus) {
        findSeq += 1;
        findStates[tab.Id] = getFind().step(getFindState(tab.Id), { type: "close" });
        if (activeFindTab === tab.Id) {
            activeFindTab = null;
        }
        stopFind(tab);
        findEditor.Blur();
        if (restoreFocus !== false) {
            if (typeof tab.Focus === "function") {
                tab.Focus();
            }
        }
        refresh();
    }

    function step(tab, forward) {
        findSeq += 1;
        const cur = getFindState(tab.Id);
        if (cur.query === "") {
            return;
        }
        if (cur.status === "closed") {
            const opened = getFind().step(cur, { type: "open" });
            findStates[tab.Id] = opened;
            activeFindTab = tab.Id;
            if (findEditor.Text() !== opened.query) {
                findEditor.SetText(opened.query);
            }
            findEditor.Focus();
            findEditor.SelectAll();
            refresh();
        }
        runFind(tab, cur.query, forward, true);
    }

    return {
        open,
        close,
        step,
        view: (tab) => {
            const cur = getFindState(tab.Id);
            if (cur.status === "closed") {
                return null;
            }
            const v = getFind().view(cur);
            if (v == null) {
                return null;
            }
            if (v.query !== "" && typeof tab.FindResult === "function") {
                const res = tab.FindResult();
                if (res != null && typeof res === "object" && (res.query == null || res.query === v.query) && typeof res.active === "number" && typeof res.total === "number") {
                    return { query: v.query, result: { active: res.active, total: res.total } };
                }
            }
            return v;
        },
        deleteTab: (id) => {
            delete findStates[id];
            if (activeFindTab === id) {
                activeFindTab = null;
            }
        },
        onNavigate: (id, tab) => {
            if (findStates[id] != null && findStates[id].status !== "closed") {
                close(tab, false);
            }
        },
        onChanged: (value) => {
            const tabId = activeFindTab;
            if (tabId == null) {
                return;
            }
            const cur = getFindState(tabId);
            if (cur.status === "closed" || cur.query === value) {
                return;
            }
            findSeq += 1;
            const seq = findSeq;
            findStates[tabId] = getFind().step(cur, { type: "query", query: value });
            const tab = Browser.Get(tabId);
            if (tab != null) {
                if (value === "") {
                    stopFind(tab);
                } else {
                    task.delay(0.12, () => {
                        if (findSeq !== seq || activeFindTab !== tabId) {
                            return;
                        }
                        const live = Browser.Get(tabId);
                        const st = getFindState(tabId);
                        if (live != null && st.status !== "closed" && st.query === value) {
                            runFind(live, value, true, true);
                        }
                    });
                }
            }
            refresh();
        },
        onSubmitted: () => {
            const tabId = activeFindTab;
            if (tabId == null) {
                return;
            }
            const tab = Browser.Get(tabId);
            if (tab != null) {
                step(tab, true);
            }
        },
        onKeyPressed: (key) => {
            if (activeFindTab == null) {
                return;
            }
            const tab = Browser.Get(activeFindTab);
            if (tab == null) {
                return;
            }
            if (key === "Escape") {
                close(tab, true);
            } else if (key === "Shift+Enter") {
                step(tab, false);
            }
        },
    };
}

module.exports = { create };
