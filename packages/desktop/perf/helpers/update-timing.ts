// Parses update-restart timing across both:
// - New builds emitting `<updates>/apply-timing.json` (macOS/Linux and Windows).
// - Existing builds emitting `<updates>/apply.log` without `apply-timing.json`.
// Combines supervisor milestones with replacement `--launch-marks` / `--launch-trace` records.
import { parseLaunchMarks } from "./variant"

export interface UpdateTimingInput {
  applyTimingJson: string | null
  applyLog: string | null
  launchMarksLog: string | null
  launchTraceJsonl: string | null
  clickEpochUs: number
  helperElapsedMs: number
  dllBytes: number
  platform: NodeJS.Platform
  requireLaunchMarks?: boolean
}

export interface UpdateTimingMetrics {
  totalInputReadyMs: number
  totalFirstFrameMs: number
  verifyMs: number
  helperAgeMs: number
  exitMs: number
  identMs: number
  placeMs: number
  spawnMs: number
  readyMs: number
  fullDllHashes: number
  dllBytes: number
  childPid: number | null
  swappedVia: string | null
  txMode: string | null
  readySource: string | null
  hasLaunchMarks: boolean
}

interface ParsedApplyLog {
  helperAgeMs: number | null
  exitMs: number | null
  exitAtUs: number | null
  identAtUs: number | null
  placeAtUs: number | null
  spawnCallMs: number | null
  spawnAtUs: number | null
  readyAtUs: number | null
  childPid: number | null
  swappedVia: string | null
  explicitHashCount: number | null
  usedFastStamp: boolean
}

interface ParsedTrace {
  firstFrameMs: number | null
  inputReadyMs: number | null
}

const HASH_INFER_MIN_DLL_BYTES = 16 * 1024 * 1024
const HASH_INFER_PHASE_MS = 40

