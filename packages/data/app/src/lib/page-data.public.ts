// `vite dev` without the database variables: the home page reads the live site's public JSON
// (opencode.ai/data/index.json) and maps it back to HomePageData, so UI work needs no credentials.
// The JSON leaves out new models and lab paths, so those sections render empty.
import { buildBenchmarkSeries } from "./benchmarks"
import type { HomePageData } from "./page-data"
import { loadModelCatalog, modelPagePath } from "../routes/model-catalog"

const source = "https://opencode.ai/data/index.json"
const DAY_MS = 86_400_000
const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]

type Series = { date: string; total: number; models: Record<string, number> }[]
type Market = { date: string; tokens: number; labs: { lab: string; tokens: number; sharePercent: number }[] }[]
type Leader = {
  rank: number
  model: string
  name: string
  lab: string
  page: string
  tokens: number
  changePercent?: number | null
}
type PublicHome = {
  updatedAt: string | null
  leaderboard: { pastWeek: Leader[]; pastDay: Leader[] }
  dailyTokens: Series
  dailyUniqueUsers: Series
  weeklyTokens: Series
  weeklyUniqueUsers: Series
  weeklyRetention: {
    rank: number | null
    model: string
    name: string
    page: string
    retentionPercent: number
    eligibleUserWeeks: number
    retainedUserWeeks: number
  }[]
  sessionCost: { model: string; costPerSessionUsd: number; tokensPerSession: number }[]
  tokenPricesUsdPer1M: { model: string; input: number; output: number; cachedInput: number }[]
  cacheRatio: { model: string; cachedInputPercent: number; cachedInputTokens: number; uncachedInputTokens: number }[]
  marketShare: Market
  weeklyMarketShare: Market
  countries: { rank: number; country: string; tokens: number; sharePercent: number }[]
}

export async function loadPublicHomePage(): Promise<HomePageData> {
  const [json, catalog] = await Promise.all([
    fetch(source).then((res) => res.json() as Promise<PublicHome>),
    loadModelCatalog(),
  ])
  const labs = new Map(json.leaderboard.pastWeek.map((entry) => [entry.model, entry.lab]))
  const leader = (entry: Leader) => ({
    model: entry.model,
    provider: entry.lab,
    author: entry.lab,
    tokens: Math.round(entry.tokens / 1e9),
    change: entry.changePercent ?? null,
    rank: entry.rank,
    path: path(entry.page),
    name: entry.name,
  })
  return {
    updatedAt: json.updatedAt,
    usage: { daily: series(json.dailyTokens, 1e12, 1), weekly: series(json.weeklyTokens, 1e12, 7) },
    users: { daily: series(json.dailyUniqueUsers, 1, 1), weekly: series(json.weeklyUniqueUsers, 1, 7) },
    leaderboard: { daily: json.leaderboard.pastDay.map(leader), weekly: json.leaderboard.pastWeek.map(leader) },
    market: { daily: market(json.marketShare, 1), weekly: market(json.weeklyMarketShare, 7) },
    tokenCost: json.tokenPricesUsdPer1M.map((entry) => ({
      model: entry.model,
      total: entry.output,
      input: entry.input,
      output: entry.output,
      cached: entry.cachedInput,
    })),
    cacheRatio: json.cacheRatio.map((entry) => ({
      model: entry.model,
      ratio: entry.cachedInputPercent,
      cached: entry.cachedInputTokens / 1e9,
      uncached: entry.uncachedInputTokens / 1e9,
      total: (entry.cachedInputTokens + entry.uncachedInputTokens) / 1e9,
    })),
    sessionCost: json.sessionCost.map((entry) => ({
      model: entry.model,
      cost: entry.costPerSessionUsd,
      tokens: entry.tokensPerSession,
    })),
    benchmarks: buildBenchmarkSeries(catalog),
    speed: devSpeedFallback.map((entry) => ({
      ...entry,
      path: modelPagePath(catalog, entry.provider, entry.model),
    })),
    retention: json.weeklyRetention.map((entry) => ({
      model: entry.model,
      provider: labs.get(entry.model) ?? "",
      author: labs.get(entry.model) ?? "",
      rate: entry.retentionPercent,
      eligibleUserWeeks: entry.eligibleUserWeeks,
      retainedUserWeeks: entry.retainedUserWeeks,
      rank: entry.rank,
      path: path(entry.page),
      name: entry.name,
    })),
    country: json.countries.map((entry) => ({
      country: entry.country,
      continent: "",
      tokens: entry.tokens / 1e12,
      share: entry.sharePercent,
      rank: entry.rank,
    })),
    newModels: [],
    catalogLabs: [...new Set(json.leaderboard.pastWeek.map((entry) => entry.lab))],
    labPaths: {},
  }
}

