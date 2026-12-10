import type { UsageLimitsAccount, UsageLimitsLimit } from "@opencode/client/promise"

/** One limit as the usage surfaces show it, whatever the provider counts it in. */
export type LimitRow = {
  readonly limit: UsageLimitsLimit
  readonly account: UsageLimitsAccount
  /** How much is used, from 0 to 1. */
  readonly fill: number
  readonly state: "ok" | "warning" | "limited"
}

export function limitRow(limit: UsageLimitsLimit, account: UsageLimitsAccount): LimitRow {
  return {
    limit,
    account,
    fill: Math.max(0, Math.min(1, used(limit))),
    state: limit.limited ? "limited" : limit.warning || used(limit) >= 0.9 ? "warning" : "ok",
  }
}

/**
 * Every limit on a provider's models, from every account that serves it: a Console workspace's own budgets and the
 * upstream gateway's key budget over the same LiteLLM connection, say. Model-only limits stay off the provider's meter.
 */
export function providerLimits(accounts: readonly UsageLimitsAccount[] | undefined, providerID: string) {
  return (accounts ?? []).flatMap((account) =>
    account.providers.includes(providerID)
      ? account.limits
          .filter((limit) => !limit.providers || limit.providers.includes(providerID))
          .map((limit) => limitRow(limit, account))
      : [],
  )
}

/** The limit that stops the provider first: a limited one, else the most used of those on all its models. */
export function tightest(rows: readonly LimitRow[]): LimitRow | undefined {
  const limited = rows.filter((row) => row.state === "limited")

  if (limited.length > 0) return limited.toSorted((a, b) => (b.limit.resetsAt ?? 0) - (a.limit.resetsAt ?? 0))[0]

  return rows.filter((row) => !row.limit.models?.length).toSorted(sooner)[0]
}

// Two budgets compare by the dollars they leave, since the smaller one stops requests first; anything else by its share.
function sooner(a: LimitRow, b: LimitRow) {
  const x = a.limit.amount
  const y = b.limit.amount

  if (x.kind === "money" && y.kind === "money")
    return (x.limit ?? Infinity) - x.spent - ((y.limit ?? Infinity) - y.spent) || b.fill - a.fill

  return b.fill - a.fill
}

/** The two shortest windows, when the limits count in windows like Go, ChatGPT and Claude plans. */
export function windows(rows: readonly LimitRow[]) {
  const timed = rows
    .filter((row) => row.limit.amount.kind === "percent" && row.limit.window !== undefined)
    .toSorted((a, b) => (a.limit.window ?? 0) - (b.limit.window ?? 0))

  return timed.length >= 2 ? ([timed[0], timed[1]] as const) : undefined
}

function used(limit: UsageLimitsLimit) {
  const amount = limit.amount

  if (amount.kind === "percent") return amount.percent / 100

  if (amount.kind === "money")
    return amount.limit === undefined ? 0 : amount.limit > 0 ? amount.spent / amount.limit : 1

  return amount.limit > 0 ? amount.used / amount.limit : 1
}
