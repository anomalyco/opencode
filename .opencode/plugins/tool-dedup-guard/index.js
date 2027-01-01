// tool-dedup-guard — stops within-turn tool-call repetition loops.
//
// Portions derived from opencode-doom-loop-detector v0.4.0 by metal-huang
// (MIT License). The adapted helpers are canonical(), normalizeVolatile(),
// SEPARATOR, lruSet(), and addKnownLine(); the full MIT notice is in
// README.md under "Attribution". Adapted (not copied verbatim): they were
// re-expressed in plain JS without the Effect/SDK types the package imports.
//
// Root cause: Qwen4's known loop trait (stray-token self-reinforcement, see
// memory "Qwen4 loops") re-issues the SAME tool call generation after
// generation inside one turn. Observed 2026-12-31:
// 10 byte-identical memory.save calls across 10 DIFFERENT messageIDs, all in
// one user turn; 46 exact duplicates total. presencePenalty only penalizes
// tokens within one generation; it cannot see across turns. phantom-guard
// fixes fabricated pseudo-calls after compaction; this fixes a different
// pattern: REAL structured calls repeated verbatim.
//
// Techniques adopted from opencode-doom-loop-detector@0.4.0 (metal-huang),
// probed and compared 2026-12-31 — the package itself was NOT installed
// because its Effect/SDK imports do not resolve in this container:
//
// 1. Canonical input hashing (detector.ts `canonical`): recursively sorted
//    keys, so semantically identical inputs with different key order hash
//    identically. Raw JSON.stringify would miss those.
// 2. Output-identity gating (detector.ts Signal A): a repeat only counts when
//    the OUTPUT is identical too. Same input with changed output (a poll that
//    observes new state, a read after an edit) runs for real and RESETS the
//    streak — productive loops never accumulate. Suppression requires both
//    input and output identity.
// 3. Output-novelty signal (detector.ts Signal B, non-blocking adaptation):
//    outputs that add no new line-level information (fewer than 2 new lines
//    and under 50% novel) increment a per-session streak; at 3 the result
//    carries a note asking what new information the next call expects.
//    Productive output resets the streak. Never blocks.
// 4. Failure-streak detection (detector.ts Signal C): repeated identical
//    FAILURES are counted per signature with volatile-token normalization
//    (ids, durations, timestamps, numbers collapse to placeholders). At 4
//    equivalent failures the call is suppressed with a change-approach note.
//    A success of the same signature resets the streak.
// 5. Cross-turn failure memory: failure streaks persist to plugin storage
//    keyed by session, so a server restart does not zero them. Best-effort:
//    storage failures are swallowed; in-memory counting still works.
// 6. Release valve for shell (addresses the polling seam): shell is the tool
//    where an identical repeat can be legitimate (wait-and-recheck). After 2
//    suppressions of the same shell signature the call passes through with a
//    note so polling can observe fresh state. Write-shaped tools suppress
//    unboundedly — an identical repeat there is almost always a loop.
// 7. Cycle detection (RunGuard pattern): alternating loops (A,B,A,B,...) slip
//    past the length-1 failure streak. A sliding window tracks recent call
//    signatures; when a cycle of length L (2-8) has repeated 3+ times in a
//    row at the tail, the next call is suppressed. Only trips on genuine
//    repetition — a single A,B,A,B is legitimate multi-step work.
// 8. Rate-limit backoff (SupraWall pattern): a 429/503 or retry_after result
//    bumps the failure threshold, because the server window must expire
//    before a retry can succeed. Counting to the normal threshold wastes the
//    window; the note tells the model to wait.
//
// Why session-keyed, not messageID-keyed: the duplicates span multiple
// assistant messages inside one turn (each generation gets a fresh messageID).
// Success caches are cleared when a turn starts (session.execution.started);
// failure memory deliberately SURVIVES turn boundaries (adopted from Signal
// C's cross-turn window) and is bounded by TTL and the signature cap.
//
// Mechanism: opencode 2.6.7 core (Tool.execute) runs every tool through its
// registered executor, so a transform-time wrap observes both shapes:
//   - direct calls: event.tool = the tool name
//   - code-mode calls: event.tool = "execute" with { code } inside input
// Core's execute.before hook can only mutate tool/input, not skip execution,
// so dedup lives in the executor wrapper:
//   1. first call with a given signature -> run, cache result + output hash
//   2. identical repeat, identical output -> cached result + prose note
//   3. identical input, changed output -> run for real, reset the streak
// The notes are deliberately prose without identifier-call shapes, so the
// model cannot imitate them as pseudo-calls (phantom-guard's lesson).
//
// Read-only tools (read, glob, grep...) are never guarded: no side effects,
// re-reading is legitimate. Writes, execute, shell, and tool calls are
// guarded. A guard failure must never break the call: every wrapper body is
// try/caught and falls through to the real executor.