/** Computes normalized update-restart metrics from supervisor logs and child launch marks. */
export function parseUpdateTiming(input: UpdateTimingInput): UpdateTimingMetrics {
  const fromJson = input.applyTimingJson ? parseTimingJson(input.applyTimingJson) : null
  const fromLog = input.applyLog ? parseApplyLog(input.applyLog) : null
  const marks = input.launchMarksLog ? parseLaunchMarks(input.launchMarksLog) : new Map()
  const trace = input.launchTraceJsonl ? parseLaunchTrace(input.launchTraceJsonl) : { firstFrameMs: null, inputReadyMs: null }

  const helperAgeMs = firstFinite([fromJson?.helperAgeMs, fromLog?.helperAgeMs]) ?? 0
  const verifyMs = firstFinite([fromJson?.verifyMs]) ?? 0
  const exitMs = firstFinite([fromJson?.exitMs, fromLog?.exitMs]) ?? 0

  const identMs = firstFinite([
    fromJson?.identMs,
    diffUsToMs(fromLog?.exitAtUs ?? 0, fromLog?.identAtUs ?? null),
  ]) ?? 0

  const placeMs = firstFinite([
    fromJson?.placeMs,
    diffUsToMs(fromLog?.identAtUs ?? fromLog?.exitAtUs ?? 0, fromLog?.placeAtUs ?? null),
  ]) ?? 0

  const spawnMs = firstFinite([fromJson?.spawnMs, fromLog?.spawnCallMs]) ?? 0
  const readyMs = firstFinite([
    fromJson?.readyMs,
    diffUsToMs(fromLog?.spawnAtUs ?? fromLog?.placeAtUs ?? null, fromLog?.readyAtUs ?? null),
  ]) ?? 0

  const txMode = fromJson?.txMode ?? null
  const readySource = fromJson?.readySource ?? null
  const swappedVia = fromJson?.swappedVia ?? txMode ?? fromLog?.swappedVia ?? null
  const childPid = fromJson?.childPid ?? fromLog?.childPid ?? null

  const spawnAtMs = firstFinite([
    fromJson?.spawnAtMs,
    fromLog?.spawnAtUs !== null && fromLog?.spawnAtUs !== undefined ? fromLog.spawnAtUs / 1000 : null,
  ])

  const firstFrameMark = marks.get("frame.first.presented")
  const inputReadyMark = marks.get("input.ready")
  const effectiveClickUs = firstFinite([fromJson?.clickEpochUs, input.clickEpochUs]) ?? input.clickEpochUs
  const clickMs = effectiveClickUs / 1000

  const firstFrameFromEpoch = firstFrameMark && firstFrameMark.epochMs >= clickMs
    ? firstFrameMark.epochMs - clickMs
    : null
  const inputReadyFromEpoch = inputReadyMark && inputReadyMark.epochMs >= clickMs
    ? inputReadyMark.epochMs - clickMs
    : null

  const childFirstFrameMs = firstFinite([
    trace.firstFrameMs,
    firstFrameMark ? firstFrameMark.nsSinceCreate / 1e6 : null,
  ])
  const childInputReadyMs = firstFinite([
    trace.inputReadyMs,
    inputReadyMark ? inputReadyMark.nsSinceCreate / 1e6 : null,
  ])

  const hasFirstFrameMark = firstFrameFromEpoch !== null || childFirstFrameMs !== null
  const hasInputReadyMark = inputReadyFromEpoch !== null || childInputReadyMs !== null
  const hasLaunchMarks = hasFirstFrameMark && hasInputReadyMark
  if (input.requireLaunchMarks && !hasLaunchMarks) {
    const missing = [
      !hasFirstFrameMark ? "frame.first.presented" : null,
      !hasInputReadyMark ? "input.ready" : null,
    ].filter(Boolean)
    throw new Error(`missing replacement launch mark(s): ${missing.join(", ")}`)
  }

  // Only consult `apply_done_epoch_us - click_epoch_us` when readiness marks are absent; callers
  // enforcing end-to-end readiness inspect `hasLaunchMarks` and fail loudly on timeout.
  const applyDoneMs = fromJson?.applyDoneEpochUs !== null &&
    fromJson?.applyDoneEpochUs !== undefined &&
    fromJson.applyDoneEpochUs >= effectiveClickUs
    ? (fromJson.applyDoneEpochUs - effectiveClickUs) / 1000
    : null

  const totalFirstFrameMs = firstFinite([
    firstFrameFromEpoch,
    spawnAtMs !== null && childFirstFrameMs !== null ? helperAgeMs + spawnAtMs + childFirstFrameMs : null,
    applyDoneMs,
    input.helperElapsedMs,
  ]) ?? input.helperElapsedMs

  const totalInputReadyMs = firstFinite([
    inputReadyFromEpoch,
    spawnAtMs !== null && childInputReadyMs !== null ? helperAgeMs + spawnAtMs + childInputReadyMs : null,
    applyDoneMs,
    totalFirstFrameMs,
  ]) ?? totalFirstFrameMs

  const fullDllHashes = resolveFullDllHashes({
    fromJson: fromJson?.fullDllHashes ?? null,
    fromLog,
    identMs,
    placeMs,
    dllBytes: input.dllBytes,
    platform: input.platform,
  })

  return {
    totalInputReadyMs: round3(Math.max(0, totalInputReadyMs)),
    totalFirstFrameMs: round3(Math.max(0, totalFirstFrameMs)),
    verifyMs: round3(Math.max(0, verifyMs)),
    helperAgeMs: round3(Math.max(0, helperAgeMs)),
    exitMs: round3(Math.max(0, exitMs)),
    identMs: round3(Math.max(0, identMs)),
    placeMs: round3(Math.max(0, placeMs)),
    spawnMs: round3(Math.max(0, spawnMs)),
    readyMs: round3(Math.max(0, readyMs)),
    fullDllHashes,
    dllBytes: input.dllBytes,
    childPid,
    swappedVia,
    txMode,
    readySource,
    hasLaunchMarks,
  }
}

interface ParsedTimingJson {
  clickEpochUs: number | null
  applyDoneEpochUs: number | null
  helperAgeMs: number | null
  verifyMs: number | null
  exitMs: number | null
  identMs: number | null
  placeMs: number | null
  spawnMs: number | null
  spawnAtMs: number | null
  readyMs: number | null
  readyAtMs: number | null
  fullDllHashes: number | null
  childPid: number | null
  swappedVia: string | null
  txMode: string | null
  readySource: string | null
}

