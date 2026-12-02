import {
  formatCatalogLabName,
  modelPagePath,
  type ModelCatalog,
  type ModelCatalogBenchmark,
} from "../routes/model-catalog"

export type BenchmarkId =
  | "swe-bench-pro"
  | "terminal-bench-2.1"
  | "deepswe-1.1"
  | "humanitys-last-exam"
  | "gpqa-diamond"
  | "browsecomp"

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

const definitions: readonly {
  id: BenchmarkId
  label: string
  match: (benchmark: ModelCatalogBenchmark) => boolean
}[] = [
  {
    id: "swe-bench-pro",
    label: "SWE-Bench Pro",
    match: (b) => b.name === "SWE-Bench Pro" && !(b.metric === "pass@1" && b.score < 20),
  },
  {
    id: "terminal-bench-2.1",
    label: "Terminal-Bench 2.1",
    match: (b) => b.name === "Terminal-Bench" && b.version === "2.1",
  },
  {
    id: "deepswe-1.1",
    label: "DeepSWE 1.1",
    match: (b) => b.name === "DeepSWE" && b.version === "1.1",
  },
  {
    id: "humanitys-last-exam",
    label: "Humanity's Last Exam",
    match: (b) => b.name === "Humanity's Last Exam",
  },
  {
    id: "gpqa-diamond",
    label: "GPQA Diamond",
    match: (b) => b.name === "GPQA Diamond",
  },
  {
    id: "browsecomp",
    label: "BrowseComp",
    match: (b) => b.name === "BrowseComp",
  },
]

export function buildBenchmarkSeries(catalog: ModelCatalog): BenchmarkSeries[] {
  return definitions
    .map((def) => {
      const scored = catalog.models.flatMap((entry) => {
        const hits = entry.benchmarks.filter(def.match)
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

export type WeightFilter = "all" | "open" | "proprietary"
export type SpeedMetric = "tps" | "ttft"

// The Benchmarks and Model Speed sections show their top ten, and so do their share cards.
export const rankLimit = 10

export function filterWeights<T extends { openWeights: boolean }>(items: T[], weight: WeightFilter) {
  if (weight === "open") return items.filter((item) => item.openWeights)
  if (weight === "proprietary") return items.filter((item) => !item.openWeights)
  return items
}

export function speedRanking<T extends { openWeights: boolean; tps: number; ttfbMs: number }>(
  items: T[],
  metric: SpeedMetric,
  weight: WeightFilter,
) {
  const filtered = filterWeights(items, weight)
  const sorted =
    metric === "tps"
      ? filtered.toSorted((a, b) => b.tps - a.tps || a.ttfbMs - b.ttfbMs)
      : filtered.toSorted((a, b) => a.ttfbMs - b.ttfbMs || b.tps - a.tps)
  return sorted.slice(0, rankLimit)
}

export function formatTtfb(ms: number) {
  if (ms < 1000) return `${Math.round(ms)}ms`
  return `${(ms / 1000).toFixed(2)}s`
}
