import type { LocationRef, UsageLimitsAccount } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { For, onMount, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useData } from "@/runtime/server/current"
import { limitRow, providerLimits, type LimitRow } from "./accounts"
import { Divider, Item, Line, Message, Panel, Section, Spend, Track, UsageFrame } from "./dialog"
import { useUsageFormat } from "./format"
import "./dialog.css"

/** How a limit reads, whatever the provider counts it in. */
export function useLimitText() {
  const format = useUsageFormat()
  const language = useLanguage()

  return {
    status: (row: LimitRow) => {
      const amount = row.limit.amount

      if (amount.kind === "percent") return language.t("usage.go.used", { percent: Math.round(amount.percent) })

      if (row.state === "limited") return language.t("usage.accounts.reached")

      if (amount.kind === "money")
        return amount.limit === undefined
          ? language.t("usage.accounts.spent", { amount: format.money(amount.spent) })
          : language.t("usage.budget.left", { amount: format.money(Math.max(0, amount.limit - amount.spent)) })

      return language.t("usage.accounts.countLeft", {
        count: Math.max(0, amount.limit - amount.used).toLocaleString(language.intl()),
        unit: amount.unit,
      })
    },
    detail: (row: LimitRow) => {
      const resets =
        row.limit.resetsAt === undefined
          ? undefined
          : language.t("usage.accounts.resetsIn", { duration: format.duration(row.limit.resetsAt) })

      return [of(row), resets].filter(Boolean).join(" · ")
    },
  }

  // What a budget or count is out of; a window's percent needs nothing.
  function of(row: LimitRow) {
    const amount = row.limit.amount

    if (amount.kind === "percent") return undefined

    if (amount.kind === "count")
      return language.t("usage.budget.of", { limit: amount.limit.toLocaleString(language.intl()) })

    if (amount.limit === undefined) return language.t("usage.accounts.noLimit")

    return language.t("usage.budget.of", { limit: format.money(amount.limit, "auto") })
  }
}

/** The Usage dialog of every signed-in account, reloaded as it opens since spend moves with every request. */
export function DialogUsageAccounts(props: { location: LocationRef; providerID?: string; onSwitchModel?: () => void }) {
  const data = useData()
  onMount(() => {
    data.location.usage.accounts.invalidate(props.location)
    void data.location.usage.accounts.sync(props.location).catch(() => undefined)
  })

  return (
    <AccountsDialogContent
      accounts={data.location.usage.accounts.list(props.location) ?? []}
      providerID={props.providerID}
      onSwitchModel={props.onSwitchModel}
    />
  )
}

/**
 * Every signed-in account's usage, each a section of its limits, the accounts serving the model in use first. Go,
 * Console budgets and providers such as LiteLLM all fill the same shape.
 */