const GUARDED_TOOLS = new Set([
  "edit", "write", "execute", "shell", "bash",
  "openchamber",
  "subagent", "task",
]);

// Which tools declare an output schema, and the SHAPE of that schema. The
// host's settle validation requires a result to carry `output` when the tool
// declares a schema, and encodeOutput rejects a value that does not match the
// schema. A string output is valid only for string schemas; a Struct schema
// (shell) needs an object. Getting the shape wrong loses the guard's note or
// makes the host reject the result.
//   "string" — Schema.String (write, edit): output is a plain string.
//   "struct" — Schema.Struct (shell): output must be an object.
//   "json"   — empty/any schema (execute): any JSON value is accepted.
const OUTPUT_SHAPES = new Map([
  ["write", "string"],
  ["edit", "string"],
  ["shell", "struct"],
  ["execute", "json"],
  ["subagent", "struct"],
]);

// Write-shaped tools whose side effect modifies state identified by a path or
// target. When a different input writes the same target, any cached entry for
// that target becomes stale and must be invalidated. This closes the A→B→A
// write-back mismatch: without invalidation, the third call (back to A) would
// return the first cached result even though B is actually on disk.
const WRITE_TOOLS = new Set(["edit", "write"]);

// Extract the target (file path) a write/edit call modifies, or null for
// tools/inputs without a path. Tolerant: a missing or non-string path yields
// null, and a tool not in WRITE_TOOLS yields null (no tracking needed).
const targetOf = (toolName, input) => {
  if (!WRITE_TOOLS.has(toolName) || !input || typeof input !== "object") return null;
  const path = input.path ?? input.filePath ?? input.file ?? input.target;
  return typeof path === "string" && path.length > 0 ? path : null;
};

// Invalidate cached successes for a target written by a different key. When
// a write/edit to path P succeeds with key K2, any cached entry for P written
// by a different key K1 becomes stale: the disk state is now K2's content, so
// a later repeat of K1 must re-execute, not return K1's cached result. This
// closes the A→B→A write-back mismatch. Bounded: the targets map holds one
// entry per path per session, evicted with the session.
const invalidateTarget = (entry, target, exceptKey) => {
  if (!entry.targets || !target) return;
  for (const [k, v] of entry.successes) {
    if (k === exceptKey) continue;
    if (entry.targets.get(k) === target) entry.successes.delete(k);
  }
};

// Namespaced tools whose effective id starts with one of these prefixes.
const GUARDED_PREFIXES = ["openchamber_", "opencode_"];

const guarded = (name) =>
  GUARDED_TOOLS.has(name) || GUARDED_PREFIXES.some((p) => name.startsWith(p));

// Tools where an identical repeat may be legitimate polling: after
// SHELL_RELEASE_AFTER suppressions the call passes through with a note.
const RELEASE_VALVE_TOOLS = new Set(["shell", "bash"]);
const SHELL_RELEASE_AFTER = 2;

// Output-gated tools: the call RUNS and its output is compared. Identical
// output suppresses (return cached + note); changed output is productive and
// resets the streak. This is the doom-loop detector's Signal A contract,
// adapted: for these tools the OUTPUT carries the information (a poll
// observing state), so re-running to check is legitimate.
const OUTPUT_GATED_TOOLS = new Set(["shell", "bash", "execute"]);

// Write-shaped tools suppress on INPUT identity alone — no re-execution.
// The side effect is the point: an identical memory.save or edit must not
// run twice (the +13 case). Output comparison would defeat the purpose.

// Failure-streak threshold (adopted from Signal C's warn level): at this many
// equivalent failures the call is suppressed with a change-approach note.
const FAILURE_BLOCK = 4;

// Cycle detection (RunGuard pattern): a sliding window of recent call
// signatures. A cycle of length L (2-8) that has repeated CYCLE_REPEATS times
// in a row at the tail trips the guard. Only genuine repetition trips it — a
// single A,B,A,B is legitimate multi-step work, so L>=2 requires the full
// cycle to repeat.
const CYCLE_WINDOW = 32;
const CYCLE_REPEATS = 3;
const CYCLE_MAX_LEN = 8;

// Rate-limit backoff (SupraWall pattern): a 429/503 or retry_after result
// means the server window must expire before a retry can succeed. The failure
// threshold is raised for these signatures so we don't burn the window.
const RATE_LIMIT_BLOCK = 6;

// Output-novelty threshold (non-blocking adaptation of Signal B's warn level):
// at this many consecutive no-information outputs the result carries a note.
const NOVELTY_NOTE = 3;

// Per-session cap on tracked signatures, bounding memory like the detector's
// LRU. Eviction is miss-direction only (a dropped signature restarts its
// streak), never a false suppression.
const SIGNATURE_LIMIT = 512;

