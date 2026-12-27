import {
  formatCatalogLabName,
  modelPagePath,
  type ModelCatalog,
  type ModelCatalogBenchmark,
} from "../routes/model-catalog"

export type BenchmarkId = (typeof definitions)[number]["id"]

export type BenchmarkEntry = {
  id: string
  model: string
  name: string
  lab: string
  author: string
  path: string
  openWeights: boolean
  score: number
  metric?: string
  releaseDate?: string
  costInput?: number
  costOutput?: number
}

export type BenchmarkSeries = {
  id: BenchmarkId
  label: string
  entries: BenchmarkEntry[]
}

const definitions = [
  { id: "deepswe-1.1", label: "DeepSWE 1.1" },
  { id: "swe-bench-pro", label: "SWE-Bench Pro" },
  { id: "terminal-bench-2.1", label: "Terminal-Bench 2.1" },
  { id: "humanitys-last-exam", label: "Humanity's Last Exam" },
  { id: "gpqa-diamond", label: "GPQA Diamond" },
  { id: "browsecomp", label: "BrowseComp" },
] as const

function matches(benchmark: ModelCatalogBenchmark, id: BenchmarkId) {
  const name = benchmark.name.toLowerCase().replace(/[\s'’‐‑–-]/g, "")
  if (id === "deepswe-1.1") return versioned(name, benchmark.version, "deepswe", "1.1")
  if (id === "terminal-bench-2.1") return versioned(name, benchmark.version, "terminalbench", "2.1")
  // SWE-Bench Pro v2 removed tasks and changed grading. The original public set is also
  // reported without a version, unlike DeepSWE and Terminal-Bench.
  if (id === "swe-bench-pro") {
    if (benchmark.version && !/^v?1(?:\.0)?$/i.test(benchmark.version)) return false
    if (/^(hard|private)/i.test(benchmark.dataset ?? "")) return false
    if (benchmark.metric === "pass@1" && benchmark.score < 20) return false
  }
  if (id === "humanitys-last-exam" && /text[- ]only/i.test(benchmark.dataset ?? "")) return false
  if (id === "browsecomp" && /subset/i.test(benchmark.dataset ?? "")) return false
  return name === id.replaceAll("-", "")
}

// Some labs put the version in the name, others publish it separately.
function versioned(name: string, version: string | undefined, base: string, expected: string) {
  const explicit = version?.replace(/^v/i, "")
  if (explicit && explicit !== expected) return false
  return name === base ? explicit === expected : name === base + expected || name === base + "v" + expected
}

export function buildBenchmarkSeries(catalog: ModelCatalog): BenchmarkSeries[] {
  return definitions
    .map((def) => {
      const scored = catalog.models.flatMap((entry) => {
        const hits = entry.benchmarks.filter((b) => matches(b, def.id))
        if (hits.length === 0) return []
        const best = hits.toSorted((a, b) => b.score - a.score)[0]!
        return [
          {
            id: entry.id,
            model: entry.slug,
            name: entry.name,
            lab: entry.lab,
            author: formatCatalogLabName(entry.lab),
            path: modelPagePath(catalog, entry.lab, entry.slug),
            openWeights: entry.openWeights,
            score: Math.round(best.score * 10) / 10,
            metric: best.metric,
            releaseDate: entry.releaseDate,
            costInput: entry.cost?.input,
            costOutput: entry.cost?.output,
          } satisfies BenchmarkEntry,
        ]
      })

      const sorted = scored.toSorted((a, b) => b.score - a.score || a.name.localeCompare(b.name))
      const seen = new Set<string>()
      const deduped = sorted.filter((item) => {
        if (
          item.name.includes("Preview") &&
          sorted.some(
            (other) =>
              other.id !== item.id &&
              !other.name.includes("Preview") &&
              other.lab === item.lab &&
              other.score === item.score,
          )
        ) {
          return false
        }
        if (seen.has(item.name)) return false
        seen.add(item.name)
        return true
      })

      return {
        id: def.id,
        label: def.label,
        entries: deduped,
      }
    })
    .filter((series) => series.entries.length > 0)
}
