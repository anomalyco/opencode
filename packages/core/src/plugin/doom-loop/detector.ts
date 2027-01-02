export * as DoomLoopDetector from "./detector.js"

// Pure doom-loop detection core: no Effect, no opencode imports, portable across hosts.
// Four permission-backed detectors, plus soft-only Signal D for short-output cycles:
// - Signal A: per-signature (tool + canonical input) identical-output streak. Warn 3, block 6.
// - Signal B: global line-level information novelty. Warn 3/5, surgical block 8 (needs A streak >= 3
//   as corroboration), circuit breaker 12 (hard stop until the user speaks).
// - Signal C: per-signature (tool + canonical input) failure-equivalence streak over the current
//   and previous two user-turn segments (three model-output segments total). A changed normalized
//   error restarts that signature's window. Warn 4, block 6 via doom_loop ask. Interleaved
//   successes of other tools do not reset it; success of the same signature or any workspace file
//   change does.
// - Same-message repeat guard: identical (tool, input) emitted 3 times within one assistant message
//   asks exactly once (== 3, not >= 3, so later high-tier prompts cannot be starved by it).
// - Signal D (short-output cycle): a bounded recent-hash window detects at least three complete
//   periods of period >= 2. This is always a soft warning and never feeds B/C or a permission prompt.
// Thresholds are accounted in after hooks and read in before hooks: "block at N" means the call
// emitted after the Nth accounting (the N+1th emission) is the one challenged in before.

const A_WARN = 3
const A_CORROBORATION = 3
const A_BLOCK = 6
const B_WARN_LOW = 3
const B_WARN_HIGH = 5
const B_BLOCK = 8
const B_CIRCUIT = 12
const B_MIN_LINES = 3
const CYCLE_WINDOW = 48
const CYCLE_REPEATS = 3
const C_WARN = 4
const C_BLOCK = 6
// Signal C survives user turns through a sliding window. A user message is a point in time;
// model output is the segment between two points. Segment 0 precedes the first user message,
// segment 1 sits between user messages 1 and 2, and so on. The window keeps the current segment
// plus the previous two: exactly three model-output segments (turnIndex-2 ... turnIndex).
// On the third user message, segment 0 (turn <= turnIndex-3) is evicted; the fourth evicts
// segment 1. The active window always contains the latest three model-output segments.
const C_USER_WINDOW_TURNS = 3
const GUARD_TRIGGER = 3
const UNOBSERVED_PROMPT = 6
const LINE_LIMIT = 10_000
// Lines up to LINE_NORMALIZE_CAP (64KB) run full volatile-token regex normalization and full fnv64
// hashing (linear regex work bounded per line, zero dropped middle). Lines above LINE_NORMALIZE_CAP
// skip regex completely to avoid multi-MB intermediate string allocations and use a BigInt-free
// 64-bit full-line hash over raw text, keeping middle changes observable and fixed 16-char storage.
const LINE_NORMALIZE_CAP = 65_536
const TIGHTENED_LINE_KEEP = 1_000
// Per-session cap for the signature (A) and unobserved maps, each bounded independently. An
// entry is ~100 bytes, so a session worst-cases at ~400KB per map.
const SIGNATURE_LIMIT = 4_096

const FNV_OFFSET = 0xcbf29ce484222325n
const FNV_PRIME = 0x100000001b3n
const FNV_MASK = 0xffffffffffffffffn

export function fnv64(text: string): string {
  let hash = FNV_OFFSET
  for (let index = 0; index < text.length; index++) {
    hash ^= BigInt(text.charCodeAt(index))
    hash = (hash * FNV_PRIME) & FNV_MASK
  }
  return hash.toString(16).padStart(16, "0")
}