// Session cap: delete events can be missed, so abandoned session entries need
// a global bound even when no later call revisits them. Eviction is
// miss-direction: dropping an old cache can only cause a repeat to run again.
const SESSION_LIMIT = 256;

// Known-line store bound for the novelty signal (detector uses 10k; we bound
// smaller since our notes are advisory, not blocking).
const LINE_LIMIT = 2048;
// Outputs with fewer meaningful lines are exempt from novelty accounting
// (one-line receipts never streak — detector's B_MIN_LINES).
const NOVELTY_MIN_LINES = 3;

const SEPARATOR = /^[-=_*~ ]{3,}$/;

// Does the tail of the window show a cycle of length L (2-8) whose members
// were ALL failures, repeated at least CYCLE_REPEATS times, AND does the
// incoming call belong to that cycle? Returns the cycle length, or 0 for no
// cycle. Scope decision: cycles of identical successes are already caught by
// output gating; cycles of changing successes are productive (Signal A
// contract). What neither catches is an alternating failure loop — A fails,
// B fails, A fails, B fails — where each signature's own streak never reaches
// the threshold. Only genuine repetition trips it; a single occurrence of any
// pattern is legitimate work. The incoming-key check prevents the lock bug:
// once a cycle forms, brand-new work (a key outside the cycle) must still
// execute, or the guard permanently suppresses everything after the cycle.
const detectCycle = (window, incomingKey) => {
  const n = window.length;
  // L starts at 2: same-signature repeats are the failure streak's job; the
  // cycle detector exists for alternating loops (A,B,A,B) that the streak
  // never catches. A single occurrence of any pattern is legitimate work.
  for (let L = 2; L <= CYCLE_MAX_LEN && L * CYCLE_REPEATS <= n; L++) {
    const need = L * CYCLE_REPEATS;
    const tail = window.slice(n - need);
    let ok = true;
    for (let i = 0; i < need; i++) {
      if (!tail[i].error || tail[i].key !== tail[i % L].key) { ok = false; break; }
    }
    // Require at least 2 distinct keys: if all keys are identical, this is
    // just repetition and the failure streak handles it. The cycle detector
    // exists for genuinely alternating patterns.
    if (ok) {
      const members = tail.slice(0, L).map((e) => e.key);
      const distinct = new Set(members);
      // Only suppress when the incoming call is one of the cycle members.
      // New work outside the cycle executes, so a formed cycle cannot lock
      // out unrelated future calls.
      if (distinct.size >= 2 && distinct.has(incomingKey)) return L;
    }
  }
  return 0;
};

// Canonical JSON with recursively sorted keys (from detector.ts `canonical`):
// semantically identical inputs hash identically regardless of key order.
// Arrays keep order; shell command text is NOT normalized across dialects
// (guessing equivalence risks merging distinct commands).
const canonical = (value) => {
  if (value === null || typeof value !== "object") {
    const primitive = JSON.stringify(value === undefined ? null : value);
    return primitive === undefined ? "null" : primitive;
  }
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  const record = value;
  const body = Object.keys(record)
    .sort()
    .map((key) => `${JSON.stringify(key)}:${canonical(record[key])}`)
    .join(",");
  return `{${body}}`;
};

// Canonical hash of a tool call. For code-mode execute calls the code string
// is the identity. Other inputs hash via canonical JSON.
const hashInput = (tool, input) => {
  let body;
  if (tool === "execute" && input && typeof input === "object" && typeof input.code === "string") {
    body = input.code;
  } else {
    try { body = canonical(input ?? null); } catch { body = String(input); }
  }
  return tool + "\u0000" + body;
};

// Stable digest of a call key for FAILURE memory only. The full key carries
// raw serialized arguments (file contents, shell commands); persisting those
// to plugin storage would leak call payloads to disk. The digest keeps
// failure identity stable (same call -> same digest, so streaks accumulate
// and restore correctly) while storing only a hash. In-memory failure keys
// and persisted keys must use the SAME digest, since restoreFailures reads
// persisted entries back into the same map.
const digestKey = (key) => fnv1a(key);

// FNV-1a 64-bit-style hash over a string, returned as hex. Used for output
// identity and line identity (not cryptographic — collisions are acceptable
// for advisory signals; eviction is miss-direction).
const fnv1a = (text) => {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  // Second lane with a different seed for 64-bit identity (detector pattern).
  let h2 = 0x9e3779b9;
  for (let i = 0; i < text.length; i++) {
    h2 ^= text.charCodeAt(i);
    h2 = Math.imul(h2, 0x85ebca6b) >>> 0;
  }
  return (h >>> 0).toString(16).padStart(8, "0") + (h2 >>> 0).toString(16).padStart(8, "0");
};