function series(points: Series, scale: number, days: number) {
  return points.map((point) => ({
    ...period(point.date, days),
    segments: Object.entries(point.models).map(([model, value]) => ({ model, value: value / scale })),
  }))
}

function market(days: Market, length: number) {
  return days.map((day) => ({
    ...period(day.date, length),
    total: day.tokens / 1e12,
    authors: day.labs.map((lab) => ({ author: lab.lab, share: lab.sharePercent, tokens: lab.tokens / 1e12 })),
  }))
}

function period(start: string, days: number) {
  const end = new Date(Date.parse(start) + (days - 1) * DAY_MS).toISOString().slice(0, 10)
  return { date: days === 1 ? label(start) : `${label(start)} - ${label(end)}`, start, end }
}

function label(date: string) {
  const value = new Date(date)
  return `${months[value.getUTCMonth()]} ${value.getUTCDate()}`
}

function path(page: string) {
  return new URL(page).pathname.replace(/\/$/, "")
}

// Local dev fallback until opencode.ai/data/index.json publishes model speed rows.
const devSpeedFallback = [
  { model: "muse-spark-1.3", provider: "meta", author: "Meta", name: "Muse Spark 1.3", openWeights: false, tps: 256.5, ttfbMs: 2896, requests: 7_937_332 },
  { model: "claude-haiku-5-5", provider: "anthropic", author: "Anthropic", name: "Claude Haiku 5.5", openWeights: false, tps: 242.5, ttfbMs: 639, requests: 2_499_313 },
  { model: "gpt-6-luna", provider: "openai", author: "OpenAI", name: "GPT-6 Luna", openWeights: false, tps: 227.4, ttfbMs: 4160, requests: 2_785_538 },
  { model: "hy4-flash", provider: "tencent", author: "Tencent", name: "Hy4 Flash", openWeights: true, tps: 207.4, ttfbMs: 3657, requests: 148_609_045 },
  { model: "gpt-5.6-luna", provider: "openai", author: "OpenAI", name: "GPT-5.6 Luna", openWeights: false, tps: 172.5, ttfbMs: 2388, requests: 418_725 },
  { model: "nemotron-3.5-lightning", provider: "nvidia", author: "NVIDIA", name: "Nemotron 3.5 Lightning", openWeights: true, tps: 172.0, ttfbMs: 419, requests: 4_283_745 },
  { model: "claude-sonnet-5-5", provider: "anthropic", author: "Anthropic", name: "Claude Sonnet 5.5", openWeights: false, tps: 166.5, ttfbMs: 1330, requests: 1_007_299 },
  { model: "minimax-m3.1-flash", provider: "minimax", author: "MiniMax", name: "MiniMax M3.1 Flash", openWeights: true, tps: 162.7, ttfbMs: 1816, requests: 1_150_218 },
  { model: "deepseek-v4.1-flash", provider: "deepseek", author: "DeepSeek", name: "DeepSeek V4.1 Flash", openWeights: true, tps: 146.7, ttfbMs: 1294, requests: 594_953_276 },
  { model: "nemotron-3.5-super-vl", provider: "nvidia", author: "NVIDIA", name: "Nemotron 3.5 Super VL", openWeights: true, tps: 140.2, ttfbMs: 1917, requests: 3_478_684 },
  { model: "minimax-m3", provider: "minimax", author: "MiniMax", name: "MiniMax M3", openWeights: true, tps: 128.9, ttfbMs: 1537, requests: 832_703 },
  { model: "claude-opus-5-5", provider: "anthropic", author: "Anthropic", name: "Claude Opus 5.5", openWeights: false, tps: 125.9, ttfbMs: 1499, requests: 1_371_885 },
  { model: "beam-1.0-501b-a23b", provider: "reflection", author: "Reflection", name: "Beam 1.0 501B", openWeights: true, tps: 125.3, ttfbMs: 653, requests: 16_794_583 },
  { model: "glm-5.3", provider: "zhipuai", author: "Zhipu AI", name: "GLM-5.3", openWeights: true, tps: 122.8, ttfbMs: 829, requests: 11_073_710 },
]