export function AccountsDialogContent(props: {
  accounts: readonly UsageLimitsAccount[]
  /** The provider of the model in use, so its accounts come first and a limit on it is called out. */
  providerID?: string
  onSwitchModel?: () => void
}) {
  const platform = usePlatform()
  const dialog = useDialog()
  const language = useLanguage()
  const format = useUsageFormat()
  const text = useLimitText()
  const serves = (account: UsageLimitsAccount) => !!props.providerID && account.providers.includes(props.providerID)
  const ordered = () => props.accounts.toSorted((a, b) => Number(serves(b)) - Number(serves(a)))

  const blocked = () =>
    props.providerID
      ? providerLimits(props.accounts, props.providerID).find((row) => row.state === "limited")
      : undefined

  const scope = (row: LimitRow) =>
    [
      row.limit.setBy ? language.t("usage.accounts.setBy", { name: row.limit.setBy }) : undefined,
      row.limit.sharedWith ? language.t("usage.accounts.sharedWith", { who: row.limit.sharedWith }) : undefined,
      row.limit.models?.length
        ? language.t("usage.accounts.only", { models: row.limit.models.map((model) => model.name).join(", ") })
        : undefined,
      row.limit.warning ? language.t("usage.accounts.soft") : undefined,
    ]
      .filter(Boolean)
      .join(" · ")

  const resets = () =>
    Math.min(...props.accounts.flatMap((account) => account.limits.flatMap((limit) => limit.resetsAt ?? [])))

  return (
    <UsageFrame
      footer={
        <>
          <span class="flex h-7 min-w-0 flex-1 items-center">
            <Line class="text-v2-text-text-faint">
              {Number.isFinite(resets())
                ? language.t("usage.accounts.nextReset", { time: format.time(resets()) })
                : language.t("usage.accounts.checked")}
            </Line>
          </span>
          <Show when={props.onSwitchModel}>
            <Button
              variant="neutral"
              onClick={() => {
                dialog.close()
                props.onSwitchModel?.()
              }}
            >
              {language.t("usage.action.switch")}
            </Button>
          </Show>
        </>
      }
    >
      <Show when={blocked()}>
        {(row) => (
          <div data-slot="usage-callout" class="flex items-stretch gap-0.5 px-4">
            <div class="w-0.5 shrink-0 bg-v2-state-fg-danger" />
            <div class="flex flex-1 flex-col gap-1.5 rounded-r-md bg-v2-state-bg-danger p-3">
              <Line class="font-[530] text-[var(--usage-reached)]">
                {language.t("usage.accounts.reachedTitle", { name: row().limit.name })}
              </Line>
              <p class="m-0 text-[13px] leading-text-base font-[440] tracking-[-0.04px] text-[var(--usage-reached)]">
                {[
                  row().limit.sharedWith
                    ? language.t("usage.accounts.reachedShared", { who: row().limit.sharedWith! })
                    : undefined,
                  row().limit.resetsAt === undefined
                    ? language.t("usage.accounts.reachedAdmin")
                    : language.t("usage.accounts.reachedUntil", { time: format.time(row().limit.resetsAt!) }),
                  language.t("usage.accounts.otherWork"),
                ]
                  .filter(Boolean)
                  .join(" ")}
              </p>
            </div>
          </div>
        )}
      </Show>
      <Show
        when={ordered().length > 0}
        fallback={
          <div class="flex flex-col px-3 pb-3">
            <Panel gap={8}>
              <Message title={language.t("usage.title")} body={language.t("usage.accounts.empty")} />
            </Panel>
          </div>
        }
      >
        <For each={ordered()}>
          {(account) => (
            <Section
              label={account.name}
              badge={account.label}
              action={
                <Show when={account.url}>
                  {(url) => (
                    <button
                      type="button"
                      class="cursor-default border-none bg-transparent p-0 text-[13px] leading-text-compact font-[440] tracking-[-0.04px] text-v2-text-text-faint hover:text-v2-text-text-muted"
                      onClick={() => platform.openExternal(url())}
                    >
                      {language.t("usage.accounts.details")} ↗
                    </button>
                  )}
                </Show>
              }
            >
              <Panel>
                <Show when={account.balance}>
                  {(balance) => (
                    <>
                      <Item>
                        <div class="flex items-center justify-between self-stretch">
                          <Line class="font-[530] text-v2-text-text-base">{language.t("usage.accounts.balance")}</Line>
                          <Line class="font-[530] tabular-nums text-v2-text-text-base">{format.money(balance())}</Line>
                        </div>
                      </Item>
                      <Show when={account.limits.length > 0}>
                        <Divider />
                      </Show>
                    </>
                  )}
                </Show>
                <For each={account.limits.map((limit) => limitRow(limit, account))}>
                  {(row, index) => (
                    <>
                      <Show when={index() > 0}>
                        <Divider />
                      </Show>
                      <Item>
                        <div class="flex items-start justify-between gap-3 self-stretch">
                          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                            <Line class="font-[530] text-v2-text-text-base">{row.limit.name}</Line>
                            <Show when={scope(row)}>
                              <p
                                class="m-0 text-[13px] leading-text-compact font-[440] tracking-[-0.04px]"
                                classList={{
                                  "text-v2-state-fg-warning": row.limit.warning,
                                  "text-v2-text-text-muted": !row.limit.warning,
                                }}
                              >
                                {scope(row)}
                              </p>
                            </Show>
                          </div>
                          <Spend status={text.status(row)} reached={row.state === "limited"}>
                            {text.detail(row)}
                          </Spend>
                        </div>
                        <Show when={row.limit.amount.kind !== "money" || row.limit.amount.limit !== undefined}>
                          <Track fill={row.fill} reached={row.state === "limited"} />
                        </Show>
                      </Item>
                    </>
                  )}
                </For>
              </Panel>
            </Section>
          )}
        </For>
      </Show>
    </UsageFrame>
  )
}
