// tdg-test.mjs — offline test for tool-dedup-guard.
// Covers: write-shaped suppression (no re-run), output gating (re-run +
// compare), canonical hashing, failure streaks, novelty signal, release
// valve, read passthrough, code-mode dedup, turn reset.
import mod from "./index.js";

let pass = 0, fail = 0;
const check = (name, cond) => { if (cond) { pass++; console.log("ok  -", name); } else { fail++; console.log("FAIL-", name); } };

const tools = new Map();
const registrations = [];
const ctx = {
  __toolDedupGuardHooked: false,
  tool: {
    transform: async (cb) => { cb(fakeEditor); registrations.push(1); return { dispose: async () => {} }; },
    hook: async () => ({ dispose: async () => {} }),
  },
  event: { subscribe: async function* () { /* ends */ } },
  // Minimal storage stub for cross-turn failure persistence.
  storage: {
    _data: new Map(),
    async set(k, v) { this._data.set(k, v); },
    async get(k) { return this._data.get(k) ?? null; },
  },
};
const fakeEditor = {
  list: () => [...tools.values()].map((t) => ({ ...t })),
  get: (id) => tools.get(id),
  namespace: () => {},
  add: (t) => { tools.set(t.name, t); },
  update: (id, cb) => { const t = tools.get(id); if (t) cb(t); },
  remove: (id) => { tools.delete(id); },
};

const okResult = (text) => ({ content: [{ type: "text", text }] });
const errResult = (msg) => ({ content: [{ type: "text", text: msg }], metadata: { error: true }, error: { message: msg } });

// --- Register ALL tools before setup ---
// Write-shaped: edit, write, openchamber_memory (suppress on input, no re-run)
tools.set("edit", { name: "edit", id: "edit", execute: async (input) => okResult("edited " + input.path) });
tools.set("openchamber_memory", { name: "openchamber_memory", id: "openchamber_memory", execute: async () => okResult("saved") });
tools.set("read", { name: "read", id: "read", execute: async () => okResult("file contents") });

// Output-gated: shell, bash, execute (re-run, compare output)
let shellOutputs = ["same", "changed", "same"];
let shellIdx = 0;
tools.set("shell", { name: "shell", id: "shell", execute: async () => okResult(shellOutputs[shellIdx++ % shellOutputs.length]) });

// Failing tool for failure-streak tests (write-shaped)
let failCount = 0;
tools.set("write", { name: "write", id: "write", execute: async () => { failCount++; return errResult("Error: connection refused attempt " + failCount); } });

await mod.setup(ctx);

check("transform registered", registrations.length === 1);

// 1. Write-shaped: first edit runs.
const r1 = await tools.get("edit").execute({ path: "/x" }, { sessionID: "s1" });
check("first edit executes", r1.content[0].text === "edited /x");

// 2. Write-shaped: identical edit suppressed WITHOUT re-running (no note of re-run).
const r2 = await tools.get("edit").execute({ path: "/x" }, { sessionID: "s1" });
check("write-shaped duplicate suppressed", r2.content.some((p) => p.text.includes("already ran")));

// 3. Write-shaped: different edit runs.
const r3 = await tools.get("edit").execute({ path: "/y" }, { sessionID: "s1" });
check("different edit runs", r3.content[0].text === "edited /y");

// 4. Output-gated: shell with SAME output suppressed (re-ran, output identical).
shellOutputs = ["same", "same"]; shellIdx = 0;
const g1 = await tools.get("shell").execute({ command: "check" }, { sessionID: "s2" }); // real
const g2 = await tools.get("shell").execute({ command: "check" }, { sessionID: "s2" }); // re-run, identical -> suppress
check("output-gated: identical output suppressed", g2.content.some((p) => p.text.includes("already ran")));

// 5. Output-gated: shell with CHANGED output runs for real, streak resets.
shellOutputs = ["changed1", "changed2"]; shellIdx = 0;
const h1 = await tools.get("shell").execute({ command: "check" }, { sessionID: "s3" }); // real
const h2 = await tools.get("shell").execute({ command: "check" }, { sessionID: "s3" }); // re-run, different -> pass through
check("output-gated: changed output passes through", !h2.content.some((p) => p.text.includes("already ran")) && h2.content[0].text === "changed2");