// Volatile-token normalization for error identity and line identity (from
// detector.ts `normalizeVolatile`): ids, durations, timestamps, and plain
// numbers collapse to placeholders, so "attempt 3 failed" and "attempt 4
// failed" hash the same.
const normalizeVolatile = (line) =>
  line
    .replace(/[0-9a-f]{8,}/gi, "<id>")
    .replace(/\b\d+(?:\.\d+)?(?:ns|us|ms|s|m|h)\b/g, "<duration>")
    .replace(/\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?\b/g, "<timestamp>")
    .replace(/\b\d+(?:\.\d+)?\b/g, "<num>");

// Result text extraction for notes, output identity, and error identity.
const resultText = (result) => {
  const content = result?.content;
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .map((part) => (part && typeof part.text === "string" ? part.text : ""))
      .join("\n");
  }
  if (typeof result?.output === "string") return result.output;
  return "";
};

// Did this result represent a failure? Tool results carry errors either as
// metadata.error or as an error field; both count.
const isErrorResult = (result) =>
  Boolean(result) &&
  ((result.metadata && result.metadata.error === true) || Boolean(result.error));

// Did this result represent a rate-limit condition? 429/503 status markers or
// an explicit retry_after signal mean the server window must expire before an
// unchanged retry can succeed; the failure threshold is raised for these.
const isRateLimitResult = (result) => {
  if (!result) return false;
  const text = resultText(result);
  return /\b(?:429|503)\b/.test(text) || /\bretry[\s_-]?after\b/i.test(text);
};

// Meaningful output lines for novelty accounting: trim, drop empties and
// separator-only lines, normalize volatile tokens. Returns hashed lines.
const outputLines = (text) =>
  text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !SEPARATOR.test(line))
    .map((line) => fnv1a(normalizeVolatile(line)));

const TURN_START_EVENTS = new Set([
  "session.execution.started",
  "session.deleted",
]);

const TTL_MS = 5 * 60 * 1000;
// Storage keys older than this are removed when a session's failure record
// is persisted, bounding abandoned-session storage even if the delete event
// was missed. The in-memory TTL sweep only runs on accessed sessions.
const STORAGE_RETENTION_MS = 60 * 60 * 1000;

