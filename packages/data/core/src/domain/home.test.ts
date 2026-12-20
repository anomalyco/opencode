import { describe, expect, test } from "bun:test"
import type { ModelStatMetric } from "./model"
import type { RetentionMetricRow } from "./home"

process.env.DATA_DATABASE_HOST = "localhost"
process.env.DATA_DATABASE_USERNAME = "stats"
process.env.DATA_DATABASE_PASSWORD = "stats"

const {
  buildRetentionEntries,
  buildStatsHomeData,
  buildStatsLabData,
  buildStatsModelData,
  normalizeStatRows,
  RANKING_PRODUCT,
} = await import("./home")

test("daily rankings use yesterday while weekly rankings retain seven days and their previous-period change", () => {
  const rows = Array.from({ length: 14 }, (_, index) =>
    [
      { model: "model-a", totalTokens: index === 12 ? 3_000_000_000 : 1_000_000_000 },
      { model: "model-b", totalTokens: index === 12 ? 2_000_000_000 : 4_000_000_000 },
    ].map(
      (item) =>
        ({
          periodKey: `2026-09-${String(index + 1).padStart(2, "0")}`,
          updatedAt: new Date(Date.UTC(2026, 8, index + 1)),
          tier: "Go",
          provider: "test",
          model: item.model,
          sessions: 1,
          uniqueUsers: 1,
          inputTokens: item.totalTokens,
          outputTokens: 0,
          reasoningTokens: 0,
          cacheReadTokens: 0,
          totalTokens: item.totalTokens,
          inputCostMicrocents: 0,
          outputCostMicrocents: 0,
          totalCostMicrocents: 0,
        }) satisfies ModelStatMetric,
    ),
  ).flat()
  const rankings = buildStatsHomeData(rows, [], [], []).leaderboard.Go

  expect(rankings["1D"].map((item) => [item.model, item.tokens, item.change])).toEqual([
    ["model-a", 3, 200],
    ["model-b", 2, -50],
  ])
  expect(rankings["1W"].map((item) => [item.model, item.tokens])).toEqual([
    ["model-b", 26],
    ["model-a", 9],
  ])
  expect(rankings["2M"]).toEqual(rankings["1W"])
})

test("new model days rank individual models and take their share of all tokens", () => {
  const rows = [
    { model: "leader", totalTokens: 50 },
    { model: "launch", totalTokens: 30 },
    { model: "small-a", totalTokens: 10 },
    { model: "small-b", totalTokens: 10 },
  ].map(
    (item) =>
      ({
        periodKey: "2026-11-22",
        updatedAt: new Date(Date.UTC(2026, 10, 22)),
        tier: "Go",
        provider: "test",
        model: item.model,
        sessions: 1,
        uniqueUsers: 1,
        inputTokens: item.totalTokens,
        outputTokens: 0,
        reasoningTokens: 0,
        cacheReadTokens: 0,
        totalTokens: item.totalTokens,
        inputCostMicrocents: 0,
        outputCostMicrocents: 0,
        totalCostMicrocents: 0,
      }) satisfies ModelStatMetric,
  )

  const launch = buildStatsHomeData(rows, [], [], []).newModels.find((item) => item.model === "launch")

  expect(launch?.daily.at(-1)).toMatchObject({ share: 0.3, rank: 2 })
})

test("new models carry their distinct users for each week in the window", () => {
  const row = (periodKey: string, tier: string, uniqueUsers: number) =>
    ({
      periodKey,
      updatedAt: new Date(Date.UTC(2026, 10, 25)),
      tier,
      provider: "test",
      model: "launch",
      sessions: 1,
      uniqueUsers,
      inputTokens: 1,
      outputTokens: 0,
      reasoningTokens: 0,
      cacheReadTokens: 0,
      totalTokens: 1,
      inputCostMicrocents: 0,
      outputCostMicrocents: 0,
      totalCostMicrocents: 0,
    }) satisfies ModelStatMetric
  const days = [row("2026-11-18", "Go", 5), row("2026-11-25", "Go", 5)]
  const weeks = [
    row("2026-W40", "Go", 99),
    row("2026-W47", "Go", 70),
    row("2026-W47", "Free", 30),
    row("2026-W48", "Go", 40),
  ]

  const launch = buildStatsHomeData(days, weeks, [], []).newModels.find((item) => item.model === "launch")

  expect(launch?.weekly).toEqual([
    { week: "2026-11-16", users: 100 },
    { week: "2026-11-23", users: 40 },
  ])
})