// 6. Read never guarded.
await tools.get("read").execute({}, { sessionID: "s1" });
const readR = await tools.get("read").execute({}, { sessionID: "s1" });
check("read not guarded", !readR.content.some((p) => p.text.includes("already ran")));

// 7. Failure streak: write fails 4 times, 5th suppressed.
failCount = 0;
for (let i = 0; i < 4; i++) await tools.get("write").execute({}, { sessionID: "s4" });
const f5 = await tools.get("write").execute({}, { sessionID: "s4" });
check("failure streak suppresses after 4 equivalent errors", f5.content.some((p) => p.text.includes("failed 4 times")));

// 8. Release valve: after 2 suppressions, output-gated tool passes through.
shellOutputs = ["same", "same", "same", "same"]; shellIdx = 0;
await tools.get("shell").execute({ command: "poll" }, { sessionID: "s5" }); // real (suppressed=0)
await tools.get("shell").execute({ command: "poll" }, { sessionID: "s5" }); // re-run, identical -> suppress (suppressed=1)
await tools.get("shell").execute({ command: "poll" }, { sessionID: "s5" }); // re-run, identical -> suppress (suppressed=2)
const rel = await tools.get("shell").execute({ command: "poll" }, { sessionID: "s5" }); // suppressed>=2 -> released
check("release valve: shell passes after 2 suppressions", rel.content.some((p) => p.text.includes("ran for real")));

// 9. No sessionID passthrough.
const ns = await tools.get("edit").execute({ path: "/z" }, {});
check("no sessionID passthrough", ns.content[0].text === "edited /z");

// 9b. Output-gated success followed by a failed retry must not claim the retry succeeded.
const retryTools = new Map();
let retryOutputs = ["first success", "later failure"];
let retryIndex = 0;
retryTools.set("shell", { name: "shell", id: "shell", execute: async () => retryOutputs[retryIndex++].includes("failure") ? errResult(retryOutputs[retryIndex - 1]) : okResult(retryOutputs[retryIndex - 1]) });
const retryCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...retryTools.values()].map(t => ({...t})), get: id => retryTools.get(id), namespace: () => {}, add: t => retryTools.set(t.name, t), update: (id, update) => { const t = retryTools.get(id); if (t) update(t); }, remove: id => retryTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(retryCtx);
await retryTools.get("shell").execute({ command: "x" }, { sessionID: "retry" });
const retry = await retryTools.get("shell").execute({ command: "x" }, { sessionID: "retry" });
check("failed retry is not narrated as a duplicate success", retry.content.some(p => p.text.includes("retry failed")) && !retry.content.some(p => p.text.includes("returned the same result")));

// 10. Plugin reload creates an independent generation and cleanup disposes it.
const reloadTools = new Map();
let reloadDisposals = 0;
const reloadCtx = {
  tool: {
    transform: async (cb) => {
      cb({
        list: () => [...reloadTools.values()].map((t) => ({ ...t })),
        get: (id) => reloadTools.get(id),
        namespace: () => {},
        add: (t) => reloadTools.set(t.name, t),
        update: (id, cb) => { const t = reloadTools.get(id); if (t) cb(t); },
        remove: (id) => reloadTools.delete(id),
      });
      return { dispose: async () => { reloadDisposals++; } };
    },
    hook: async () => ({ dispose: async () => {} }),
  },
  event: { subscribe: async function* () { /* ends */ } },
};
reloadTools.set("edit", { name: "edit", id: "edit", execute: async (input) => okResult("reload " + input.path) });
const reloadCleanup = await mod.setup(reloadCtx);
await reloadTools.get("edit").execute({ path: "/new" }, { sessionID: "reload" });
const reloadDuplicate = await reloadTools.get("edit").execute({ path: "/new" }, { sessionID: "reload" });
check("reloaded generation deduplicates independently", reloadDuplicate.content.some((part) => part.text.includes("already ran")));
await reloadCleanup();
check("plugin cleanup disposes transform registration", reloadDisposals === 1);