function parseTimingJson(text: string): ParsedTimingJson | null {
  let raw: unknown
  try {
    raw = JSON.parse(text)
  } catch {
    return null
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null
  const obj = raw as Record<string, unknown>
  const delta = asNumberRecord(obj.marks_delta_us)
  const wall = asNumberRecord(obj.marks_realtime_us)

  // Unified `TimingExtra` fields from `rune_update::json::encode_timing_json_pretty_with`.
  const clickUs = finite(obj.click_epoch_us ?? wall["update.click"])
  const applyDoneEpochUs = finite(obj.apply_done_epoch_us)
  const stagedIdentUs = finite(obj.identify_staged_us)
  const priorIdentUs = finite(obj.identify_prior_us)
  const identExtraMs = stagedIdentUs !== null || priorIdentUs !== null
    ? ((stagedIdentUs ?? 0) + (priorIdentUs ?? 0)) / 1000
    : null

  // Fallback to `marks_delta_us` for older builds that omit `TimingExtra`.
  const enteredUs = finite(delta["helper.entered"]) ?? 0
  const oldExitedUs = finite(delta["helper.old_exited"])
  const stagedMarkUs = finite(delta["helper.staged_identified"] ?? delta["helper.identified"])
  const priorMarkUs = finite(delta["helper.prior_identified"])
  const identEndMarkUs = priorMarkUs ?? stagedMarkUs
  const swappedUs = finite(delta["helper.swapped"])
  const spawnStartUs = finite(delta["helper.spawn_start"] ?? delta["helper.spawning"])
  const spawnedUs = finite(delta["helper.spawned"])
  const readyUs = finite(delta["helper.ready_frame"] ?? delta["helper.ready"] ?? delta["helper.ready_main"])
  const verifiedUs = finite(delta["helper.verified"])

  const enteredWallUs = finite(obj.entered_realtime_us ?? wall["helper.entered"])
  const helperAgeFromWall = clickUs !== null && enteredWallUs !== null && enteredWallUs >= clickUs
    ? (enteredWallUs - clickUs) / 1000
    : null

  const explicitHashes = finite(obj.full_dll_hashes ?? obj.full_hashes)
  const hashedByMarks = delta["helper.staged_hashed"] !== undefined || delta["helper.prior_hashed"] !== undefined
    ? (delta["helper.staged_hashed"] !== undefined ? 1 : 0) + (delta["helper.prior_hashed"] !== undefined ? 1 : 0)
    : null

  return {
    clickEpochUs: clickUs,
    applyDoneEpochUs,
    helperAgeMs: firstFinite([usToMs(obj.helper_age_us), helperAgeFromWall]),
    verifyMs: firstFinite([usToMs(obj.verify_quick_us), diffUsToMs(enteredUs, verifiedUs)]),
    exitMs: firstFinite([usToMs(obj.exit_wait_us), diffUsToMs(enteredUs, oldExitedUs)]),
    identMs: firstFinite([identExtraMs, diffUsToMs(oldExitedUs ?? enteredUs, identEndMarkUs)]),
    placeMs: firstFinite([usToMs(obj.place_us), diffUsToMs(identEndMarkUs ?? oldExitedUs ?? enteredUs, swappedUs)]),
    spawnMs: firstFinite([usToMs(obj.spawn_us), diffUsToMs(spawnStartUs ?? swappedUs, spawnedUs)]),
    spawnAtMs: spawnedUs !== null ? spawnedUs / 1000 : null,
    readyMs: firstFinite([usToMs(obj.ready_wait_us), diffUsToMs(spawnedUs, readyUs)]),
    readyAtMs: readyUs !== null ? readyUs / 1000 : null,
    fullDllHashes: explicitHashes ?? hashedByMarks,
    childPid: finite(obj.child_pid),
    swappedVia: typeof obj.swapped_via === "string" ? obj.swapped_via : null,
    txMode: typeof obj.tx_mode === "string" ? obj.tx_mode : null,
    readySource: typeof obj.ready_source === "string" ? obj.ready_source : null,
  }
}

/** Parses Windows/macOS `[pid N] <message> [+<us> us]` lines from `updates/apply.log`. */
export function parseApplyLog(text: string): ParsedApplyLog {
  const out: ParsedApplyLog = {
    helperAgeMs: null,
    exitMs: null,
    exitAtUs: null,
    identAtUs: null,
    placeAtUs: null,
    spawnCallMs: null,
    spawnAtUs: null,
    readyAtUs: null,
    childPid: null,
    swappedVia: null,
    explicitHashCount: null,
    usedFastStamp: false,
  }
  const lineRe = /^\[pid\s+\d+\]\s+(.*?)\s+\[\+(\d+)\s+us\]\s*$/
  for (const raw of text.split(/\r?\n/)) {
    const match = raw.match(lineRe)
    if (!match) continue
    const msg = match[1] ?? ""
    const atUs = Number(match[2])
    if (!Number.isFinite(atUs)) continue

    const ageMatch = msg.match(/\(process age\s+(\d+)\s+us\)/)
    if (ageMatch) out.helperAgeMs = Number(ageMatch[1]) / 1000

    if (/^process\s+\d+\s+exited\b/.test(msg)) {
      out.exitAtUs = atUs
      out.exitMs = atUs / 1000
    }
    if (msg.includes("staged build identified")) out.identAtUs = atUs

    const placeMatch = msg.match(/\bis in place \(([^)]+)\)/)
    if (placeMatch) {
      out.placeAtUs = atUs
      out.swappedVia = placeMatch[1] ?? null
    }
    // macOS supervisor: `swapped <ver> into place via <strategy>`
    const macSwapMatch = msg.match(/\bswapped\b.*\bvia\s+([^\s,)]+)/i)
    if (macSwapMatch) {
      out.placeAtUs = atUs
      out.swappedVia = macSwapMatch[1] ?? null
    }

    const spawnMatch = msg.match(/^started\s+.+?\(pid\s+(\d+)\);\s+spawn took\s+(\d+)\s+us/)
    // macOS supervisor: `<via> launched <dest> (pid <N>)`
    const macLaunchMatch = msg.match(/\blaunched\s+.+\s+\(pid\s+(\d+)\)/i)
    if (spawnMatch) {
      out.childPid = Number(spawnMatch[1])
      out.spawnCallMs = Number(spawnMatch[2]) / 1000
      out.spawnAtUs = atUs
    } else if (macLaunchMatch) {
      out.childPid = Number(macLaunchMatch[1])
      out.spawnAtUs = out.spawnAtUs ?? atUs
    } else if (/^spawned\s+.*pid\s+(\d+)/i.test(msg)) {
      const pidMatch = msg.match(/pid\s+(\d+)/i)
      if (pidMatch) out.childPid = Number(pidMatch[1])
      out.spawnAtUs = atUs
    }

    if (msg.includes("replacement process ready") || msg.includes("ready_frame")) {
      out.readyAtUs = atUs
    }

    if (/bundle\s*stamp|fast\s+identity|0\s+full\s+(?:dll\s+)?hash/i.test(msg)) {
      out.usedFastStamp = true
    }
    const hashMatch = msg.match(/full_dll_hashes=(\d+)/)
    if (hashMatch) out.explicitHashCount = Number(hashMatch[1])
  }
  return out
}