export default {
  id: "tool-dedup-guard",
  setup: async (ctx) => {
    // Each plugin generation gets its own cache and registrations. OpenCode
    // disposes them when the plugin is replaced; do not share state through ctx.
    // sessionID -> {
    //   successes: Map<sig, { result, outputHash, at, suppressed }>,
    //   failures:  Map<sig, { errorHash, count, at }>,
    //   novelty:   { known: Set, order: string[], streak: number }
    // }
    const cache = new Map();

    // Best-effort persistence of failure streaks across restarts. Storage may
    // be absent or fail; every call is guarded.
    const storageKey = (sessID) => `tool-dedup-guard:failures:${sessID}`;
    const storagePrefix = "tool-dedup-guard:failures:";
    const persistFailures = async (sessID, failures) => {
      try {
        if (!ctx.storage?.set) return;
        const entries = [...failures.entries()].map(([sig, f]) => [sig, { errorHash: f.errorHash, count: f.count, rateLimited: f.rateLimited === true, at: f.at }]);
        await ctx.storage.set(storageKey(sessID), JSON.stringify(entries));
        // Bound abandoned-session storage: delete events can be missed, and
        // the in-memory TTL sweep only runs for sessions that are accessed
        // again. Remove other sessions' records whose newest entry is older
        // than the retention window. Best-effort; a scan failure must not
        // break the call.
        if (ctx.storage?.scan && ctx.storage?.remove) {
          try {
            const cutoff = Date.now() - STORAGE_RETENTION_MS;
            let after;
            do {
              const page = await ctx.storage.scan({ prefix: storagePrefix, after, limit: 200 });
              for (const entry of page.entries) {
                if (entry.key === storageKey(sessID)) continue;
                let newest = 0;
                try {
                  const parsed = JSON.parse(entry.value);
                  // Persisted shape is [signature, record] pairs.
                  if (Array.isArray(parsed)) for (const item of parsed) {
                    const rec = Array.isArray(item) ? item[1] : item;
                    if (rec && typeof rec.at === "number" && rec.at > newest) newest = rec.at;
                  }
                } catch { newest = 0; }
                if (newest < cutoff) await ctx.storage.remove(entry.key);
              }
              after = page.next;
            } while (after);
          } catch { /* best-effort */ }
        }
      } catch { /* best-effort */ }
    };
    const restoreFailures = async (sessID) => {
      try {
        if (!ctx.storage?.get) return null;
        const raw = await ctx.storage.get(storageKey(sessID));
        if (!raw) return null;
        const entries = JSON.parse(raw);
        if (!Array.isArray(entries)) return null;
        const map = new Map();
        for (const [sig, f] of entries) {
          if (typeof sig === "string" && f && typeof f.count === "number") {
            map.set(sig, { errorHash: String(f.errorHash ?? ""), count: f.count, rateLimited: f.rateLimited === true, at: typeof f.at === "number" ? f.at : 0 });
          }
        }
        return map;
      } catch { return null; }
    };

    const noteFor = (tool, priorText) => {
      const prior = priorText ? " Previous result: " + priorText : "";
      return (
        `[tool-dedup-guard] This exact ${tool} call already ran earlier in this conversation turn and returned the same result. ` +
        `Re-running it would repeat the same action.${prior} ` +
        `Treat it as completed and move on to the next step — do not issue this call again.`
      );
    };

    const retryFailureNote = (tool, count, priorText) => {
      const prior = priorText ? " An earlier attempt had returned: " + priorText : "";
      return (
        `[tool-dedup-guard] This ${tool} call previously succeeded, but the retry failed ${count} time${count === 1 ? "" : "s"} this turn.` +
        `${prior} Do not treat the earlier success as proof that this retry succeeded. Inspect the failure, fix the cause, or change approach before retrying unchanged.`
      );
    };

    const failureNote = (tool, count) =>
      `[tool-dedup-guard] This ${tool} call has failed ${count} times with the same error this turn. ` +
      `Stop retrying it unchanged: inspect the target state, fix the cause, or ask the user before trying again.`;

    const noveltyNote = () =>
      `[tool-dedup-guard] Your last few tool calls returned no new information. Before making another call, ` +
      `write down what new information you expect the next call to reveal — or conclude from the evidence you have.`;

    const releaseNote = (tool) =>
      `[tool-dedup-guard] This ${tool} call repeated identically; the previous suppressions are done, ` +
      `so the call ran for real. If the state it checks has not changed, stop polling and move on.`;

    const coalesceNote = (tool) =>
      `[tool-dedup-guard] A parallel ${tool} call with the same input was already running, so this call ` +
      `was coalesced onto it instead of re-executing. Treat the shared result as the answer for both.`;

    const cycleNote = (tool, cycleLen) =>
      `[tool-dedup-guard] The last ${cycleLen} tool calls have been repeating in a cycle and all failed. ` +
      `You are stuck in an alternating loop. Stop the cycle: change the approach, inspect the target state, ` +
      `or ask the user before making another call.`;

    const rateLimitNote = (tool, count) =>
      `[tool-dedup-guard] This ${tool} call hit a rate limit or server-error condition ${count} times. ` +
      `The server window must expire before an unchanged retry can succeed. Wait, or change approach — ` +
      `do not retry identical requests until the window clears.`;

    const lruSet = (map, key, value) => {
      map.delete(key);
      map.set(key, value);
      if (map.size <= SIGNATURE_LIMIT) return;
      const oldest = map.keys().next().value;
      if (oldest !== undefined) map.delete(oldest);
    };

    const addKnownLine = (novelty, hash) => {
      if (novelty.known.has(hash)) return;
      novelty.known.add(hash);
      novelty.order.push(hash);
      if (novelty.order.length > LINE_LIMIT) {
        const evicted = novelty.order.splice(0, LINE_LIMIT / 2);
        for (const old of evicted) novelty.known.delete(old);
      }
    };

    // Build the output value for a suppression result, matching the tool's
    // declared output schema shape. encodeOutput validates the value against
    // the schema, so the shape must match: a string for a string schema, an
    // object for a struct schema. Only tools in OUTPUT_SHAPES get an output
    // field — returning output for a tool that declares NO schema makes the
    // host die, which is worse than dropping the note. An unknown shape yields
    // no output: graceful degradation to the pre-fix behavior (note dropped,
    // call survives).
    const suppressionOutput = (toolName, note) => {
      const shape = OUTPUT_SHAPES.get(toolName);
      if (shape === "string" || shape === "json") return note;
      if (shape === "struct") {
        if (toolName === "shell") return { exitCode: null, wallTimeSeconds: 0, output: note };
        if (toolName === "subagent") return { sessionID: "ses_dedup", status: "running", output: note };
      }
      return undefined;
    };

    // Build a suppression result that satisfies the host's settle validation.
    // Tools with a declared output schema require an `output` field whose value
    // matches that schema's shape; returning bare { content } makes the host
    // reject the result and drop the guard's note.
    const suppressionResult = (toolName, note) => {
      const content = [{ type: "text", text: note }];
      const output = suppressionOutput(toolName, note);
      return output === undefined ? { content } : { output, content };
    };

    const wrap = (toolName, execute) => {
      if (!guarded(toolName)) return execute;
      const releaseValve = RELEASE_VALVE_TOOLS.has(toolName);
      return async function (input, context) {
        // Executor throws must propagate to the caller exactly once, and a
        // successful executor result must never be re-run. The guard's catch
        // only re-executes when the GUARD broke before the executor ran —
        // never after, which would double side effects.
        let executorThrew = false;
        let executorSucceeded = false;
        let coalescedThrow = false;
        let result;
        const sessID = context?.sessionID;
        let entry = null;
        let key = null;
        // Record the outcome of a real executor call into the cycle-detection
        // window. Only real executions are recorded — suppressed calls never
        // reach the executor, so they never enter the window. The window is
        // bounded to CYCLE_WINDOW entries.
        const recordOutcome = (wasError) => {
          if (!entry) return;
          entry.window.push({ key: key ?? "", error: wasError });
          if (entry.window.length > CYCLE_WINDOW) entry.window.shift();
        };
        const run = async () => {
          try {
            result = await execute.call(this, input, context);
            executorSucceeded = true;
            // Record the true outcome: a resolved error result is still an
            // error for cycle purposes (core tools resolve with error markers).
            recordOutcome(isErrorResult(result));
            return result;
          } catch (err) {
            executorThrew = true;
            recordOutcome(true);
            throw err;
          }
        };
        // Every executor invocation after key assignment goes through here:
        // if this signature is already in flight (a parallel call registered
        // it between the top-level check and now), wait for the shared
        // promise instead of running a second time. The shared result is
        // returned raw — no note — so output-identity comparisons stay valid.
        const runShared = async () => {
          const existing = entry.inflight.get(key);
          if (existing) {
            try {
              return await existing;
            } catch (err) {
              coalescedThrow = true;
              throw err;
            }
          }
          const promise = run();
          entry.inflight.set(key, promise);
          try {
            return await promise;
          } finally {
            entry.inflight.delete(key);
          }
        };
        try {
          if (!sessID) return run();
          entry = cache.get(sessID);
          if (entry) {
            // Refresh this session's position in the global LRU.
            cache.delete(sessID);
            cache.set(sessID, entry);
          } else {
            entry = { successes: new Map(), failures: new Map(), novelty: { known: new Set(), order: [], streak: 0 }, window: [], inflight: new Map(), targets: new Map() };
            cache.set(sessID, entry);
            if (cache.size > SESSION_LIMIT) {
              const oldest = cache.keys().next().value;
              if (oldest !== undefined) cache.delete(oldest);
            }
            // Restore cross-turn failure memory once per session.
            const restored = await restoreFailures(sessID);
            if (restored) entry.failures = restored;
          }
          const now = Date.now();
          // TTL sweep on access.
          for (const [k, v] of entry.successes) if (now - v.at > TTL_MS) entry.successes.delete(k);
          for (const [k, v] of entry.failures) if (now - v.at > TTL_MS) entry.failures.delete(k);

          key = hashInput(toolName, input);
          // Failure memory is keyed by a stable DIGEST, not the full key: the
          // full key carries raw arguments (file contents, commands) that
          // persistFailures would otherwise write to disk. In-memory and
          // persisted keys must use the same digest. Success/inflight/cycle
          // maps stay keyed by the full key (in-memory only, never persisted).
          const fkey = digestKey(key);

          // Single-flight coalescing: if a call with this exact signature is
          // already in flight, wait for it instead of executing a second time.
          // This closes the concurrency seam where parallel identical calls
          // both executed before either cached.
          const inflight = entry.inflight.get(key);
          if (inflight) {
            console.log(`[tool-dedup-guard] coalesced ${toolName} call in session ${sessID} (already in flight)`);
            let coalescedResult;
            try {
              coalescedResult = await inflight;
            } catch (err) {
              // The shared call threw. Propagate the SAME error — never
              // re-execute: this caller's catch would otherwise treat the
              // rejection as a guard failure and double the side effect.
              coalescedThrow = true;
              throw err;
            }
            const content = Array.isArray(coalescedResult?.content) ? coalescedResult.content : [];
            return { ...coalescedResult, content: [...content, { type: "text", text: coalesceNote(toolName) }] };
          }

          // Cycle detection: an alternating failure loop (A fails, B fails,
          // A fails, B fails) where each signature's own streak never reaches
          // the threshold. The window records real executions only. Only
          // suppress when the incoming call belongs to the cycle — new work
          // outside the cycle must execute.
          const cycleLen = detectCycle(entry.window, key);
          if (cycleLen > 0) {
            console.log(`[tool-dedup-guard] suppressed ${toolName} call in session ${sessID} (cycle length ${cycleLen})`);
            return suppressionResult(toolName, cycleNote(toolName, cycleLen));
          }

          // Failure streak: equivalent errors accumulate per signature.
          // Rate-limit conditions raise the threshold — the server window
          // must expire before an unchanged retry can succeed.
          const fail = entry.failures.get(fkey);
          const blockThreshold = fail && fail.rateLimited ? RATE_LIMIT_BLOCK : FAILURE_BLOCK;
          if (fail && fail.count >= blockThreshold) {
            console.log(`[tool-dedup-guard] suppressed ${toolName} call in session ${sessID} (failure streak ${fail.count}${fail.rateLimited ? ", rate-limited" : ""})`);
            return suppressionResult(toolName, fail.rateLimited ? rateLimitNote(toolName, fail.count) : failureNote(toolName, fail.count));
          }

          const cached = entry.successes.get(key);
          if (cached) {
            const outputGated = OUTPUT_GATED_TOOLS.has(toolName);

            if (!outputGated) {
              // Write-shaped: suppress on input identity alone. The side
              // effect is the point — an identical save/edit must not run
              // twice. No re-execution.
              if (releaseValve && cached.suppressed >= SHELL_RELEASE_AFTER) {
                console.log(`[tool-dedup-guard] released ${toolName} call in session ${sessID} after ${cached.suppressed} suppressions`);
                const result = await runShared();
                if (!isErrorResult(result)) {
                  lruSet(entry.successes, key, { result, outputHash: fnv1a(resultText(result)), at: now, suppressed: 0 });
                  entry.failures.delete(fkey);
                  persistFailures(sessID, entry.failures);
                }
                const content = Array.isArray(result?.content) ? result.content : [];
                return { ...result, content: [...content, { type: "text", text: releaseNote(toolName) }] };
              }
              console.log(`[tool-dedup-guard] suppressed duplicate ${toolName} call in session ${sessID}`);
              const note = noteFor(toolName, resultText(cached.result).slice(0, 400));
              const base = cached.result && typeof cached.result === "object" ? cached.result : {};
              const content = Array.isArray(base.content) ? base.content : [];
              lruSet(entry.successes, key, { result: cached.result, outputHash: cached.outputHash, at: now, suppressed: cached.suppressed + 1 });
              return { ...base, content: [...content, { type: "text", text: note }] };
            }

            // Output-gated: re-run to compare output. Identical output
            // suppresses (cached + note); changed output is productive.
            // Release valve: after repeated suppressions, pass through so
            // polling can observe fresh state.
            if (releaseValve && cached.suppressed >= SHELL_RELEASE_AFTER) {
              console.log(`[tool-dedup-guard] released ${toolName} call in session ${sessID} after ${cached.suppressed} suppressions`);
              const result = await runShared();
              if (!isErrorResult(result)) {
                lruSet(entry.successes, key, { result, outputHash: fnv1a(resultText(result)), at: now, suppressed: 0 });
                entry.failures.delete(fkey);
                persistFailures(sessID, entry.failures);
              }
              const content = Array.isArray(result?.content) ? result.content : [];
              return { ...result, content: [...content, { type: "text", text: releaseNote(toolName) }] };
            }
            const result = await runShared();
            if (isErrorResult(result)) {
              const errorHash = fnv1a(normalizeVolatile(resultText(result) || String(result.error?.message ?? "")));
              const prior = entry.failures.get(fkey);
              const count = prior && prior.errorHash === errorHash ? prior.count + 1 : 1;
              lruSet(entry.failures, fkey, { errorHash, count, rateLimited: isRateLimitResult(result), at: now });
              persistFailures(sessID, entry.failures);
              const content = Array.isArray(result?.content) ? result.content : [];
              return { ...result, content: [...content, { type: "text", text: retryFailureNote(toolName, count, resultText(cached.result).slice(0, 200)) }] };
            }
            const outputHash = fnv1a(resultText(result));
            if (outputHash === cached.outputHash) {
              console.log(`[tool-dedup-guard] suppressed duplicate ${toolName} call in session ${sessID} (identical output)`);
              const note = noteFor(toolName, resultText(cached.result).slice(0, 400));
              const base = cached.result && typeof cached.result === "object" ? cached.result : {};
              const content = Array.isArray(base.content) ? base.content : [];
              lruSet(entry.successes, key, { result: cached.result, outputHash, at: now, suppressed: cached.suppressed + 1 });
              return { ...base, content: [...content, { type: "text", text: note }] };
            }
            console.log(`[tool-dedup-guard] ${toolName} call in session ${sessID} returned new state; streak reset`);
            lruSet(entry.successes, key, { result, outputHash, at: now, suppressed: 0 });
            entry.failures.delete(fkey);
            persistFailures(sessID, entry.failures);
            return result;
          }

          // First call with this signature: runShared registers the in-flight
          // promise so parallel identical calls coalesce onto it.
          const result = await runShared();
          if (isErrorResult(result)) {
            // Count the failure under normalized error identity.
            const errorHash = fnv1a(normalizeVolatile(resultText(result) || String(result.error?.message ?? "")));
            const prior = entry.failures.get(fkey);
            const count = prior && prior.errorHash === errorHash ? prior.count + 1 : 1;
            lruSet(entry.failures, fkey, { errorHash, count, rateLimited: isRateLimitResult(result), at: now });
            persistFailures(sessID, entry.failures);
          } else {
            // A success of this signature proves any retry loop is over.
            entry.failures.delete(fkey);
            persistFailures(sessID, entry.failures);
            const outputHash = fnv1a(resultText(result));
            // Record the target this key wrote, and invalidate stale entries
            // for the same target written by different keys (A→B→A fix).
            const target = targetOf(toolName, input);
            if (target && entry.targets) {
              entry.targets.set(key, target);
              invalidateTarget(entry, target, key);
            }
            lruSet(entry.successes, key, { result, outputHash, at: now, suppressed: 0 });

            // Output-novelty signal (non-blocking): does this output add new
            // line-level information? Short outputs are exempt.
            const lines = outputLines(resultText(result));
            if (lines.length >= NOVELTY_MIN_LINES) {
              const distinct = [...new Set(lines)];
              let novel = 0;
              for (const hash of distinct) if (!entry.novelty.known.has(hash)) novel++;
              const productive = novel >= 2 || novel / lines.length >= 0.5;
              if (productive) {
                entry.novelty.streak = 0;
              } else {
                entry.novelty.streak++;
                if (entry.novelty.streak === NOVELTY_NOTE) {
                  console.log(`[tool-dedup-guard] novelty note in session ${sessID} (streak ${entry.novelty.streak})`);
                  const content = Array.isArray(result?.content) ? result.content : [];
                  return { ...result, content: [...content, { type: "text", text: noveltyNote() }] };
                }
              }
              for (const hash of distinct) addKnownLine(entry.novelty, hash);
            }
          }
          return result;
        } catch (err) {
          // Guard failure must never break the call — but only re-execute
          // when the executor never ran. An executor throw already went to
          // the caller exactly once; a coalesced throw came from a shared
          // execution; a successful result must never be re-run. Either way,
          // re-executing would double side effects.
          // Thrown errors count toward the failure streak like resolved
          // error results do — the signal must fire for the most common
          // failure shape (core tools signal failure by throwing).
          if (executorThrew || coalescedThrow) {
            if (entry && key) {
              try {
                const errorHash = fnv1a(normalizeVolatile(String(err?.message ?? err)));
                const dk = digestKey(key);
                const prior = entry.failures.get(dk);
                const count = prior && prior.errorHash === errorHash ? prior.count + 1 : 1;
                lruSet(entry.failures, dk, { errorHash, count, rateLimited: /\b(?:429|503)\b|retry[\s_-]?after/i.test(String(err?.message ?? err)), at: Date.now() });
                persistFailures(sessID, entry.failures);
              } catch { /* best-effort counting */ }
            }
            throw err;
          }
          if (executorSucceeded) {
            return result;
          }
          console.error("tool-dedup-guard: wrapper failed, passing through:", err?.message ?? err);
          return await execute.call(this, input, context);
        }
      };
    };

    // Wrap every guarded executor. The marker lives on the tool definition,
    // not on the executor: OpenCode's promise adapter creates a fresh executor
    // wrapper on every transform replay, so an executor marker would not
    // survive reload. Definition markers do survive and prevent nested guards.
    const toolRegistration = await ctx.tool.transform((editor) => {
      for (const tool of editor.list()) {
        const name = tool.id ?? tool.name;
        if (!guarded(name)) continue;
        if (tool.__toolDedupGuarded) continue;
        const original = tool.execute;
        if (typeof original !== "function") continue;
        const wrapped = wrap(name, original);
        editor.update(name, (mutable) => {
          mutable.__toolDedupGuarded = true;
          mutable.execute = wrapped;
        });
      }
    });

    // Turn boundaries: clear the session's SUCCESS caches when a new execution
    // starts or the session is deleted. Failure memory deliberately survives
    // (cross-turn, bounded by TTL and the signature cap). Novelty resets with
    // the turn. Bounded: cache only holds live sessions.
    let disposeEvents = () => {};
    if (ctx.event?.subscribe) {
      const controller = new AbortController();
      disposeEvents = () => controller.abort();
      const consume = async () => {
        try {
          for await (const event of ctx.event.subscribe({ types: [...TURN_START_EVENTS], signal: controller.signal })) {
            const sessID = event?.data?.sessionID ?? event?.sessionID;
            if (!sessID) continue;
            const entry = cache.get(sessID);
            if (event.type === "session.deleted") {
              cache.delete(sessID);
              try { await ctx.storage?.remove?.(storageKey(sessID)); } catch { /* best-effort */ }
            } else if (entry) {
              entry.successes.clear();
              if (entry.targets) entry.targets.clear();
              entry.novelty = { known: new Set(), order: [], streak: 0 };
            }
          }
        } catch { /* subscription end is normal */ }
      };
      consume().catch(() => {});
    }

    return async () => {
      disposeEvents();
      await toolRegistration.dispose();
    };
  },
};