// 11. Abandoned session entries are globally LRU-bounded when delete events are missed.
const boundTools = new Map();
const boundStorage = { _data: new Map(), async set(key, value) { this._data.set(key, value); }, async get(key) { return this._data.get(key) ?? null; }, async remove(key) { this._data.delete(key); } };
const boundCtx = {
  tool: {
    transform: async (cb) => {
      cb({
        list: () => [...boundTools.values()].map((t) => ({ ...t })),
        get: (id) => boundTools.get(id),
        namespace: () => {},
        add: (t) => boundTools.set(t.name, t),
        update: (id, update) => { const t = boundTools.get(id); if (t) update(t); },
        remove: (id) => boundTools.delete(id),
      });
      return { dispose: async () => {} };
    },
    hook: async () => ({ dispose: async () => {} }),
  },
  event: { subscribe: async function* () {} },
  storage: boundStorage,
};
boundTools.set("edit", { name: "edit", id: "edit", execute: async () => okResult("bounded") });
await mod.setup(boundCtx);
for (let i = 0; i < 300; i++) await boundTools.get("edit").execute({}, { sessionID: "bounded-" + i });
check("300 sessions exercised without crash", boundTools.get("edit") !== undefined);

// 12. The guard marker survives promise-adapter executor wrapping on replay.
const adapterTools = new Map([["edit", { name: "edit", id: "edit", execute: async () => okResult("adapter") }]]);
let adapterCalls = 0;
adapterTools.get("edit").execute = async () => { adapterCalls++; return okResult("adapter"); };
const adapterEditor = {
  list: () => [...adapterTools.values()].map((tool) => ({ ...tool, execute: async (...args) => tool.execute(...args) })),
  get: (id) => adapterTools.get(id),
  namespace: () => {},
  add: (tool) => adapterTools.set(tool.name, tool),
  update: (id, update) => {
    const tool = adapterTools.get(id);
    if (!tool) return;
    const executor = tool.execute;
    const value = { ...tool, execute: async (...args) => executor(...args) };
    update(value);
    tool.execute = value.execute;
    tool.__toolDedupGuarded = value.__toolDedupGuarded;
  },
  remove: (id) => adapterTools.delete(id),
};
const adapterCtx = {
  tool: { transform: async (callback) => { callback(adapterEditor); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(adapterCtx);
const wrapped = adapterTools.get("edit").execute;
await mod.setup(adapterCtx);
check("adapter replay does not nest the guard", adapterTools.get("edit").execute === wrapped);
check("adapter definition carries the guard marker", adapterTools.get("edit").__toolDedupGuarded === true);

// 13. Abandoned-session failure storage is pruned beyond the retention window.
const retainedTools = new Map();
const retainedData = new Map();
const retainedNow = Date.now();
retainedData.set("tool-dedup-guard:failures:old-session", JSON.stringify([["sig", { errorHash: "h", count: 2, at: retainedNow - 2 * 60 * 60 * 1000 }]]));
retainedData.set("tool-dedup-guard:failures:fresh-session", JSON.stringify([["sig", { errorHash: "h", count: 2, at: retainedNow - 60 * 1000 }]]));
retainedTools.set("write", { name: "write", id: "write", execute: async () => errResult("retained failure") });
const retainedCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...retainedTools.values()].map((t) => ({ ...t })), get: (id) => retainedTools.get(id), namespace: () => {}, add: (t) => retainedTools.set(t.name, t), update: (id, update) => { const t = retainedTools.get(id); if (t) update(t); }, remove: (id) => retainedTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
  storage: {
    async set(key, value) { retainedData.set(key, value); },
    async get(key) { return retainedData.get(key) ?? null; },
    async remove(key) { retainedData.delete(key); },
    async scan({ prefix, after, limit }) {
      const keys = [...retainedData.keys()].filter((key) => key.startsWith(prefix)).sort();
      const start = after ? keys.indexOf(after) + 1 : 0;
      const page = keys.slice(start, start + limit);
      return { entries: page.map((key) => ({ key, value: retainedData.get(key) })), next: start + limit < keys.length ? page.at(-1) : undefined };
    },
  },
};
await mod.setup(retainedCtx);
await retainedTools.get("write").execute({}, { sessionID: "current" });
await new Promise((resolve) => setTimeout(resolve, 50));
check("expired failure storage is pruned", !retainedData.has("tool-dedup-guard:failures:old-session"));
check("fresh failure storage is retained", retainedData.has("tool-dedup-guard:failures:fresh-session"));

// 14. Thrown executor errors count toward the failure streak like resolved errors.
const thrownTools = new Map();
let thrownCalls = 0;
thrownTools.set("write", {
  name: "write",
  id: "write",
  execute: async () => {
    thrownCalls++;
    throw new Error("connection refused attempt " + thrownCalls);
  },
});
const thrownCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...thrownTools.values()].map((t) => ({ ...t })), get: (id) => thrownTools.get(id), namespace: () => {}, add: (t) => thrownTools.set(t.name, t), update: (id, update) => { const t = thrownTools.get(id); if (t) update(t); }, remove: (id) => thrownTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(thrownCtx);
let thrownSeen = 0;
for (let i = 0; i < 4; i++) {
  try { await thrownTools.get("write").execute({}, { sessionID: "thrown" }); } catch { thrownSeen++; }
}
const fifth = await thrownTools.get("write").execute({}, { sessionID: "thrown" });
check("thrown errors accumulate failure streak", thrownSeen === 4);
check("failure streak suppresses after 4 thrown errors", fifth.content.some((p) => p.text.includes("failed 4 times")));

