// Parses `RUNE_FRAME_LOG` JSONL produced by `frame-profile` builds:
// - Headless `profile::Log` (`rune-host/src/frame/profile.rs`), fields in milliseconds.
// - Live `live_log` (`rune-host/src/frame/live_log.rs`), fields in nanoseconds.
export interface FrameLogSummary {
  frames: number
  frameP50Ms: number
  frameP95Ms: number
  frameP99Ms: number
  paintCpuMs: number
  encodeMs: number
  commitCpuMs: number
  textCpuMs: number
  viewCpuMs: number
  allocPerFrame: number
  shapedTotal: number
  overBudget83Ms: number
  paintPassesMax: number
  retainedRetryFrames: number
  firstInputFrameMs: number
}

interface ParsedRow {
  ms: number
  paintCpuMs: number | null
  encodeMs: number | null
  commitCpuMs: number | null
  textCpuMs: number | null
  viewCpuMs: number | null
  allocations: number | null
  shaped: number
  paintPasses: number
  retainedRetry: boolean
  hadInput: boolean
}

const BUDGET_120_HZ_MS = 1000 / 120

/** Summarizes a `RUNE_FRAME_LOG` JSONL payload, returning null when no frame rows are present. */
export function summarizeFrameLog(text: string): FrameLogSummary | null {
  const allRows: ParsedRow[] = []
  for (const raw of text.split(/\r?\n/)) {
    const trimmed = raw.trim()
    if (!trimmed) continue
    const parsed = parseRow(trimmed)
    if (parsed) allRows.push(parsed)
  }
  if (allRows.length === 0) return null

  // Skip the first warmup frame when multiple frames ran, matching `profile::Log::summary`.
  const rows = allRows.length > 1 ? allRows.slice(1) : allRows
  const sortedMs = rows.map((r) => r.ms).sort((a, b) => a - b)

  return {
    frames: rows.length,
    frameP50Ms: percentile(sortedMs, 0.5),
    frameP95Ms: percentile(sortedMs, 0.95),
    frameP99Ms: percentile(sortedMs, 0.99),
    paintCpuMs: mean(rows.map((r) => r.paintCpuMs)),
    encodeMs: mean(rows.map((r) => r.encodeMs)),
    commitCpuMs: mean(rows.map((r) => r.commitCpuMs)),
    textCpuMs: mean(rows.map((r) => r.textCpuMs)),
    viewCpuMs: mean(rows.map((r) => r.viewCpuMs)),
    allocPerFrame: mean(rows.map((r) => r.allocations)),
    shapedTotal: rows.reduce((sum, r) => sum + r.shaped, 0),
    overBudget83Ms: rows.filter((r) => r.ms > BUDGET_120_HZ_MS).length,
    paintPassesMax: rows.reduce((max, r) => Math.max(max, r.paintPasses), 0),
    retainedRetryFrames: rows.filter((r) => r.retainedRetry).length,
    firstInputFrameMs: round3(rows.find((r) => r.hadInput)?.ms ?? 0),
  }
}

function parseRow(line: string): ParsedRow | null {
  let obj: unknown
  try {
    obj = JSON.parse(line)
  } catch {
    return null
  }
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) return null
  const rec = obj as Record<string, unknown>

  const paintPasses = num(rec.paint_passes) ?? num(rec.paintPasses) ?? 1
  const why = Array.isArray(rec.why) ? rec.why.filter((w): w is string => typeof w === "string") : []
  const retainedRetry =
    rec.retained_retry === true ||
    rec.retainedRetry === true ||
    (num(rec.retained_retry) ?? num(rec.retainedRetry) ?? 0) > 0 ||
    why.some((w) => w.includes("retained_retry")) ||
    paintPasses > 1
  const hadInput = (num(rec.events) ?? num(rec.inputs) ?? 0) > 0

  const headlessMs = num(rec.ms)
  if (headlessMs !== null) {
    return {
      ms: headlessMs,
      paintCpuMs: num(rec.paint_cpu),
      encodeMs: num(rec.encode_ms),
      commitCpuMs: num(rec.commit_cpu),
      textCpuMs: num(rec.text_cpu),
      viewCpuMs: num(rec.view_cpu),
      allocations: num(rec.allocations),
      shaped: num(rec.shaped) ?? 0,
      paintPasses,
      retainedRetry,
      hadInput,
    }
  }

  const totalNs = num(rec.total)
  if (totalNs === null) return null
  return {
    ms: totalNs / 1e6,
    paintCpuMs: nsToMs(rec.paint),
    encodeMs: nsToMs(rec.encode),
    commitCpuMs: nsToMs(rec.commit),
    textCpuMs: nsToMs(rec.text),
    viewCpuMs: nsToMs(rec.view),
    allocations: num(rec.allocations),
    shaped: num(rec.shaped) ?? 0,
    paintPasses,
    retainedRetry,
    hadInput,
  }
}

function num(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null
}

function nsToMs(value: unknown): number | null {
  const n = num(value)
  return n === null ? null : n / 1e6
}

function mean(values: Array<number | null>): number {
  let sum = 0
  let count = 0
  for (const v of values) {
    if (v === null) continue
    sum += v
    count++
  }
  return count === 0 ? 0 : round3(sum / count)
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1))
  return round3(sorted[idx] ?? 0)
}

function round3(value: number): number {
  return Math.round(value * 1000) / 1000
}
