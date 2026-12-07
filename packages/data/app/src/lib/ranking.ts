// How the Benchmarks and Model Speed sections and their share cards rank and filter models. Kept apart from
// benchmarks.ts, which the server's page data imports: sharing that module with the share cards left the Worker build
// exporting an undeclared ssr_exports.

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
  return sorted
}

export function formatTtfb(ms: number) {
  if (ms < 1000) return `${Math.round(ms)}ms`
  return `${(ms / 1000).toFixed(2)}s`
}