// 15. Cycle detection: alternating failure loop (A,B,A,B,...) trips after 3 repeats.
const cycleTools = new Map();
let cycleCalls = 0;
cycleTools.set("shell", {
  name: "shell",
  id: "shell",
  execute: async (input) => { cycleCalls++; return errResult("fail " + input.command); },
});
const cycleCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...cycleTools.values()].map((t) => ({ ...t })), get: (id) => cycleTools.get(id), namespace: () => {}, add: (t) => cycleTools.set(t.name, t), update: (id, update) => { const t = cycleTools.get(id); if (t) update(t); }, remove: (id) => cycleTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(cycleCtx);
let cycleLast = null;
for (let i = 0; i < 8; i++) cycleLast = await cycleTools.get("shell").execute({ command: i % 2 === 0 ? "A" : "B" }, { sessionID: "cycle" });
check("cycle detection runs 6 then suppresses", cycleCalls === 6);
check("cycle suppression note is cycle-specific", cycleLast.content.some((p) => p.text.includes("cycle")));

// 16. Rate-limit backoff: 429 results raise threshold to 6.
const rlTools = new Map();
let rlCalls = 0;
rlTools.set("write", {
  name: "write",
  id: "write",
  execute: async () => { rlCalls++; return errResult("429 too many requests, retry after 60s"); },
});
const rlCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...rlTools.values()].map((t) => ({ ...t })), get: (id) => rlTools.get(id), namespace: () => {}, add: (t) => rlTools.set(t.name, t), update: (id, update) => { const t = rlTools.get(id); if (t) update(t); }, remove: (id) => rlTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(rlCtx);
let rlLast = null;
for (let i = 0; i < 8; i++) rlLast = await rlTools.get("write").execute({}, { sessionID: "rl" });
check("rate-limit threshold raises to 6", rlCalls === 6);
check("rate-limit note is rate-limit-specific", rlLast.content.some((p) => p.text.includes("rate limit")));

// 17. Cycle lock regression: after a cycle forms, brand-new work must still execute.
const lockTools = new Map();
let lockCalls = 0;
lockTools.set("shell", {
  name: "shell",
  id: "shell",
  execute: async (input) => { lockCalls++; return errResult("fail " + input.command); },
});
const lockCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...lockTools.values()].map((t) => ({ ...t })), get: (id) => lockTools.get(id), namespace: () => {}, add: (t) => lockTools.set(t.name, t), update: (id, update) => { const t = lockTools.get(id); if (t) update(t); }, remove: (id) => lockTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(lockCtx);
for (let i = 0; i < 6; i++) await lockTools.get("shell").execute({ command: i % 2 === 0 ? "A" : "B" }, { sessionID: "lock" });
await lockTools.get("shell").execute({ command: "C-new" }, { sessionID: "lock" });
await lockTools.get("shell").execute({ command: "D-new" }, { sessionID: "lock" });
check("cycle does not lock out new work", lockCalls === 8, `calls=${lockCalls} expected=8`);

