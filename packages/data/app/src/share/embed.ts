// Embeds: a section's share card on someone else's page, in an iframe of /data/embed/<section> (routes/embed). The
// URL carries the card's options, and the embed rebuilds the card from the latest data each time it loads.
import { defaultShareOptions, shareSizes, type ShareCard, type ShareOptions } from "./card"
import type { Period } from "../component/period-toggle"
import { translate, type Key } from "../i18n"
import type { SpeedMetric, WeightFilter } from "../lib/benchmarks"
import type { Locale } from "../lib/language"

export const shareSections = [
  "top-models",
  "leaderboard",
  "unique-users",
  "retention",
  "session-cost",
  "token-cost",
  "cache-ratio",
  "market-share",
  "geo-breakdown",
  "comparison",
  "benchmarks",
  "model-speed",
] as const

export type ShareSection = (typeof shareSections)[number]

// What a section's card depends on besides its data: the range its chart shows and, for Top Models, the leaderboard's.
// Benchmarks and Model Speed have no range: their card depends on the benchmark or metric chosen and the weights shown.
export type ShareView = {
  period: Period
  leaderboard: Period
  benchmark?: string
  metric?: SpeedMetric
  weights?: WeightFilter
  // A model the card highlights, by its ID.
  model?: string
}

const shareTitles: Record<ShareSection, Key> = {
  "top-models": "nav.topModels",
  leaderboard: "nav.leaderboard",
  "unique-users": "nav.uniqueUsers",
  retention: "share.title.retention",
  "session-cost": "nav.sessionCost",
  "token-cost": "nav.tokenCost",
  "cache-ratio": "nav.cacheRatio",
  "market-share": "nav.marketShare",
  "geo-breakdown": "home.geoTitle",
  comparison: "share.title.comparison",
  benchmarks: "nav.benchmarks",
  "model-speed": "nav.modelSpeed",
}

export function shareTitle(locale: Locale, section: ShareSection) {
  return translate(locale, shareTitles[section])
}

const layouts = ["headline", "number", "chart"] as const
const themes = ["dark", "light", "leader"] as const
const periods = ["weekly", "daily"] as const
const metrics = ["tps", "ttft"] as const
const weights = ["all", "open", "proprietary"] as const

// The widest each size sits on a host page by default; the iframe shrinks with narrower columns.
const widths: Record<ShareOptions["size"], number> = { "4:5": 540, "1:1": 540, "9:16": 405, "16:9": 960 }

export function embedUrl(base: string, card: ShareCard & { view?: ShareView }, options: ShareOptions) {
  const url = new URL(`embed/${card.id}`, base)
  url.searchParams.set("layout", options.layout)
  url.searchParams.set("size", options.size)
  url.searchParams.set("style", options.theme)
  if (card.id === "benchmarks" || card.id === "model-speed") {
    if (card.view?.benchmark) url.searchParams.set("benchmark", card.view.benchmark)
    if (card.view?.metric) url.searchParams.set("metric", card.view.metric)
    if (card.view?.weights) url.searchParams.set("weights", card.view.weights)
    if (card.view?.model) url.searchParams.set("model", card.view.model)
    return url
  }
  if (card.view) url.searchParams.set("period", card.view.period)
  if (card.view && (card.id === "top-models" || card.id === "leaderboard"))
    url.searchParams.set("leaderboard", card.view.leaderboard)
  return url
}

/** The iframe to paste: as wide as `widths` allows, as tall as its size's aspect ratio, and lazy-loaded. */
export function embedSnippet(url: string, title: string, size: ShareOptions["size"]) {
  const [width, height] = shareSizes[size]
  const style = `width:100%;max-width:${widths[size]}px;aspect-ratio:${width}/${height};border:0`
  return `<iframe src="${url}" title="OpenCode Data: ${title}" style="${style}" loading="lazy"></iframe>`
}

export function embedSize(size: ShareOptions["size"], maxWidth?: number) {
  const [width, height] = shareSizes[size]
  const shown = Math.min(widths[size], maxWidth ?? Infinity)
  return { width: shown, height: Math.round((shown * height) / width) }
}

/** The section, view and options an embed URL asks for, falling back to the defaults for anything it doesn't name. */
export function readEmbed(section: string, params: URLSearchParams) {
  const pick = <T extends string>(values: readonly T[], value: string | null, fallback: T) =>
    values.find((item) => item === value) ?? fallback
  const options: ShareOptions = {
    ...defaultShareOptions,
    layout: pick(layouts, params.get("layout"), defaultShareOptions.layout),
    size: pick(Object.keys(shareSizes) as ShareOptions["size"][], params.get("size"), defaultShareOptions.size),
    theme: pick(themes, params.get("style"), defaultShareOptions.theme),
  }
  const view: ShareView = {
    period: pick(periods, params.get("period"), "weekly"),
    leaderboard: pick(periods, params.get("leaderboard"), "weekly"),
    // Left out when the URL doesn't name them, for the cards (share/sections.ts) to choose.
    benchmark: params.get("benchmark") ?? undefined,
    metric: metrics.find((item) => item === params.get("metric")),
    weights: weights.find((item) => item === params.get("weights")),
    model: params.get("model") ?? undefined,
  }
  return { section: shareSections.find((item) => item === section), options, view }
}
