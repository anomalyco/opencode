import type { UsageLimitsBudget, UsageLimitsGo, UsageLimitsGoogle, UsageLimitsInfo } from "@opencode/client/promise"

/** The model the member is using, so a per-model budget shows this model's own counter. */
export type CurrentModel = { readonly providerID: string; readonly modelID: string; readonly name: string }

/** What a budget counts, before it is put into words. */
export type BudgetLabel =
  | { readonly kind: "all" }
  | { readonly kind: "vendors"; readonly vendors: readonly string[]; readonly each: boolean; readonly price?: number }
  | { readonly kind: "price"; readonly price: number; readonly each: boolean }
  | { readonly kind: "models"; readonly names: readonly string[]; readonly each: boolean }
  | { readonly kind: "each" }

export type BudgetNote =
  | { readonly kind: "runs-out-first" }
  | { readonly kind: "paused" }
  | { readonly kind: "includes-web-search" }
  | { readonly kind: "paused-by"; readonly shared: boolean }
  | { readonly kind: "current-model"; readonly name: string }

export type BudgetRow = {
  readonly id: string
  readonly label: BudgetLabel
  readonly limit: number
  readonly perModel: boolean
  /** Who spends against it: the member alone, everyone in the workspace, or a group of members. */
  readonly sharing: "you" | "everyone" | "group"
  readonly notes: readonly BudgetNote[]
  readonly reached: boolean
  readonly spent: number
  readonly left: number
  /** How much of the limit is spent, from 0 to 1. */
  readonly fill: number
}

export type Callout =
  | { readonly kind: "credits" }
  | { readonly kind: "workspace" | "personal"; readonly resetsAt: number }

export type LimitAction =
  | { readonly kind: "other-models"; readonly vendors: readonly string[] }
  | {
      readonly kind: "other-models-each"
      readonly vendors: readonly string[]
      readonly limit: number
      /** The covered model with the most room left, to switch to. */
      readonly suggestion?: { readonly name: string; readonly left: number }
    }

export type Footer =
  | { readonly kind: "resets" | "budgets-reset"; readonly resetsAt: number }
  | { readonly kind: "credits-only" }
  | { readonly kind: "google"; readonly resetsAt?: number }

export type GoRow = {
  readonly window: "rolling" | "weekly" | "monthly"
  readonly percent: number
  readonly limited: boolean
  readonly resetsAt: number
}

/** Threshold tone for percentage allowances: neutral 0-79%, warning (amber) 80-94%, danger (red) 95-100%. */
export type UsageTone = "neutral" | "warning" | "danger"

export type GoogleModelShare = {
  readonly modelID: string
  readonly name: string
  readonly percent: number
  /** Width of this segment in the stacked proportion bar, 0-100. */
  readonly share: number
}

export type GoogleView =
  | { readonly status: "unavailable" }
  | {
      readonly status: "available"
      readonly usedPercent: number
      readonly remainingPercent: number
      readonly tone: UsageTone
      readonly resetsAt?: number
      readonly models: readonly GoogleModelShare[]
    }

export type UsageView = {
  readonly console: boolean
  readonly workspace: string | undefined
  readonly callout?: Callout
  readonly go?: readonly GoRow[]
  readonly google?: GoogleView
  readonly budgets: readonly BudgetRow[]
  /** A callout explains why paid models are paused, so the budgets are shown as context. */
  readonly dimmed: boolean
  readonly action?: LimitAction
  readonly footer: Footer
}

/** Formats a percentage quantized to 0.1 points, dropping a trailing `.0`. */
export function formatPercent(value: number) {
  const rounded = Math.min(100, Math.max(0, Math.round(value * 10) / 10))

  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1)
}

/** Threshold styling for the Google AI Ultra monthly allowance: neutral 0-79%, amber 80-94%, red 95-100%. */
export function googleTone(usedPercent: number): UsageTone {
  if (usedPercent >= 95) return "danger"

  if (usedPercent >= 80) return "warning"

  return "neutral"
}

/** Turns the API's Google AI Ultra usage into display rows with normalized stacked-bar segment widths. */
export function googleView(google: UsageLimitsGoogle): GoogleView {
  if (google.status !== "available") return { status: "unavailable" }
  const total = google.models.reduce((sum, item) => sum + item.percent, 0)

  const models =
    google.usedPercent > 0 && total > 0
      ? google.models.map((item) => ({
          modelID: item.modelID,
          name: item.name,
          percent: item.percent,
          share: (item.percent / total) * 100,
        }))
      : []

  return {
    status: "available",
    usedPercent: google.usedPercent,
    remainingPercent: google.remainingPercent,
    tone: googleTone(google.usedPercent),
    resetsAt: google.resetsAt,
    models,
  }
}