// Canonical JSON with recursively sorted keys so semantically identical inputs hash identically
// regardless of key order. Shell command text normalization is deliberately omitted: guessing
// equivalence across bash/PowerShell/cmd risks merging distinct commands (e.g. multiline scripts)
// and weakens Signal A's exact-input proof contract. Only shell's non-semantic top-level
// `description` field is ignored; command variants are covered by Signal B on the output side.
export function canonical(value: unknown): string {
  if (value === null || typeof value !== "object") {
    const primitive = JSON.stringify(value === undefined ? null : value)
    return primitive === undefined ? "null" : primitive
  }
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`
  const record = value as Record<string, unknown>
  const body = Object.keys(record)
    .sort()
    .map((key) => `${JSON.stringify(key)}:${canonical(record[key])}`)
    .join(",")
  return `{${body}}`
}

export const signature = (tool: string, input: unknown) => {
  const normalized =
    tool === "shell" && typeof input === "object" && input !== null && !Array.isArray(input)
      ? Object.fromEntries(Object.entries(input).filter(([key]) => key !== "description"))
      : input
  return fnv64(`${tool}:${canonical(normalized)}`)
}

// Volatile tokens (ids, durations, timestamps, plain numbers) collapse to placeholders so that
// "in 0.03s" and "in 0.05s" normalize to the same line and the same failure identity.
const normalizeVolatile = (line: string): string =>
  line
    .replace(/[0-9a-f]{8,}/gi, "<id>")
    .replace(/\b\d+(?:\.\d+)?(?:ns|us|ms|s|m|h)\b/g, "<duration>")
    .replace(/\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?\b/g, "<timestamp>")
    .replace(/\b\d+(?:\.\d+)?\b/g, "<num>")

const SEPARATOR = /^[-=_*~ ]{3,}$/

const FNV32_PRIME = 0x01000193
const FNV32_ALT_PRIME = 0x85ebca6b

function hashField(hash: number, text: string, prime: number): number {
  let next = hash ^ text.length
  next = Math.imul(next, prime)
  for (let index = 0; index < text.length; index++) {
    next ^= text.charCodeAt(index)
    next = Math.imul(next, prime)
  }
  return next
}

// BigInt-free 64-bit hash over the full raw line (used above LINE_NORMALIZE_CAP to avoid multi-MB
// regex intermediate allocations while still inspecting every middle character). Distinct seeds
// domain-separate raw-hashed huge lines from fileHash and fnv64.
function rawLineHash(line: string): string {
  const lane = (seed: number, prime: number) => (hashField(seed, line, prime) >>> 0).toString(16).padStart(8, "0")
  return lane(0x6c62272e, FNV32_PRIME) + lane(0x27d4eb2f, FNV32_ALT_PRIME)
}

// Hash each non-separator line to a fixed 16-char identity without ever dropping the middle:
// - <= LINE_NORMALIZE_CAP (64KB): full volatile-token normalization + full fnv64 hash.
// - > LINE_NORMALIZE_CAP: no regex; BigInt-free full-line 64-bit hash over raw text.
const hashLine = (line: string): string =>
  line.length <= LINE_NORMALIZE_CAP ? fnv64(normalizeVolatile(line)) : rawLineHash(line)

const contentLines = (text: string): string[] =>
  text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !SEPARATOR.test(line))
    .map(hashLine)

const stringify = (value: unknown): string => {
  if (typeof value === "string") return value
  try {
    return JSON.stringify(value) ?? String(value)
  } catch {
    return String(value)
  }
}

// File URIs can be multi-megabyte data URIs. File identity is uri + mime only: the returned name is
// deliberately ignored so a renamed attachment still counts toward the same A streak. The hash is
// a BigInt-free 32-bit FNV variant over the full fields: O(n) time, O(1) extra memory, and no
// head/tail sampling — sampling would collide for same-length URIs that differ only in the middle
// and produce a false A block. Two lanes with different seeds/primes form a 64-bit identity; as
// with any hash, collisions remain theoretically possible.
function fileHash(uri: string, mime: string | undefined): string {
  const lane = (seed: number, prime: number) => {
    let hash = hashField(seed, uri, prime)
    hash = hashField(hash, mime ?? "", prime)
    return (hash >>> 0).toString(16).padStart(8, "0")
  }
  return lane(0x811c9dc5, FNV32_PRIME) + lane(0x9e3779b9, FNV32_ALT_PRIME)
}

function fileMarker(uri: string, mime: unknown): string {
  const hash = fileHash(uri, typeof mime === "string" ? mime : undefined)
  // Grouped with underscores so normalizeVolatile's /[0-9a-f]{8,}/ rule cannot collapse every
  // marker to "<id>"; underscore is a word character, so the numeric rule leaves groups intact.
  return `[file:${hash.replace(/(.{4})(?=.)/g, "$1_")}]`
}

// Mirrors the runtime content normalization: a tool result carries either string content, content
// parts, or (for output-only tools) falls back to the stringified machine output. Hashing must use
// this normalized view so output-only tools do not all hash as one constant empty string.
// File parts carry no text, so their uri+mime identity is hashed into a bounded marker line.
// Without it, every file-only result normalizes to "" and different attachments look identical;
// the hash also keeps a data URI out of the line store. Pure text results are unchanged.
export function outputText(
  content:
    | string
    | ReadonlyArray<{
        readonly type: string
        readonly text?: string
        readonly uri?: string
        readonly mime?: string
        readonly name?: string
      }>
    | undefined,
  output?: unknown,
): string {
  if (typeof content === "string") return content
  if (content !== undefined && content.length > 0)
    return content
      .flatMap((item) => {
        if (item.type === "text" && typeof item.text === "string") return [item.text]
        if (item.type === "file" && typeof item.uri === "string") return [fileMarker(item.uri, item.mime)]
        return []
      })
      .join("\n")
  return stringify(output)
}

export const copy = {
  warnA: (tool: string, streak: number): string =>
    `The ${tool} call with these exact arguments has returned byte-identical output ${streak} times in a row. It is not producing new information. Change approach: inspect the actual current state, or ask the user.`,
  warnB3: `Your recent tool calls have produced no new information. Before making another call, write down what new information you expect the next call to reveal.`,
  warnB5: `These repeated calls keep returning nothing new. Choose one: run a falsification check on your current hypothesis, ask the user for the missing input, or conclude based on the evidence you already have.`,
  warnCycle: `Recent short tool outputs are repeating in a stable alternating/cycle pattern without new information. Change approach: inspect the actual current state, test a different hypothesis, or ask the user.`,
  warnC: (tool: string, streak: number): string =>
    `The ${tool} tool has failed ${streak} times in a row with the same error. Stop retrying it unchanged. Inspect the target or ask the user before trying again.`,
  blockA: (tool: string, streak: number): string =>
    `This exact ${tool} call has returned identical output ${streak} times in a row and is blocked as a suspected repetition loop. If this repetition is intentional (for example user-requested polling), approve the doom_loop permission to continue.`,
  blockB: `Recent calls keep producing nothing new, and this exact call has already returned identical output repeatedly. It is blocked as suspected non-progress. Run a falsification check, ask the user for missing input, or conclude with the evidence at hand.`,
  blockC: (tool: string, streak: number): string =>
    `The ${tool} tool has failed ${streak} times in a row with the same error and is blocked as a suspected retry loop. Inspect the target state or ask the user before trying again.`,
  circuit: `Twelve recent tool calls in a row produced no new information. Stop making tool calls entirely. Summarize the current state, the hypotheses you have ruled out, and what input you need from the user, in plain text.`,
  guard: (count: number, tool: string): string =>
    `This exact ${tool} call has already been emitted ${count} times within the current assistant message. If the same invocation is repeating without progress, stop and report to the user instead.`,
  guardMerged: (count: number, tool: string, aStreak: number): string =>
    `This exact ${tool} call has been emitted ${count} times within the current assistant message and returned identical output ${aStreak} times before. Stop repeating it and report to the user instead.`,
  unobserved: `This call's progress cannot be observed from the session output (for example a background shell). If you are running it in a loop: write progress to a file and report from it, report the current status directly to the user, or stop and summarize.`,
} as const

