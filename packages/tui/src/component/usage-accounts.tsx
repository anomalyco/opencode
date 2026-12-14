import type { UsageLimitsAccount, UsageLimitsLimit } from "@opencode/client"
import { onMount } from "solid-js"
import { useDialog } from "../ui/dialog"
import { useTheme } from "../context/theme"
import { DialogSelect } from "../ui/dialog-select"
import { formatDollars, formatReset } from "../util/usage-limits"

/** one limit as the terminal shows it, whatever the provider counts it in. */
export type AccountLimit = {
  readonly limit: UsageLimitsLimit
  readonly account: UsageLimitsAccount
  readonly fill: number
  readonly state: "ok" | "warning" | "limited"
}

export function accountLimit(limit: UsageLimitsLimit, account: UsageLimitsAccount): AccountLimit {
  const amount = limit.amount
  const used =
    amount.kind === "percent"
      ? amount.percent / 100
      : amount.kind === "money"
        ? amount.limit === undefined
          ? 0
          : amount.spent / Math.max(amount.limit, 0.01)
        : amount.used / Math.max(amount.limit, 1)
  return {
    limit,
    account,
    fill: Math.max(0, Math.min(1, used)),
    state: limit.limited ? "limited" : limit.warning || used >= 0.8 ? "warning" : "ok",
  }
}

/** Every limit on a provider's models, from every account serving it. */
export function providerLimits(
  accounts: readonly UsageLimitsAccount[] | undefined,
  providerID: string,
  modelID?: string,
) {
  return (accounts ?? []).flatMap((account) =>
    account.providers.includes(providerID)
      ? account.limits
          .filter((limit) => !limit.providers || limit.providers.includes(providerID))
          .filter(
            (limit) => !limit.models || limit.models.some((m) => m.providerID === providerID && m.modelID === modelID),
          )
          .map((limit) => accountLimit(limit, account))
      : [],
  )
}

/** What stops the provider first: a limited limit, else the one with the least left. */
export function tightestLimit(rows: readonly AccountLimit[]) {
  const limited = rows.find((row) => row.state === "limited")
  if (limited) return limited
  const warned = rows.filter((row) => row.state === "warning")
  return (warned.length > 0 ? warned : rows).toSorted((a, b) => {
    const x = a.limit.amount
    const y = b.limit.amount
    if (x.kind === "money" && y.kind === "money")
      return (x.limit ?? Infinity) - x.spent - ((y.limit ?? Infinity) - y.spent) || b.fill - a.fill
    return b.fill - a.fill
  })[0]
}

export function limitStatus(row: AccountLimit) {
  const amount = row.limit.amount
  if (amount.kind === "percent") return `${Math.round(amount.percent)}% used`
  if (row.state === "limited") return "limit reached"
  if (amount.kind === "money")
    return amount.limit === undefined
      ? `${formatDollars(amount.spent)} spent`
      : `${formatDollars(Math.max(0, amount.limit - amount.spent))} left`
  return `${Math.max(0, amount.limit - amount.used)} ${amount.unit} left`
}

/** The prompt's limit label for any provider: nothing while there's plenty left. */
export function promptLimitLabel(rows: readonly AccountLimit[]) {
  const row = tightestLimit(rows)
  if (!row || row.state === "ok") return undefined
  const name = row.limit.amount.kind === "percent" ? `${row.limit.name} ` : ""
  if (row.state === "limited")
    return {
      text: row.limit.resetsAt
        ? `${row.limit.name} limit · resets ${formatReset(row.limit.resetsAt)}`
        : "Limit reached",
      danger: true,
    }
  return { text: `${name}${limitStatus(row)}`, danger: false }
}

/** A text bar for a limit, as wide as `width` cells. */
export function limitBar(fill: number, width = 10) {
  const filled = Math.round(fill * width)
  return "█".repeat(filled) + "░".repeat(width - filled)
}

/** `/usage`: every signed-in account's limits, the provider in use first. */
export function DialogUsageAccounts(props: {
  accounts: readonly UsageLimitsAccount[]
  providerID?: string
  modelID?: string
}) {
  const dialog = useDialog()
  onMount(() => dialog.setSize("large"))
  const theme = useTheme().surface("dialog")
  const serves = (account: UsageLimitsAccount) => !!props.providerID && account.providers.includes(props.providerID)
  const accounts = () => props.accounts.toSorted((a, b) => Number(serves(b)) - Number(serves(a)))
  const blocked = () =>
    (props.providerID ? providerLimits(props.accounts, props.providerID, props.modelID) : []).find(
      (row) => row.state === "limited",
    )
  const scope = (row: AccountLimit) =>
    [
      row.limit.resetsAt ? `resets ${formatReset(row.limit.resetsAt)}` : undefined,
      row.limit.setBy ? `set by ${row.limit.setBy}` : undefined,
      row.limit.scope === "shared" ? `shared with ${row.limit.sharedWith ?? "others"}` : undefined,
      row.limit.models?.length ? `only ${row.limit.models.map((model) => model.name).join(", ")}` : undefined,
    ]
      .filter(Boolean)
      .join(" · ")

  return (
    <DialogSelect
      title="Usage"
      description={(() => {
        const row = blocked()
        if (!row) return undefined
        return `${row.limit.name} reached${row.limit.sharedWith ? ` (shared with ${row.limit.sharedWith})` : ""}. Other providers still work.`
      })()}
      placeholder="Search limits"
      options={accounts().flatMap((account) => [
        ...(account.balance === undefined
          ? []
          : [
              {
                title: "Credit balance",
                value: `${account.id}:balance`,
                category: [account.name, account.label].filter(Boolean).join(" · "),
                footer: formatDollars(account.balance),
              },
            ]),
        ...account.limits.map((limit) => {
          const row = accountLimit(limit, account)
          return {
            title: limit.name,
            value: `${account.id}:${limit.id}`,
            category: [account.name, account.label].filter(Boolean).join(" · "),
            description: scope(row),
            footer:
              limit.amount.kind === "money" && limit.amount.limit === undefined
                ? limitStatus(row)
                : `${limitBar(row.fill)} ${limitStatus(row)}`,
            footerColor:
              row.state === "limited"
                ? theme.text.feedback.error.base
                : row.state === "warning"
                  ? theme.text.feedback.warning.base
                  : undefined,
          }
        }),
      ])}
    />
  )
}