/**
 * What the Usage dialog shows for a location's connected plans and workspace limits. Budgets are ordered by what stops
 * the member first, the least left. `credits` marks a workspace whose credits ran out.
 */
export function usageView(
  info: UsageLimitsInfo,
  context: { readonly model?: CurrentModel; readonly credits?: boolean } = {},
): UsageView {
  const hasConsole = info.workspace !== undefined

  const budgets = info.budgets
    .map((budget) => ({ budget, ...spend(budget, context.model) }))
    .toSorted((a, b) => a.left - b.left)

  const blocking = budgets.find((entry) => entry.reached && entry.budget.coverage === "all")

  const callout: Callout | undefined =
    hasConsole && context.credits
      ? { kind: "credits" }
      : blocking && { kind: blocking.budget.shared ? "workspace" : "personal", resetsAt: blocking.budget.resetsAt }

  const anyReached = budgets.some((entry) => entry.reached)
  const reachedModels = budgets.find((entry) => entry.reached && entry.budget.coverage === "models")
  const resetsAt = Math.min(...info.budgets.map((budget) => budget.resetsAt))
  const google = info.google && googleView(info.google)

  const footer = usageFooter({
    hasConsole,
    hasBudgets: info.budgets.length > 0,
    credits: context.credits,
    resetsAt,
    googleResetsAt: google?.status === "available" ? google.resetsAt : undefined,
  })

  return {
    console: hasConsole,
    workspace: info.workspace?.name,
    callout,
    go: info.go && goRows(info.go),
    google,
    budgets: budgets.map((entry, index) => ({
      id: entry.budget.id,
      label: label(entry.budget),
      limit: entry.budget.limit,
      perModel: entry.budget.per === "model",
      sharing: budgetSharing(entry.budget),
      notes: [
        ...(index === 0 && !callout && !anyReached && budgets.length > 1 ? [{ kind: "runs-out-first" as const }] : []),
        ...(entry.reached && entry.budget.coverage === "all" ? [{ kind: "includes-web-search" as const }] : []),
        // A budget per model names the model it paused instead.
        ...(entry.reached && entry.budget.coverage === "models" && entry.budget.per === "set"
          ? [{ kind: "paused" as const }]
          : []),
        ...(!entry.reached && blocking ? [{ kind: "paused-by" as const, shared: blocking.budget.shared }] : []),
        ...(entry.current ? [{ kind: "current-model" as const, name: entry.current.name }] : []),
      ],
      reached: entry.reached,
      spent: entry.spent,
      left: entry.left,
      fill: entry.budget.limit > 0 ? Math.min(1, entry.spent / entry.budget.limit) : 1,
    })),
    dimmed: callout !== undefined,
    action: callout || !reachedModels ? undefined : action(reachedModels.budget),
    footer,
  }
}

/** The Go allowance's windows, shortest first. */
export function goRows(go: UsageLimitsGo): readonly GoRow[] {
  return (["rolling", "weekly", "monthly"] as const).map((window) => ({ window, ...go[window] }))
}

/** What the model picker's Go meter says: the highest window's percent, or when Go serves requests again. */
export type GoMeter =
  | { readonly kind: "used"; readonly percent: number }
  | { readonly kind: "limited"; readonly resetsAt: number }

/**
 * The Go meter for the model picker. Go refuses requests until the last limited window resets. Otherwise the meter
 * reads the highest window, so its label never switches between windows.
 */
export function goMeter(go: UsageLimitsGo): GoMeter {
  const rows = goRows(go)
  const limited = rows.filter((row) => row.limited)

  if (limited.length > 0) return { kind: "limited", resetsAt: Math.max(...limited.map((row) => row.resetsAt)) }

  return { kind: "used", percent: Math.max(...rows.map((row) => row.percent)) }
}

/** What the member's budgets leave for one model: the least any budget covering it has left. */
export type ModelUsage = { readonly left: number; readonly reached: boolean; readonly resetsAt: number }

/**
 * What the Console budgets leave for a model, when any covers it. A budget on all spend covers every model the
 * workspace serves; OpenCode Go bills its own allowance instead.
 */
export function modelUsage(
  info: UsageLimitsInfo,
  model: { readonly id: string; readonly provider: { readonly id: string; readonly integrationID?: string } },
): ModelUsage | undefined {
  const covering = info.budgets.flatMap((budget) => {
    if (budget.coverage === "all") return servedByConsole(model) ? [{ budget, spent: budget.spent }] : []
    const entry = budget.models.find((item) => item.providerID === model.provider.id && item.modelID === model.id)

    if (!entry) return []

    return [{ budget, spent: budget.per === "model" ? (entry.spent ?? 0) : budget.spent }]
  })

  if (covering.length === 0) return undefined

  return {
    left: Math.min(...covering.map((entry) => Math.max(0, entry.budget.limit - entry.spent))),
    reached: covering.some((entry) => entry.spent >= entry.budget.limit),
    resetsAt: Math.min(...covering.map((entry) => entry.budget.resetsAt)),
  }
}