// Resource/save strings are `${tool}:${sigHash}` with a per-signal suffix so a new "always" answer
// on one prompt does not exempt another signal's prompt for the same signature. A keeps the
// unsuffixed value so approvals saved before signal isolation still apply (and now only cover A);
// every other signal, including the circuit breaker, appends its own suffix.
export const resourceSuffix = {
  guard: ":repeat",
  unobserved: ":unobserved",
  a: "",
  b: ":b",
  c: ":c",
  circuit: ":circuit",
} as const

// Host-specific strings that mark argument-validation rejections (the tool never executed).
// Kept in one place so a host copy change is a one-line fix; an unmatched message is treated as a
// real failure (conservative: counts into C rather than silently exempting it).
export const VALIDATION_PREFIX = "Invalid arguments for tool"

// Versions before 0.3 prepended warnings to completed content and appended them to error messages.
// Keep recognizing that legacy A=3 text when folding durable history.
export function injectedWarnings(tool: string): ReadonlyArray<string> {
  const a = copy.warnA(tool, A_WARN)
  return [a, copy.warnB3, copy.warnB5, `${a}\n\n${copy.warnB3}`, `${a}\n\n${copy.warnB5}`]
}

export const injectedFailureSuffix = (tool: string): string => `\n\n${copy.warnC(tool, C_WARN)}`

