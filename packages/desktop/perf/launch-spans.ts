// Startup spans from launch traces. A run with `--launch-trace <file>` records Rune's startup spans
// (`rune::marks::record_spans`): each step after the first frame (the app's `on_ready`, the OS
// hooks, the GPU's start and hand-over) as a `startup.<step>.begin` and a `startup.<step>.end` mark in
// its line's `marks_ns`, how it went as a note under the step's name, and the first input a person
// gave (`startup.input.first`, a point with its kind as a note). This pairs them per launch and
// summarises them across launches: one group per file, so record cold and warm launches to files of
// their own.
//
//   bun perf/launch-spans.ts cold.jsonl warm.jsonl      # a summary per file
//   bun perf/launch-spans.ts --each warm.jsonl          # and every launch's spans
//   bun perf/launch-spans.ts --json cold.jsonl          # the summary as JSON
//
// A span is the `.begin` and `.end` of one step: nothing else pairs. A step with one of the two, or
// only an outcome (`startup.gpu.start` skipped on a CPU-only window), is unavailable in that launch,
// never zero. Spans nest (`startup.hooks` holds each `startup.hook.*`; `startup.gpu.start` holds the
// warm copy, the spawn and may hold `startup.dxgi_probe`) and some end on another thread
// (`startup.gpu.spawn` ends as the GPU thread starts, `startup.gpu.ready.<n>` are the GPU-ready
// wakes): each shows the tightest span it falls in, and no total is summed from them.
//
// A line counts when it is a whole v1 record of a launch that drew a frame and recorded spans. A
// launch handed to a running copy (`windows: 0`), a run without a first frame (headless, failed) and a
// build that records no spans are listed as skipped; of two lines with one pid, the last counts.
import { readFileSync } from "node:fs"

type Rec = { v?: number; pid?: number; windows?: number; renderer?: string; marks_ns?: Record<string, number>; notes?: Record<string, string> }
type Span = { step: string; begin?: number; end?: number; outcome?: string; state: "ok" | "no_end" | "no_begin" | "reversed" | "outcome_only"; parent?: string }
type Launch = { pid: number; renderer: string; firstFrame: number; spans: Span[]; input?: { at: number; kind: string; during: string[] } }

const args = process.argv.slice(2)
const each = args.includes("--each")
const asJson = args.includes("--json")
const files = args.filter((a) => !a.startsWith("--"))
if (files.length === 0) {
  console.error("usage: bun perf/launch-spans.ts [--each] [--json] <launch-trace.jsonl>...")
  process.exit(2)
}

const ms = (ns: number) => ns / 1e6
const fmt = (ns: number | undefined) => (ns === undefined ? "-" : ms(ns).toFixed(2))
const quantile = (sorted: number[], q: number) => {
  if (sorted.length === 0) return undefined
  const at = (sorted.length - 1) * q
  const lo = Math.floor(at)
  const hi = Math.ceil(at)
  return sorted[lo]! + (sorted[hi]! - sorted[lo]!) * (at - lo)
}

/** A launch's spans: every `startup.<step>` with a mark or an outcome, each `.begin` with its own `.end`. */
function pair(marks: Record<string, number>, notes: Record<string, string>): Span[] {
  const steps = new Set<string>()
  for (const name of Object.keys(marks)) {
    const step = name.match(/^(startup\..+)\.(begin|end)$/)?.[1]
    if (step) steps.add(step)
  }
  for (const key of Object.keys(notes)) if (key.startsWith("startup.") && key !== "startup.input.first") steps.add(key)
  const spans: Span[] = [...steps].map((step) => {
    const begin = marks[`${step}.begin`]
    const end = marks[`${step}.end`]
    const outcome = notes[step]
    const state: Span["state"] =
      begin === undefined && end === undefined ? "outcome_only" : begin === undefined ? "no_begin" : end === undefined ? "no_end" : end < begin ? "reversed" : "ok"
    return { step, begin, end, outcome, state }
  })
  const ok = spans.filter((s) => s.state === "ok")
  for (const s of ok) {
    // The tightest other span that holds this one: where its time is already counted.
    const holders = ok.filter((o) => o !== s && o.begin! <= s.begin! && s.end! <= o.end! && !(o.begin === s.begin && o.end === s.end && o.step > s.step))
    holders.sort((a, b) => a.end! - a.begin! - (b.end! - b.begin!) || a.step.localeCompare(b.step))
    s.parent = holders[0]?.step
  }
  spans.sort((a, b) => (a.begin ?? a.end ?? Infinity) - (b.begin ?? b.end ?? Infinity) || a.step.localeCompare(b.step))
  return spans
}