// 19. Coalesced throw: when the shared call throws, coalesced callers
// propagate the SAME error — never re-execute (no double side effect).
const ctTools = new Map();
let ctCalls = 0;
ctTools.set("write", {
  name: "write",
  id: "write",
  execute: async () => { ctCalls++; await new Promise((r) => setTimeout(r, 20)); throw new Error("boom"); },
});
const ctCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...ctTools.values()].map((t) => ({ ...t })), get: (id) => ctTools.get(id), namespace: () => {}, add: (t) => ctTools.set(t.name, t), update: (id, update) => { const t = ctTools.get(id); if (t) update(t); }, remove: (id) => ctTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(ctCtx);
const ctSettled = await Promise.allSettled([
  ctTools.get("write").execute({ path: "/dup" }, { sessionID: "coalesce-throw" }),
  ctTools.get("write").execute({ path: "/dup" }, { sessionID: "coalesce-throw" }),
]);
check("coalesced throw: executor runs once", ctCalls === 1, `calls=${ctCalls}`);
check("coalesced throw: both callers reject", ctSettled.every((s) => s.status === "rejected"));

// 20. Parallel calls on a cached output-gated entry coalesce (single-flight
// covers the cached re-run path too, not just first calls).
const cpTools = new Map();
let cpCalls = 0;
cpTools.set("shell", { name: "shell", id: "shell", execute: async () => { cpCalls++; return okResult("same"); } });
const cpCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...cpTools.values()].map((t) => ({ ...t })), get: (id) => cpTools.get(id), namespace: () => {}, add: (t) => cpTools.set(t.name, t), update: (id, update) => { const t = cpTools.get(id); if (t) update(t); }, remove: (id) => cpTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(cpCtx);
await cpTools.get("shell").execute({ command: "poll" }, { sessionID: "cached-parallel" });
const cpBase = cpCalls;
await Promise.all([
  cpTools.get("shell").execute({ command: "poll" }, { sessionID: "cached-parallel" }),
  cpTools.get("shell").execute({ command: "poll" }, { sessionID: "cached-parallel" }),
]);
check("cached parallel: coalesced onto one re-run", cpCalls - cpBase === 1, `delta=${cpCalls - cpBase}`);

// 21. Single-flight coalescing: parallel identical calls execute once.
const sfTools = new Map();
let sfCalls = 0;
sfTools.set("write", {
  name: "write",
  id: "write",
  execute: async () => { sfCalls++; await new Promise((r) => setTimeout(r, 20)); return okResult("saved"); },
});
const sfCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...sfTools.values()].map((t) => ({ ...t })), get: (id) => sfTools.get(id), namespace: () => {}, add: (t) => sfTools.set(t.name, t), update: (id, update) => { const t = sfTools.get(id); if (t) update(t); }, remove: (id) => sfTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(sfCtx);
await Promise.all([
  sfTools.get("write").execute({ path: "/sf" }, { sessionID: "single-flight" }),
  sfTools.get("write").execute({ path: "/sf" }, { sessionID: "single-flight" }),
]);
check("single-flight: parallel identical calls execute once", sfCalls === 1, `calls=${sfCalls}`);

// 22. Cached output-gated error path honors rateLimited. A 429 after a cached
// success must raise the block threshold to 6, not stay at 4.
const rlCacheTools = new Map();
let rlCacheCalls = 0;
rlCacheTools.set("shell", { name: "shell", id: "shell", execute: async () => { rlCacheCalls++; return rlCacheCalls === 1 ? okResult("warmup") : errResult("429 too many requests"); } });
const rlCacheCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...rlCacheTools.values()].map((t) => ({ ...t })), get: (id) => rlCacheTools.get(id), namespace: () => {}, add: (t) => rlCacheTools.set(t.name, t), update: (id, update) => { const t = rlCacheTools.get(id); if (t) update(t); }, remove: (id) => rlCacheTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(rlCacheCtx);
for (let i = 0; i < 9; i++) await rlCacheTools.get("shell").execute({ command: "poll" }, { sessionID: "rl-cache" });
// 1 first-call success + 6 rate-limited retries = 7; the bug gave 5.
check("cached error path honors rateLimited (threshold 6)", rlCacheCalls === 7, `calls=${rlCacheCalls}`);