export function warningSignal(tool: string, warning: string): "a" | "b" | "c" | "d" | "a+b" | "a+d" {
  if (warning === copy.warnC(tool, C_WARN)) return "c"
  if (warning === copy.warnCycle) return "d"
  if (warning === copy.warnA(tool, A_WARN)) return "a"
  if (warning === copy.warnB3 || warning === copy.warnB5) return "b"
  if (warning === `${copy.warnA(tool, A_WARN)}\n\n${copy.warnCycle}`) return "a+d"
  return "a+b"
}

// Marker the plugin attaches to Tool.Errors raised by its before hook. It persists on the error
// part (runner failTool -> Tool.Failed metadata), letting the fold tell a blocked call — never
// executed, never accounted live — apart from a real execution failure.
export const blockedMetadata = { doom_loop: "blocked" } as const

export const hasBlockedMetadata = (metadata: Record<string, unknown> | undefined): boolean =>
  metadata?.doom_loop === blockedMetadata.doom_loop

export type Verdict =
  | { readonly kind: "pass" }
  | { readonly kind: "circuit"; readonly message: string; readonly sticky: boolean; readonly count: number }
  | {
      readonly kind: "assert"
      readonly signal: keyof typeof resourceSuffix
      readonly message: string
      readonly count: number
      readonly aStreak?: number
    }

export interface SignatureEntry {
  lastOutputHash: string
  streak: number
}

export interface FailureBucket {
  readonly turn: number
  count: number
}

export interface FailureEntry {
  lastFailureHash: string
  // At most C_USER_WINDOW_TURNS buckets, ordered oldest to newest. The total across these
  // buckets is the cross-turn failure streak used by C_WARN / C_BLOCK.
  buckets: FailureBucket[]
}

export interface SessionState {
  signatures: Map<string, SignatureEntry>
  lines: { set: Set<string>; order: string[] }
  bStreak: number
  cycleWindow: string[]
  cycleAlerted: boolean
  failures: Map<string, FailureEntry>
  // Number of user messages observed (live delivery or history fold); the current model-output
  // segment index for Signal C buckets. Enqueued/cancelled/synthetic messages do not advance it.
  // Bounded set of user message IDs already folded or delivered. A late duplicate event is a
  // no-op for the turn and A/B/D, but still re-arms the circuit in case an old KV read restored it.
  seenUserMessageIDs: Set<string>
  turnIndex: number
  // Only the current message's bucket is retained; a new messageID drops the old one.
  emitted: { messageID: string; counts: Map<string, number> }
  unobserved: Map<string, number>
  highTierPrompted: boolean
  circuitBroken: boolean
}

export function state(): SessionState {
  return {
    signatures: new Map(),
    lines: { set: new Set(), order: [] },
    bStreak: 0,
    cycleWindow: [],
    cycleAlerted: false,
    failures: new Map(),
    seenUserMessageIDs: new Set(),
    turnIndex: 0,
    emitted: { messageID: "", counts: new Map() },
    unobserved: new Map(),
    highTierPrompted: false,
    circuitBroken: false,
  }
}

export interface Call {
  readonly tool: string
  readonly sigHash: string
  readonly messageID: string
}