function parseLaunchTrace(text: string): ParsedTrace {
  let firstFrameMs: number | null = null
  let inputReadyMs: number | null = null
  for (const raw of text.split(/\r?\n/)) {
    const trimmed = raw.trim()
    if (!trimmed) continue
    let parsed: unknown
    try {
      parsed = JSON.parse(trimmed)
    } catch {
      continue
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue
    const rec = parsed as Record<string, unknown>
    const marksNs = asNumberRecord(rec.marks_ns)
    const ff = finite(marksNs["frame.first.presented"])
    const ir = finite(marksNs["input.ready"])
    if (ff !== null) firstFrameMs = ff / 1e6
    if (ir !== null) inputReadyMs = ir / 1e6
  }
  return { firstFrameMs, inputReadyMs }
}

function resolveFullDllHashes(args: {
  fromJson: number | null
  fromLog: ParsedApplyLog | null
  identMs: number
  placeMs: number
  dllBytes: number
  platform: NodeJS.Platform
}): number {
  if (args.fromJson !== null) return Math.round(args.fromJson)
  if (args.fromLog?.explicitHashCount !== null && args.fromLog?.explicitHashCount !== undefined) {
    return Math.round(args.fromLog.explicitHashCount)
  }
  if (args.fromLog?.usedFastStamp) return 0
  if (args.platform !== "win32" || args.dllBytes < HASH_INFER_MIN_DLL_BYTES) return 0
  return (args.identMs >= HASH_INFER_PHASE_MS ? 1 : 0) + (args.placeMs >= HASH_INFER_PHASE_MS ? 1 : 0)
}

function asNumberRecord(value: unknown): Record<string, number> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {}
  const out: Record<string, number> = {}
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    if (typeof v === "number" && Number.isFinite(v)) out[k] = v
  }
  return out
}

function finite(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null
}

function usToMs(value: unknown): number | null {
  const n = finite(value)
  return n === null ? null : n / 1000
}

function diffUsToMs(startUs: number | null, endUs: number | null): number | null {
  if (startUs === null || endUs === null) return null
  return endUs >= startUs ? (endUs - startUs) / 1000 : 0
}

function firstFinite(values: Array<number | null | undefined>): number | null {
  for (const v of values) {
    if (typeof v === "number" && Number.isFinite(v)) return v
  }
  return null
}

function round3(value: number): number {
  return Math.round(value * 1000) / 1000
}