type Skip = "malformed" | "not_v1" | "forwarded" | "no_first_frame" | "no_spans"
function group(file: string) {
  const skipped: Record<Skip, number> = { malformed: 0, not_v1: 0, forwarded: 0, no_first_frame: 0, no_spans: 0 }
  const byPid = new Map<number, Launch>()
  let replaced = 0
  for (const line of readFileSync(file, "utf8").split(/\r?\n/)) {
    if (!line.trim()) continue
    let rec: Rec
    try {
      rec = JSON.parse(line)
    } catch {
      skipped.malformed++
      continue
    }
    if (rec.v !== 1 || typeof rec.marks_ns !== "object" || rec.marks_ns === null) {
      skipped.not_v1++
      continue
    }
    if (rec.windows === 0) {
      skipped.forwarded++
      continue
    }
    const marks = rec.marks_ns
    const notes = rec.notes ?? {}
    const firstFrame = marks["frame.first.presented"]
    if (firstFrame === undefined) {
      skipped.no_first_frame++
      continue
    }
    const spans = pair(marks, notes)
    if (!Object.keys(marks).some((n) => n.startsWith("startup.") && n.endsWith(".begin"))) {
      skipped.no_spans++
      continue
    }
    const inputAt = marks["startup.input.first"]
    const input =
      inputAt === undefined
        ? undefined
        : { at: inputAt, kind: notes["startup.input.first"] ?? "unknown", during: spans.filter((s) => s.state === "ok" && s.begin! <= inputAt && inputAt <= s.end!).map((s) => s.step) }
    const pid = rec.pid ?? -1
    if (byPid.has(pid)) replaced++
    byPid.set(pid, { pid, renderer: rec.renderer ?? "default", firstFrame, spans, input })
  }
  return { file, launches: [...byPid.values()], skipped, replaced }
}

function summary(g: ReturnType<typeof group>) {
  const steps = new Map<string, { begins: number[]; durations: number[]; unavailable: Record<string, number>; outcomes: Record<string, number>; parents: Record<string, number> }>()
  for (const l of g.launches) {
    for (const s of l.spans) {
      const row = steps.get(s.step) ?? { begins: [], durations: [], unavailable: {}, outcomes: {}, parents: {} }
      steps.set(s.step, row)
      if (s.outcome) row.outcomes[s.outcome] = (row.outcomes[s.outcome] ?? 0) + 1
      if (s.state !== "ok") {
        row.unavailable[s.state] = (row.unavailable[s.state] ?? 0) + 1
        continue
      }
      row.begins.push(s.begin! - l.firstFrame)
      row.durations.push(s.end! - s.begin!)
      const parent = s.parent ?? "(none)"
      row.parents[parent] = (row.parents[parent] ?? 0) + 1
    }
  }
  const rows = [...steps.entries()].map(([step, r]) => {
    const d = [...r.durations].sort((a, b) => a - b)
    const b = [...r.begins].sort((a, b) => a - b)
    const parent = Object.entries(r.parents).sort((x, y) => y[1] - x[1])[0]?.[0]
    return {
      step,
      paired: d.length,
      // A launch where the step left no trace at all is unavailable too.
      unavailable: { ...r.unavailable, absent: g.launches.length - d.length - Object.values(r.unavailable).reduce((a, n) => a + n, 0) },
      begin_after_first_frame_ms: quantile(b, 0.5) === undefined ? null : ms(quantile(b, 0.5)!),
      median_ms: quantile(d, 0.5) === undefined ? null : ms(quantile(d, 0.5)!),
      p25_ms: quantile(d, 0.25) === undefined ? null : ms(quantile(d, 0.25)!),
      p75_ms: quantile(d, 0.75) === undefined ? null : ms(quantile(d, 0.75)!),
      min_ms: d.length ? ms(d[0]!) : null,
      max_ms: d.length ? ms(d[d.length - 1]!) : null,
      outcomes: r.outcomes,
      within: parent === "(none)" ? null : (parent ?? null),
    }
  })
  rows.sort((a, b) => (a.begin_after_first_frame_ms ?? Infinity) - (b.begin_after_first_frame_ms ?? Infinity) || a.step.localeCompare(b.step))
  const inputs = g.launches.flatMap((l) => (l.input ? [{ ...l.input, after: l.input.at - l.firstFrame }] : []))
  const kinds: Record<string, number> = {}
  const during: Record<string, number> = {}
  for (const i of inputs) {
    kinds[i.kind] = (kinds[i.kind] ?? 0) + 1
    for (const s of i.during) during[s] = (during[s] ?? 0) + 1
  }
  const after = inputs.map((i) => i.after).sort((a, b) => a - b)
  return {
    file: g.file,
    launches: g.launches.length,
    renderers: [...new Set(g.launches.map((l) => l.renderer))],
    skipped: g.skipped,
    replaced_same_pid: g.replaced,
    steps: rows,
    first_input: {
      launches: inputs.length,
      none: g.launches.length - inputs.length,
      kinds,
      median_after_first_frame_ms: quantile(after, 0.5) === undefined ? null : ms(quantile(after, 0.5)!),
      during_span: during,
    },
  }
}

