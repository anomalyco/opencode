import { statModel } from "@opencode/data-core/domain/model-normalization"
import { formatPrice, formatTokens, fromFirstUsage } from "../lib/format"
import { baseUrl } from "../lib/language"
import { publicModelName } from "../lib/model-name"
import { hasProviderIcon, providerIconId } from "../lib/provider-icon"
import { formatCatalogLabName, isKnownCatalogLab } from "../routes/model-catalog"
import type { OgCard, OgCompareModel } from "./card"

// Bump to change every card's URL, so unfurlers fetch the new image after a design change.
const cardVersion = "3"

type Usage = { start: string; tokens: number }

// The parts of ModelPageData and LabPageData (src/lib/page-data.ts) a card shows.
type ModelCardData = {
  path: string
  catalog: { entry: { name: string; lab: string } | null; labs: { id: string }[] }
  stats: {
    model: string
    provider: string
    rank: number | null
    totals: { tokens: number }
    usage: Usage[]
    updatedAt: string | null
  } | null
}
type LabCardData = {
  lab: { id: string; name: string; models: unknown[] } | null
  stats: { totals: { tokens: number }; usage: Usage[]; updatedAt: string | null } | null
}

// The card for a model page, or undefined when the page is a 404.
export function modelOgCard(data: ModelCardData): OgCard | undefined {
  const entry = data.catalog.entry
  const stats = data.stats
  const name = entry?.name ?? (stats ? publicModelName(statModel(stats.model, undefined)) : undefined)
  if (!name) return undefined
  const lab = entry?.lab ?? stats?.provider
  const known = isKnownCatalogLab(
    lab,
    data.catalog.labs.map((item) => item.id),
  )
  return {
    kind: "model",
    path: data.path,
    name,
    lab: lab && known ? { name: formatCatalogLabName(lab), icon: icon(lab) } : null,
    rank: stats?.rank ?? null,
    tokens: stats?.totals.tokens ?? 0,
    days: days(stats),
    updatedAt: stats?.updatedAt ?? null,
  }
}

// The parts of ComparePageData (src/lib/page-data.ts), or of the comparison page's own data, a card shows. Only the
// first two models show, as only they are in the title of a page that compares more.
type CompareCardData = {
  path: string
  catalog: { labs: { id: string }[] }
  models: {
    entry: { name: string; lab: string; cost?: { input: number; output: number } } | null
    stats: ModelCardData["stats"]
  }[]
}

// The card for a comparison page, or undefined when either model is unknown, as the page is then a 404.
export function compareOgCard(data: CompareCardData): OgCard | undefined {
  const models = data.models.slice(0, 2).map((model): OgCompareModel | undefined => {
    const card = modelOgCard({
      path: data.path,
      catalog: { entry: model.entry, labs: data.catalog.labs },
      stats: model.stats,
    })
    if (card?.kind !== "model") return undefined
    return {
      name: card.name,
      lab: card.lab,
      rank: card.rank,
      tokens: card.tokens,
      input: model.entry?.cost?.input ?? null,
      output: model.entry?.cost?.output ?? null,
    }
  })
  const [first, second] = models
  if (!first || !second) return undefined
  const updatedAt = data.models
    .slice(0, 2)
    .map((model) => model.stats?.updatedAt ?? null)
    .reduce<string | null>((latest, value) => (value && (!latest || value > latest) ? value : latest), null)
  return { kind: "compare", path: data.path, models: [first, second], updatedAt }
}

// The card for a lab page, or undefined when the page is a 404.
export function labOgCard(data: LabCardData): OgCard | undefined {
  const lab = data.lab
  if (!lab) return undefined
  return {
    kind: "lab",
    path: `/data/${lab.id}`,
    name: lab.name,
    icon: icon(lab.id),
    tokens: data.stats?.totals.tokens ?? 0,
    models: lab.models.length,
    days: days(data.stats),
    updatedAt: data.stats?.updatedAt ?? null,
  }
}

// The image is English in every locale, so every page links the same URL. ?v= changes when anything the card shows
// changes, and once a UTC day, so unfurlers that cache images by URL pick up new numbers.
export function ogImageUrl(card: OgCard) {
  return `${baseUrl}${card.path}/og.png?v=${ogVersion(card)}`
}

export function ogVersion(card: OgCard) {
  const shown =
    card.kind === "compare"
      ? card.models.flatMap((model) => [
          model.name,
          model.lab?.name,
          model.lab?.icon,
          model.rank,
          formatTokens(model.tokens),
          model.input,
          model.output,
        ])
      : card.kind === "model"
        ? [card.name, card.lab?.name, card.lab?.icon, card.rank, formatTokens(card.tokens)]
        : [card.name, card.icon, formatTokens(card.tokens), card.models]
  return fnv1a(JSON.stringify([cardVersion, card.kind, card.path, ...shown, card.updatedAt?.slice(0, 10)]))
}

export function ogImageAlt(card: OgCard) {
  if (card.kind === "compare") return compareImageAlt(card)
  const tokens = `${formatTokens(card.tokens)} tokens in the last 2 months`
  if (card.kind === "lab") {
    const models = `${card.models} ${card.models === 1 ? "model" : "models"}`
    if (card.tokens === 0) return `${card.name} on OpenCode Data, with ${models}.`
    return `${card.name} on OpenCode Data, with ${tokens} across ${models}.`
  }
  const subject = card.lab ? `${card.name} by ${card.lab.name} on OpenCode Data` : `${card.name} on OpenCode Data`
  if (card.tokens === 0) return `${subject}.`
  if (!card.rank) return `${subject}, with ${tokens}.`
  return `${subject}, ranked #${card.rank} last week with ${tokens}.`
}

function compareImageAlt(card: Extract<OgCard, { kind: "compare" }>) {
  const describe = (model: OgCompareModel) => {
    const facts = [
      ...(model.tokens > 0 && model.rank ? [`#${model.rank} last week`] : []),
      ...(model.tokens > 0 ? [`${formatTokens(model.tokens)} tokens in the last 2 months`] : []),
      ...(model.input !== null && model.output !== null
        ? [`${formatPrice(model.input)} input and ${formatPrice(model.output)} output per 1M tokens`]
        : []),
    ]
    return facts.length ? `${model.name} (${facts.join(", ")})` : model.name
  }
  return `${describe(card.models[0])} vs ${describe(card.models[1])} on OpenCode Data.`
}

function icon(lab: string) {
  return hasProviderIcon(lab) ? providerIconId(lab) : null
}

function days(stats: { usage: Usage[]; updatedAt: string | null } | null) {
  if (!stats) return []
  return fromFirstUsage(stats.usage).map((point) => ({
    date: point.start,
    tokens: point.tokens,
  }))
}

function fnv1a(value: string) {
  const hash = Array.from(value).reduce(
    (state, char) => Math.imul(state ^ char.charCodeAt(0), 0x01000193) >>> 0,
    0x811c9dc5,
  )
  return hash.toString(16).padStart(8, "0")
}