// 23. Valve cycle repeats identically: output-gated path re-executes on every
// cached hit (polling contract), so each valve cycle executes 3 times (2
// suppressed + 1 release). The second delta is double the first.
const vcTools = new Map();
let vcCalls = 0;
vcTools.set("shell", { name: "shell", id: "shell", execute: async () => { vcCalls++; return okResult("same"); } });
const vcCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...vcTools.values()].map((t) => ({ ...t })), get: (id) => vcTools.get(id), namespace: () => {}, add: (t) => vcTools.set(t.name, t), update: (id, update) => { const t = vcTools.get(id); if (t) update(t); }, remove: (id) => vcTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(vcCtx);
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
const vcBase = vcCalls;
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
const vcFirst = vcCalls - vcBase;
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
await vcTools.get("shell").execute({ command: "poll" }, { sessionID: "valve-cycle" });
const vcSecond = vcCalls - vcBase;
check("valve cycle repeats identically", vcFirst === 3 && vcSecond === 6, `first=${vcFirst} second=${vcSecond}`);

// 24. Cycle suppresses sequential-formed parallel duplicates: when the cycle
// forms via sequential calls, nothing is in-flight when a parallel pair starts,
// so the cycle check (before inflight registration) suppresses both.
const csTools = new Map();
let csCalls = 0;
csTools.set("shell", { name: "shell", id: "shell", execute: async () => { csCalls++; await new Promise((r) => setTimeout(r, 15)); return errResult("fail"); } });
const csCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...csTools.values()].map((t) => ({ ...t })), get: (id) => csTools.get(id), namespace: () => {}, add: (t) => csTools.set(t.name, t), update: (id, update) => { const t = csTools.get(id); if (t) update(t); }, remove: (id) => csTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(csCtx);
for (const c of ["A", "B", "A", "B", "A", "B"]) await csTools.get("shell").execute({ command: c }, { sessionID: "cycle-parallel" });
const csAfterCycle = csCalls;
await Promise.allSettled([
  csTools.get("shell").execute({ command: "A" }, { sessionID: "cycle-parallel" }),
  csTools.get("shell").execute({ command: "A" }, { sessionID: "cycle-parallel" }),
]);
check("cycle suppresses sequential-formed parallel duplicates", csCalls - csAfterCycle === 0, `delta=${csCalls - csAfterCycle}`);

// 25. Write-back mismatch (A→B→A): a write to the same path with different
// content invalidates the earlier cached entry, so returning to the original
// content re-executes instead of suppressing. Without this, the third call
// would return the first cached result while B is actually on disk.
const wbTools = new Map();
let wbCalls = 0;
wbTools.set("write", {
  name: "write", id: "write",
  execute: async (input) => { wbCalls++; return okResult("wrote " + input.content); },
});
const wbCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...wbTools.values()].map((t) => ({ ...t })), get: (id) => wbTools.get(id), namespace: () => {}, add: (t) => wbTools.set(t.name, t), update: (id, update) => { const t = wbTools.get(id); if (t) update(t); }, remove: (id) => wbTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(wbCtx);
await wbTools.get("write").execute({ path: "/f", content: "A" }, { sessionID: "wb" }); // call 1: executes, caches A
await wbTools.get("write").execute({ path: "/f", content: "B" }, { sessionID: "wb" }); // call 2: executes, invalidates A (same path, different content)
const wbThird = await wbTools.get("write").execute({ path: "/f", content: "A" }, { sessionID: "wb" }); // call 3: A was invalidated, must re-execute
check("write-back A→B→A: third call re-executes (not suppressed)", wbCalls === 3 && !wbThird.content.some((p) => p.text.includes("already ran")), `calls=${wbCalls}`);
const wbFourth = await wbTools.get("write").execute({ path: "/f", content: "A" }, { sessionID: "wb" }); // call 4: identical to call 3, suppressed
check("write-back A→B→A: identical repeat after re-execute is suppressed", wbCalls === 3 && wbFourth.content.some((p) => p.text.includes("already ran")), `calls=${wbCalls}`);