/** OpenCode Console serves the model, so the workspace's limits can apply; OpenCode Go bills its own allowance. */
export function servedByConsole(model: {
  readonly provider: { readonly id: string; readonly integrationID?: string }
}) {
  return model.provider.integrationID === "opencode" && model.provider.id !== "opencode-go"
}

/** A model as the composer reads its limits: its price per 1M input tokens and its context window. */
export type LimitedModel = {
  readonly id: string
  readonly provider: { readonly id: string; readonly integrationID?: string }
  readonly cost?: { readonly input: number }
  readonly limit: { readonly context: number }
}

/**
 * `low` means what's left won't cover three requests that fill the model's context, `out` that it won't cover one. Both
 * depend on the model: a few dollars is plenty for a cheap model and almost nothing for an expensive one.
 */
export type UsageLevel = "plenty" | "low" | "out" | "reached"

export function usageLevel(usage: ModelUsage, model: LimitedModel): UsageLevel {
  if (usage.reached || usage.left <= 0) return "reached"
  const request = (model.limit.context / 1_000_000) * (model.cost?.input ?? 0)

  if (usage.left < request) return "out"

  if (usage.left < request * 3) return "low"

  return "plenty"
}

/** What the composer's model trigger says about the model's limits: nothing while there's plenty left. */
export type ModelBadge =
  | { readonly kind: "free" }
  | { readonly kind: "left"; readonly left: number; readonly danger: boolean }

/** A reached budget shows no badge. */
export function modelBadge(
  model: LimitedModel | undefined,
  context: { readonly free: boolean; readonly info: UsageLimitsInfo | null | undefined },
): ModelBadge | undefined {
  if (!model) return undefined

  if (context.free) return { kind: "free" }
  const usage = context.info ? modelUsage(context.info, model) : undefined

  if (!usage) return undefined
  const level = usageLevel(usage, model)

  return level === "low" || level === "out" ? { kind: "left", left: usage.left, danger: level === "out" } : undefined
}

/** The spend a budget's cap compares against: a per-model budget's counter for the current model, when it covers it. */
function usageFooter(input: {
  readonly hasConsole: boolean
  readonly hasBudgets: boolean
  readonly credits?: boolean
  readonly resetsAt: number
  readonly googleResetsAt?: number
}): Footer {
  if (!input.hasConsole) return { kind: "google", resetsAt: input.googleResetsAt }

  if (!input.hasBudgets) return { kind: "credits-only" }

  return { kind: input.credits ? "budgets-reset" : "resets", resetsAt: input.resetsAt }
}

function budgetSharing(budget: UsageLimitsBudget): "you" | "everyone" | "group" {
  if (budget.scope === "each") return "you"

  if (budget.shared) return "everyone"

  return "group"
}

function spend(budget: UsageLimitsBudget, model: CurrentModel | undefined) {
  const current =
    budget.per === "model" && model
      ? budget.models.find((entry) => entry.providerID === model.providerID && entry.modelID === model.modelID)
      : undefined

  const spent = current?.spent ?? budget.spent

  return { current: current && model, spent, reached: spent >= budget.limit, left: Math.max(0, budget.limit - spent) }
}

function label(budget: UsageLimitsBudget): BudgetLabel {
  const each = budget.per === "model"

  if (budget.coverage === "all") return { kind: "all" }

  if (budget.vendors.length > 0) {
    if (budget.inputPriceAtLeast === undefined) return { kind: "vendors", vendors: budget.vendors, each }

    return { kind: "vendors", vendors: budget.vendors, each, price: budget.inputPriceAtLeast }
  }

  if (budget.inputPriceAtLeast !== undefined) return { kind: "price", price: budget.inputPriceAtLeast, each }

  if (budget.picked) return { kind: "models", names: budget.models.map((model) => model.name), each }

  return { kind: "each" }
}

// A per-model budget counts as reached by the model in use, so the model in use never has room to suggest.
function action(budget: UsageLimitsBudget): LimitAction {
  if (budget.per !== "model") return { kind: "other-models", vendors: budget.vendors }

  const room = budget.models
    .map((entry) => ({ name: entry.name, left: Math.max(0, budget.limit - (entry.spent ?? 0)) }))
    .filter((entry) => entry.left > 0)
    .toSorted((a, b) => b.left - a.left)[0]

  if (!room) return { kind: "other-models-each", vendors: budget.vendors, limit: budget.limit }

  return { kind: "other-models-each", vendors: budget.vendors, limit: budget.limit, suggestion: room }
}