describe("weekly series", () => {
  const days = Array.from({ length: 18 }, (_, index) => `2026-11-${String(index + 1).padStart(2, "0")}`).flatMap(
    (key) => [metric(key, "model-a", 1_000_000_000_000, 4), metric(key, "model-b", 2_000_000_000_000, 4)],
  )
  const weeks = [
    metric("2026-W44", "model-a", 9_000_000_000_000, 7),
    metric("2026-W47", "model-a", 3_000_000_000_000, 5),
    metric("2026-W47", "model-b", 1_000_000_000_000, 6),
  ]
  const data = buildStatsHomeData(days, weeks, [], [])

  test("covers the last 20 ISO weeks, the current one ending at the latest day", () => {
    expect(data.weekly.usage).toHaveLength(20)
    expect(data.weekly.usage[0]).toMatchObject({ start: "2026-07-06", end: "2026-07-12", date: "JUL 6 - JUL 12" })
    expect(data.weekly.usage.at(-4)).toMatchObject({ start: "2026-10-26", end: "2026-11-01", date: "OCT 26 - NOV 1" })
    expect(data.weekly.usage.at(-1)).toMatchObject({ start: "2026-11-16", end: "2026-11-18", date: "NOV 16 - NOV 18" })
    expect(data.weekly.market.at(-1)).toMatchObject({ start: "2026-11-16", end: "2026-11-18", total: 4 })
    expect(data.usage.Go["2M"].at(-1)).toMatchObject({ start: "2026-11-18", end: "2026-11-18", date: "NOV 18" })
  })

  test("reads weekly users from week rows instead of summing days", () => {
    expect(data.weekly.users.at(-1)?.segments).toEqual([
      { model: "model-a", value: 5 },
      { model: "model-b", value: 6 },
      { model: "Other", value: 0 },
    ])
  })

  test("stacks models in the daily order", () => {
    expect(data.weekly.usage.at(-1)?.segments).toEqual([
      { model: "model-b", value: 1 },
      { model: "model-a", value: 3 },
      { model: "Other", value: 0 },
    ])
  })

  test("colors past leaders that fell out of the past 7 days' top models", () => {
    const past = buildStatsHomeData(days, [...weeks, metric("2026-W32", "model-c", 50_000_000_000_000, 9)], [], [])
    expect(past.weekly.usage.find((point) => point.start === "2026-08-03")?.segments).toEqual([
      { model: "model-b", value: 0 },
      { model: "model-a", value: 0 },
      { model: "model-c", value: 50 },
      { model: "Other", value: 0 },
    ])
    expect(past.usage.Go["2M"].at(-1)?.segments.map((segment) => segment.model)).toEqual([
      "model-b",
      "model-a",
      "Other",
    ])
  })

  test("parses ISO week keys across year boundaries", () => {
    expect(
      ["2025-W01", "2026-W53", "2027-W01"].map((key) =>
        new Date(normalizeStatRows([metric(key, "model-a", 1, 1)])[0]!.periodStart).toISOString().slice(0, 10),
      ),
    ).toEqual(["2024-12-30", "2026-12-28", "2027-01-04"])
  })

  function metric(periodKey: string, model: string, totalTokens: number, uniqueUsers: number) {
    return {
      periodKey,
      updatedAt: new Date("2026-11-18T12:00:00.000Z"),
      tier: "Go",
      provider: "test",
      model,
      sessions: 1,
      uniqueUsers,
      inputTokens: totalTokens,
      outputTokens: 0,
      reasoningTokens: 0,
      cacheReadTokens: 0,
      totalTokens,
      inputCostMicrocents: 0,
      outputCostMicrocents: 0,
      totalCostMicrocents: 0,
    } satisfies ModelStatMetric
  }
})