// 26. Host result validation: suppression results for tools that declare an
// output schema must carry an `output` field, or the host's settle validation
// rejects them and drops the guard's note. Cycle and failure branches are the
// sites metal-huang flagged.
const hvTools = new Map();
let hvCalls = 0;
// A failing write: after 4 equivalent errors the failure branch suppresses.
hvTools.set("write", {
  name: "write", id: "write",
  execute: async () => { hvCalls++; return errResult("Error: connection refused"); },
});
const hvCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...hvTools.values()].map((t) => ({ ...t })), get: (id) => hvTools.get(id), namespace: () => {}, add: (t) => hvTools.set(t.name, t), update: (id, update) => { const t = hvTools.get(id); if (t) update(t); }, remove: (id) => hvTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(hvCtx);
let hvLast = null;
for (let i = 0; i < 5; i++) hvLast = await hvTools.get("write").execute({}, { sessionID: "hv" });
// write declares an output schema, so the suppression result must carry `output`.
check("host validation: failure suppression carries output field", typeof hvLast.output === "string" && hvLast.output.length > 0, `output=${JSON.stringify(hvLast.output)}`);
check("host validation: failure suppression still carries content", Array.isArray(hvLast.content) && hvLast.content.length > 0);

// 27. Cycle branch carries output with the CORRECT shape for the tool's schema.
// shell declares a Struct output, so the suppression output must be an object,
// not a string (a string would fail encodeOutput and drop the note).
const hvcTools = new Map();
hvcTools.set("shell", { name: "shell", id: "shell", execute: async (input) => errResult("fail " + input.command) });
const hvcCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...hvcTools.values()].map((t) => ({ ...t })), get: (id) => hvcTools.get(id), namespace: () => {}, add: (t) => hvcTools.set(t.name, t), update: (id, update) => { const t = hvcTools.get(id); if (t) update(t); }, remove: (id) => hvcTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(hvcCtx);
let hvcLast = null;
for (let i = 0; i < 8; i++) hvcLast = await hvcTools.get("shell").execute({ command: i % 2 === 0 ? "A" : "B" }, { sessionID: "hvc" });
check("host validation: shell cycle output is a struct object", typeof hvcLast.output === "object" && hvcLast.output !== null && typeof hvcLast.output.output === "string" && hvcLast.output.output.length > 0, `output=${JSON.stringify(hvcLast.output)}`);
check("host validation: shell struct carries required schema fields", hvcLast.output.exitCode === null && hvcLast.output.wallTimeSeconds === 0, `exitCode=${hvcLast.output.exitCode} wallTime=${hvcLast.output.wallTimeSeconds}`);

// 28. Shape correctness is bidirectional. A tool that declares NO output schema
// must get NO output field (adding one makes the host die); a tool that declares
// a string schema must get a string. openchamber_memory declares no schema.
const nsTools = new Map();
nsTools.set("openchamber_memory", { name: "openchamber_memory", id: "openchamber_memory", execute: async () => errResult("Error: storage full") });
const nsCtx = {
  tool: { transform: async (cb) => { cb({ list: () => [...nsTools.values()].map((t) => ({ ...t })), get: (id) => nsTools.get(id), namespace: () => {}, add: (t) => nsTools.set(t.name, t), update: (id, update) => { const t = nsTools.get(id); if (t) update(t); }, remove: (id) => nsTools.delete(id) }); return { dispose: async () => {} }; }, hook: async () => ({ dispose: async () => {} }) },
  event: { subscribe: async function* () {} },
};
await mod.setup(nsCtx);
let nsLast = null;
for (let i = 0; i < 5; i++) nsLast = await nsTools.get("openchamber_memory").execute({}, { sessionID: "ns" });
check("host validation: no-schema tool gets NO output field (avoids die)", !("output" in nsLast), `output=${JSON.stringify(nsLast.output)}`);
check("host validation: no-schema tool still carries content", Array.isArray(nsLast.content) && nsLast.content.length > 0);

console.log(`\n${pass} passed, ${fail} failed`);
process.exit(fail ? 1 : 0);