// Short-circuit order: circuit breaker -> same-message guard (==3, one-shot) -> unobserved-layer
// one-time prompt -> A >= 6 -> B >= 8 surgical (requires A streak >= 3 corroboration) -> C >= 6.
// The first hit is the only action for this call. A circuit hit is a permission ask like every
// other signal: allow resets B and lets the run continue; a denial makes it sticky (hard stop).
export function beforeCall(current: SessionState, call: Call): Verdict {
  if (current.circuitBroken)
    return { kind: "circuit", message: copy.circuit, sticky: true, count: Math.max(current.bStreak, B_CIRCUIT) }
  if (current.bStreak >= B_CIRCUIT)
    return { kind: "circuit", message: copy.circuit, sticky: false, count: current.bStreak }
  if (current.emitted.messageID !== call.messageID) {
    current.emitted = { messageID: call.messageID, counts: new Map() }
  }
  const emitted = (current.emitted.counts.get(call.sigHash) ?? 0) + 1
  current.emitted.counts.set(call.sigHash, emitted)
  if (emitted === GUARD_TRIGGER) {
    const entry = current.signatures.get(call.sigHash)
    const corroborated = entry !== undefined && entry.streak >= A_CORROBORATION
    const message = corroborated ? copy.guardMerged(emitted, call.tool, entry.streak) : copy.guard(emitted, call.tool)
    return {
      kind: "assert",
      signal: "guard",
      message,
      count: emitted,
      ...(corroborated ? { aStreak: entry.streak } : {}),
    }
  }
  const unobserved = current.unobserved.get(call.sigHash) ?? 0
  if (unobserved >= UNOBSERVED_PROMPT && !current.highTierPrompted) {
    current.highTierPrompted = true
    return { kind: "assert", signal: "unobserved", message: copy.unobserved, count: unobserved }
  }
  const entry = current.signatures.get(call.sigHash)
  if (entry !== undefined && entry.streak >= A_BLOCK) {
    return { kind: "assert", signal: "a", message: copy.blockA(call.tool, entry.streak), count: entry.streak }
  }
  if (current.bStreak >= B_BLOCK && entry !== undefined && entry.streak >= A_CORROBORATION) {
    return { kind: "assert", signal: "b", message: copy.blockB, count: current.bStreak, aStreak: entry.streak }
  }
  const failure = current.failures.get(call.sigHash)
  const failureStreakTotal = failureStreak(failure)
  if (failure !== undefined && failureStreakTotal >= C_BLOCK) {
    return { kind: "assert", signal: "c", message: copy.blockC(call.tool, failureStreakTotal), count: failureStreakTotal }
  }
  return { kind: "pass" }
}

export interface Completed {
  readonly tool: string
  readonly sigHash: string
  readonly text: string
}

// LRU write for the signature-keyed maps: a write moves the key to the newest position, and the
// oldest entry is evicted past SIGNATURE_LIMIT. Eviction is indistinguishable from the
// output-changed branch — a recurred signature restarts at streak 1 — so the loss is
// miss-direction only and never a false block. A genuinely looping signature re-fires on every
// call and stays hot; only one not seen for 4096 distinct others is dropped.
function lruSet<V>(map: Map<string, V>, key: string, value: V) {
  map.delete(key)
  map.set(key, value)
  if (map.size <= SIGNATURE_LIMIT) return
  const oldest = map.keys().next().value
  if (oldest !== undefined) map.delete(oldest)
}

function clearCycle(current: SessionState) {
  current.cycleWindow = []
  current.cycleAlerted = false
}

function recordCycle(current: SessionState, outputHash: string): string | undefined {
  current.cycleWindow.push(outputHash)
  if (current.cycleWindow.length > CYCLE_WINDOW) current.cycleWindow.splice(0, current.cycleWindow.length - CYCLE_WINDOW)

  for (let period = 2; period * CYCLE_REPEATS <= current.cycleWindow.length; period++) {
    const start = current.cycleWindow.length - period * CYCLE_REPEATS
    const cycle = current.cycleWindow.slice(start, start + period)
    // A single repeated receipt is A's dimension, not an alternating cycle.
    if (new Set(cycle).size < 2) continue
    const stable = current.cycleWindow
      .slice(start)
      .every((hash, index) => hash === cycle[index % period])
    if (!stable) continue
    if (current.cycleAlerted) return undefined
    current.cycleAlerted = true
    return copy.warnCycle
  }
  // A broken suffix re-arms detection without discarding recent hashes needed by the next cycle.
  current.cycleAlerted = false
  return undefined
}