describe("model usage attribution", () => {
  const row = {
    periodKey: "2026-09-27",
    updatedAt: new Date("2026-09-28T00:00:00.000Z"),
    tier: "Go",
    provider: "unknown",
    model: "longcat-2.5-preview",
    sessions: 1,
    uniqueUsers: 1,
    inputTokens: 50,
    outputTokens: 50,
    reasoningTokens: 0,
    cacheReadTokens: 0,
    totalTokens: 100,
    inputCostMicrocents: 0,
    outputCostMicrocents: 0,
    totalCostMicrocents: 0,
  }

  test("shows historical LongCat usage under Meituan", () => {
    expect(normalizeStatRows([row])).toMatchObject([{ provider: "meituan", model: "longcat-2.5-preview" }])
  })

  test("pools seven days of Zen, Go and Free for speed without publishing request counts", () => {
    const sample = { ...row, provider: "meituan", requests: 250, avgOutputTps: 100, avgTtfbMs: 200 }
    const usage = [
      sample,
      { ...sample, periodKey: "2026-09-19", tier: "Free", requests: 1 },
      { ...sample, tier: "Free", avgOutputTps: 60 },
    ]
    const paid = { ...sample, tier: "Zen", periodKey: "2026-09-21", requests: 500, avgOutputTps: 40, avgTtfbMs: 100 }
    const zen = [
      paid,
      { ...paid, model: "too-small", requests: 999 },
      { ...paid, model: "too-small", periodKey: "2026-09-20", requests: 10_000 },
      { ...paid, model: "zen-only", requests: 1_000 },
    ]
    const home = buildStatsHomeData([...usage, ...zen], [], [], [])
    expect(home.speed).toEqual([
      { model: sample.model, provider: "meituan", author: "Meituan", tps: 60, ttfbMs: 150 },
      { model: "zen-only", provider: "meituan", author: "Meituan", tps: 40, ttfbMs: 100 },
    ])
    expect(home.leaderboard["All Users"]["1W"].map((entry) => entry.model)).toContain("zen-only")
    expect(home.leaderboard.Go["1W"].map((entry) => entry.model)).toEqual([sample.model])
  })

  test("keeps Zen out of token rankings, launches and market share but includes it in users and comparisons", () => {
    const go = { ...row, provider: "meituan", totalTokens: 1e12 }
    const free = { ...go, tier: "Free", totalTokens: 2e12 }
    const paid = { ...go, tier: "Zen", model: "zen-only", provider: "lab", totalTokens: 9e12, uniqueUsers: 100 }
    const days = [go, free, { ...go, periodKey: "2026-09-26" }]
    const weekly = (rows: ModelStatMetric[]) => rows.map((item) => ({ ...item, periodKey: "2026-W39" }))
    const before = buildStatsHomeData(days, weekly(days), [], [])
    const mixed = [...days, paid, { ...paid, periodKey: "2026-09-26" }]
    const home = buildStatsHomeData(mixed, weekly(mixed), [], [])

    expect(home.usage[RANKING_PRODUCT]["2M"].at(-1)?.segments[0]?.value).toBe(3)
    expect(home.usage[RANKING_PRODUCT]).toEqual(before.usage[RANKING_PRODUCT])
    expect(home.weekly.usage).toEqual(before.weekly.usage)
    expect(home.leaderboard[RANKING_PRODUCT]).toEqual(before.leaderboard[RANKING_PRODUCT])
    expect(home.newModels).toEqual(before.newModels)
    expect(home.market).toEqual(before.market)
    expect(home.weekly.market).toEqual(before.weekly.market)
    expect(home.users["All Users"]["2M"].at(-1)?.segments[0]).toEqual({ model: paid.model, value: 100 })
    expect(home.weekly.users.at(-1)?.segments[0]?.model).toBe(paid.model)
    expect(home.leaderboard["All Users"]["1W"][0]?.model).toBe(paid.model)
  })

  test("uses the combined rollup once while keeping Go and Zen independently filterable", () => {
    const go = { ...row, provider: "meituan", totalTokens: 1e12, inputTokens: 100, uniqueUsers: 4 }
    const free = { ...go, tier: "Free", uniqueUsers: 2 }
    const zen = { ...go, tier: "Zen", totalTokens: 2e12, inputTokens: 0, cacheReadTokens: 600, uniqueUsers: 5 }
    const all = {
      ...go,
      tier: "all",
      totalTokens: 4e12,
      inputTokens: 200,
      cacheReadTokens: 600,
      uniqueUsers: 8,
      sessions: 2,
      totalCostMicrocents: 200_000_000,
    }
    const days = [{ ...go, periodKey: "2026-09-26" }, go, free, zen, all]
    const weeks = [go, free, zen, all].map((item) => ({ ...item, periodKey: "2026-W39" }))
    const home = buildStatsHomeData(days, weeks, [], [])
    expect(home.usage["All Users"]["2M"].at(-1)?.segments[0]?.value).toBe(4)
    expect(home.users["All Users"]["2M"].at(-1)?.segments[0]?.value).toBe(8)
    expect(home.weekly.users.at(-1)?.segments[0]?.value).toBe(8)
    expect(home.weekly.market.at(-1)?.total).toBe(2)
    expect(home.leaderboard[RANKING_PRODUCT]["1W"][0]?.tokens).toBe(3000)
    expect(home.newModels[0]?.tokens).toBe(3e12)
    expect(home.leaderboard["All Users"]["1W"][0]?.tokens).toBe(5000)
    expect(home.leaderboard.Go["1W"][0]?.tokens).toBe(2000)
    expect(home.leaderboard.Zen["1W"][0]?.tokens).toBe(2000)
    expect(home.cacheRatio["All Users"][0]?.ratio).toBe(66.7)
    expect(home.cacheRatio.Go[0]?.ratio).toBe(0)
    expect(home.cacheRatio.Zen[0]?.ratio).toBe(100)
    expect(home.sessionCost["All Users"][0]?.cost).toBe(0.6667)
    expect(buildStatsModelData(go.model, days, weeks, [])?.totals).toMatchObject({
      tokens: 5e12,
      uniqueUsers: 12,
      sessions: 3,
      cacheRatio: 66.7,
    })
    expect(buildStatsLabData("meituan", days, weeks, [])?.totals.tokens).toBe(5e12)
  })

  test("keeps low-volume and slow-streaming candidates for the independent speed rankings", () => {
    const sample = { ...row, requests: 1_000, avgOutputTps: 100, avgTtfbMs: 200 }
    const popular = Array.from({ length: 41 }, (_, i) => ({ ...sample, model: `popular-${i}` }))
    const zen = [
      { ...sample, tier: "Zen", model: "fast-start", totalTokens: 1, avgOutputTps: 10, avgTtfbMs: 20 },
      { ...sample, tier: "Zen", model: "fast-stream", totalTokens: 1, avgOutputTps: 200 },
    ]
    const home = buildStatsHomeData([...popular, ...zen], [], [], [])
    expect(home.speed).toHaveLength(43)
    expect(home.speed.map((entry) => entry.model)).toContain("fast-start")
    expect(home.speed.map((entry) => entry.model)).toContain("fast-stream")
  })

  test("prefers recomputed rows over stale unknown dimensions", () => {
    expect(normalizeStatRows([row, { ...row, provider: "meituan" }])).toMatchObject([
      { provider: "meituan", totalTokens: 100 },
    ])
  })

  test("keeps unknown usage when a different lab has the same model name", () => {
    expect(normalizeStatRows([row, { ...row, provider: "another-lab" }])).toHaveLength(2)
  })

  test("ignores zero-token rows so unrouted models and labs do not resolve to empty pages", () => {
    const zeroTokenRow: ModelStatMetric = {
      ...row,
      periodKey: "2026-09-14",
      provider: "ghost-lab",
      model: "unrouted-model-1.0",
      sessions: 14,
      uniqueUsers: 0,
      inputTokens: 0,
      outputTokens: 0,
      totalTokens: 0,
    }
    const zeroTokenWeek: ModelStatMetric = { ...zeroTokenRow, periodKey: "2026-W38" }

    expect(normalizeStatRows([zeroTokenRow])).toEqual([])
    expect(buildStatsModelData("unrouted-model-1-0", [row, zeroTokenRow], [zeroTokenWeek], [], "ghost-lab")).toBeNull()
    expect(buildStatsLabData("ghost-lab", [row, zeroTokenRow], [zeroTokenWeek], [])).toBeNull()
    expect(buildStatsModelData("longcat-2.5-preview", [row, zeroTokenRow], [], [], "meituan")).toMatchObject({
      model: "longcat-2.5-preview",
      totals: { tokens: 100 },
    })
  })
})