const groups = files.map(group)
const sums = groups.map(summary)
if (asJson) {
  console.log(JSON.stringify(sums, null, 2))
  process.exit(0)
}
const n = (v: number | null) => (v === null ? "-" : v.toFixed(2))
for (const [i, s] of sums.entries()) {
  const skips = Object.entries(s.skipped).filter(([, c]) => c > 0).map(([k, c]) => `${k} ${c}`)
  console.log(`\n${s.file}: ${s.launches} launches (${s.renderers.join(", ") || "-"})${skips.length ? `, skipped: ${skips.join(", ")}` : ""}${s.replaced_same_pid ? `, ${s.replaced_same_pid} replaced by a later line of the same pid` : ""}`)
  if (s.launches === 0) continue
  console.log("  step                                  paired  unavail  begin+ms  median    p25     p75     min     max    within / outcomes")
  for (const r of s.steps) {
    const un = Object.entries(r.unavailable).filter(([, c]) => c > 0).map(([k, c]) => `${k} ${c}`).join(" ")
    const outcomes = Object.entries(r.outcomes).map(([k, c]) => `${k} ${c}`).join(", ")
    const unCount = Object.values(r.unavailable).reduce((a, c) => a + c, 0)
    console.log(
      `  ${r.step.padEnd(38)}${String(r.paired).padStart(6)}${String(unCount).padStart(9)}${n(r.begin_after_first_frame_ms).padStart(10)}${n(r.median_ms).padStart(8)}${n(r.p25_ms).padStart(8)}${n(r.p75_ms).padStart(8)}${n(r.min_ms).padStart(8)}${n(r.max_ms).padStart(8)}    ${r.within ? `in ${r.within}` : ""}${r.within && outcomes ? "; " : ""}${outcomes}${un ? ` [${un}]` : ""}`,
    )
  }
  const fi = s.first_input
  const kinds = Object.entries(fi.kinds).map(([k, c]) => `${k} ${c}`).join(", ")
  const during = Object.entries(fi.during_span).map(([k, c]) => `${k} ${c}`).join(", ")
  console.log(`  first input: ${fi.launches} launches${kinds ? ` (${kinds})` : ""}, none in ${fi.none}; median ${n(fi.median_after_first_frame_ms)} ms after the first frame${during ? `; during ${during}` : ""}`)
  console.log("  Spans nest and some cross threads: their times are not summed.")
  if (!each) continue
  for (const l of groups[i]!.launches) {
    console.log(`  pid ${l.pid}: first frame ${fmt(l.firstFrame)} ms`)
    const depth = (s: Span): number => (s.parent ? 1 + depth(l.spans.find((o) => o.step === s.parent)!) : 0)
    for (const s of l.spans) {
      const time = s.state === "ok" ? `${fmt(s.end! - s.begin!)} ms at +${fmt(s.begin! - l.firstFrame)}` : `unavailable (${s.state})`
      console.log(`    ${"  ".repeat(depth(s))}${s.step} ${time}${s.outcome ? ` ${s.outcome}` : ""}`)
    }
    if (l.input) console.log(`    first input ${l.input.kind} at +${fmt(l.input.at - l.firstFrame)}${l.input.during.length ? ` during ${l.input.during.join(", ")}` : ""}`)
  }
}