// Accounts a successful call into A and B. Error events never reach this function: failures feed
// signal C only, so a run of failed calls cannot masquerade as a run of identical empty outputs.
// Short outputs also feed the independent soft-only cycle detector. Returns warning text for the
// plugin to deliver as a synthetic message, if any.
export function recordCompleted(current: SessionState, call: Completed): string | undefined {
  // Only a success of the same signature proves the retry loop is over.
  current.failures.delete(call.sigHash)

  const outputHash = fnv64(call.text)
  const previous = current.signatures.get(call.sigHash)
  const entry: SignatureEntry =
    previous !== undefined && previous.lastOutputHash === outputHash
      ? { lastOutputHash: outputHash, streak: previous.streak + 1 }
      : { lastOutputHash: outputHash, streak: 1 }
  lruSet(current.signatures, call.sigHash, entry)

  const warnings: string[] = []
  if (entry.streak === A_WARN) warnings.push(copy.warnA(call.tool, entry.streak))

  const lines = contentLines(call.text)
  // Outputs shorter than 3 lines are exempt from B: one-line receipts (edit/write) never streak.
  // They alone feed the soft-only cycle window; longer observable output breaks that window.
  if (lines.length < B_MIN_LINES) {
    const warning = recordCycle(current, outputHash)
    if (warning !== undefined) warnings.push(warning)
    return warnings.length === 0 ? undefined : warnings.join("\n\n")
  }

  clearCycle(current)
  // Novelty counts distinct lines: one new line repeated k times inside a single output is still
  // one new fact and must not inflate the count. The ratio keeps the total line count as its
  // denominator — "1 new line out of 4" is a decorator variant, not productivity.
  const distinct = [...new Set(lines)]
  let novel = 0
  for (const hash of distinct) {
    if (!current.lines.set.has(hash)) novel++
  }
  const productive = novel >= 2 || novel / lines.length >= 0.5
  if (productive) {
    current.bStreak = 0
  } else {
    current.bStreak++
    if (current.bStreak === B_WARN_LOW) warnings.push(copy.warnB3)
    if (current.bStreak === B_WARN_HIGH) warnings.push(copy.warnB5)
  }
  for (const hash of distinct) addLine(current, hash)
  return warnings.length === 0 ? undefined : warnings.join("\n\n")
}

function addLine(current: SessionState, line: string) {
  if (current.lines.set.has(line)) return
  current.lines.set.add(line)
  current.lines.order.push(line)
  // FIFO eviction of the oldest half at the 10k cap keeps the store bounded.
  if (current.lines.order.length > LINE_LIMIT) {
    const evicted = current.lines.order.splice(0, LINE_LIMIT / 2)
    for (const old of evicted) current.lines.set.delete(old)
  }
}

export interface Failed {
  readonly tool: string
  readonly sigHash: string
  readonly errorText: string
  // Argument-validation rejections (tool never executed) count like other failures. Streaks are
  // keyed by signature + identical normalized error, so fixing the arguments (new signature or new
  // error) resets the streak, while repeating the identical malformed call accrues it.
  readonly validation: boolean
}

// Failure equivalence is keyed by signature (tool + canonical input), not by tool name alone:
// different commands of one tool failing with the same normalized error would otherwise block an
// unrelated call of that tool. Counts accumulate across the last three user-turn segments, but
// only while the normalized error stays identical: a new error hash clears this signature's whole
// window and restarts at the current segment. Interleaved successes of other tools do not reset it.
export function failureStreak(entry: FailureEntry | undefined): number {
  if (entry === undefined) return 0
  let total = 0
  for (const bucket of entry.buckets) total += bucket.count
  return total
}