describe("retention aggregates", () => {
  test("uses combined cohorts as they arrive, falling back to Go by week rather than by model", () => {
    const [old, recent] = cohorts("model-a", "lab", 2, 30, 10)
    const entries = buildRetentionEntries([
      old!,
      recent!,
      { ...recent!, model: "no-longer-eligible" },
      { ...recent!, tier: "Zen", eligibleUsers: 10 },
      { ...recent!, tier: "all", eligibleUsers: 35, retainedUsers: 16 },
    ])
    expect(entries).toMatchObject([{ model: "model-a", eligibleUserWeeks: 65, retainedUserWeeks: 26, rate: 40 }])
  })

  test("pools the latest seven weekly cohorts and ranks models above the sample floor", () => {
    const rows = [
      ...cohorts("model-a", "provider-a", 8, 20, 10),
      ...cohorts("model-b", "provider-b", 8, 20, 12),
      ...cohorts("small-model", "provider-c", 8, 10, 9),
    ]
    const entries = buildRetentionEntries(rows)

    expect(entries.find((item) => item.model === "model-a")).toMatchObject({
      eligibleUserWeeks: 140,
      retainedUserWeeks: 70,
      rate: 50,
      rank: 2,
    })
    expect(entries.find((item) => item.model === "model-b")).toMatchObject({
      eligibleUserWeeks: 140,
      retainedUserWeeks: 84,
      rate: 60,
      rank: 1,
    })
    expect(entries.find((item) => item.model === "small-model")).toMatchObject({
      eligibleUserWeeks: 70,
      retainedUserWeeks: 63,
      rate: 90,
      rank: null,
    })
  })
})

function cohorts(model: string, provider: string, count: number, eligibleUsers: number, retainedUsers: number) {
  return Array.from({ length: count }, (_, index) => ({
    cohortDate: `2026-08-${String(index + 1).padStart(2, "0")}`,
    tier: "Go",
    updatedAt: Date.UTC(2026, 7, index + 9),
    provider,
    model,
    eligibleUsers,
    retainedUsers,
  })) satisfies RetentionMetricRow[]
}