export function recordFailed(current: SessionState, call: Failed): string | undefined {
  clearCycle(current)
  const failureHash = fnv64(normalizeVolatile(call.errorText))
  const previous = current.failures.get(call.sigHash)
  const entry: FailureEntry =
    previous !== undefined && previous.lastFailureHash === failureHash
      ? previous
      : { lastFailureHash: failureHash, buckets: [] }
  let bucket = entry.buckets[entry.buckets.length - 1]
  if (bucket === undefined || bucket.turn !== current.turnIndex) {
    bucket = { turn: current.turnIndex, count: 0 }
    entry.buckets.push(bucket)
  }
  bucket.count += 1
  lruSet(current.failures, call.sigHash, entry)
  const streak = failureStreak(entry)
  if (streak === C_WARN) return copy.warnC(call.tool, streak)
  return undefined
}

// Unobserved layer (background shell, question): A/B/C and cycle detection do not count the call.
// Its opaque boundary breaks the recent cycle window; only the one-time high-tier prompt accrues.
export function recordUnobserved(current: SessionState, sigHash: string) {
  clearCycle(current)
  lruSet(current.unobserved, sigHash, (current.unobserved.get(sigHash) ?? 0) + 1)
}

// Context discontinuity (compaction): A's per-signature streaks reset but keep their output hashes,
// B's line store/streak and the recent cycle window reset. C intentionally survives: failure
// equivalence does not depend on context content.
export function compacted(current: SessionState) {
  for (const entry of current.signatures.values()) entry.streak = 0
  current.lines.set.clear()
  current.lines.order = []
  current.bStreak = 0
  clearCycle(current)
}

// User message: the circuit breaker's defined escape hatch and the per-turn scope boundary for
// A/B/D. A real user turn still clears A, B, the recent cycle window and re-arms the breaker.
// Signal C deliberately survives: failures slide forward one model-output segment and only the
// segment older than the three-segment window is evicted. This catches auto-resume tools whose
// injected continuations are indistinguishable from real user messages, while a success of the
// same signature or an actual workspace file change still clears the failure window immediately.
export function userMessage(current: SessionState, messageID?: string) {
  const duplicate = messageID !== undefined && current.seenUserMessageIDs.has(messageID)
  // Re-arming is idempotent and must survive a fold that restored a stale KV circuit after replay.
  current.circuitBroken = false
  if (duplicate) return
  if (messageID !== undefined) {
    current.seenUserMessageIDs.add(messageID)
    // The bound is deliberately generous (same order as pendingInbox); oldest IDs are only needed
    // to reject late duplicate deliveries, and dropping them is miss-direction on ancient events.
    if (current.seenUserMessageIDs.size > 1_024) {
      const oldest = current.seenUserMessageIDs.values().next().value
      if (oldest !== undefined) current.seenUserMessageIDs.delete(oldest)
    }
  }
  current.signatures.clear()
  current.turnIndex += 1
  const oldestKeptTurn = current.turnIndex - (C_USER_WINDOW_TURNS - 1)
  for (const [sigHash, entry] of current.failures) {
    entry.buckets = entry.buckets.filter((bucket) => bucket.turn >= oldestKeptTurn)
    if (entry.buckets.length === 0) current.failures.delete(sigHash)
  }
  current.bStreak = 0
  clearCycle(current)
}

// Files actually changed on disk: the world-observable escape for B, short-output cycles, and C.
// A file change is global evidence of progress (e.g. fixing a dependency or configuration), so all
// Signal C failure windows clear; an individual success clears only its own signature's window.
export function filesChanged(current: SessionState) {
  current.failures.clear()
  current.bStreak = 0
  clearCycle(current)
}

// Execution-end sweep (memory bound): tighten the line store of the session that just finished.
// A/C counters are preserved here. A resets on user delivery; C instead advances and trims its
// three-segment window there, or clears immediately on signature success / workspace file changes.
export function tighten(current: SessionState) {
  if (current.lines.order.length <= TIGHTENED_LINE_KEEP) return
  const evicted = current.lines.order.splice(0, current.lines.order.length - TIGHTENED_LINE_KEEP)
  for (const old of evicted) current.lines.set.delete(old)
}
