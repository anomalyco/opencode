import type { LocationRef, UsageLimitsInfo } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Loader } from "@opencode/ui/loader"
import {
  createEffect,
  createMemo,
  createSignal,
  For,
  type JSX,
  Match,
  on,
  onCleanup,
  onMount,
  Show,
  Switch,
  untrack,
} from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useData } from "@/runtime/server/current"
import { useUsageFormat } from "./format"
import {
  formatPercent,
  type BudgetLabel,
  type BudgetNote,
  type BudgetRow,
  type Callout,
  type CurrentModel,
  type GoogleModelShare,
  type GoogleView,
  type GoRow,
  type LimitAction,
  type UsageTone,
  usageView,
} from "./limits"
import {
  selectUsageDialogView,
  startUsageDialog,
  transitionUsageDialog,
  type UsageDialogEffect,
  type UsageDialogEvent,
} from "./machine"
import "./dialog.css"

const GOOGLE_GUIDE_URL = "https://ai.dev/connect"

const MODEL_SHARE_COLORS = [
  "var(--v2-blue-600)",
  "var(--v2-purple-600)",
  "var(--v2-green-600)",
  "var(--v2-orange-600)",
  "var(--v2-pink-600)",
] as const

/** The Usage dialog: connected plans' allowances and Console budgets, refreshed when it opens. */
export function DialogUsage(props: {
  location: LocationRef
  /** The model in use, so a per-model budget shows this model's counter. */
  model?: CurrentModel
  /** The last request was refused because the workspace is out of credits. */
  credits?: boolean
  onSwitchModel?: () => void
}) {
  const data = useData()
  const language = useLanguage()
  const key = (location: LocationRef) => JSON.stringify([location.directory, location.workspaceID ?? null])

  const start = startUsageDialog({
    key: key(props.location),
    cached: untrack(() => data.location.usage.limits(props.location)),
  })

  const [usageState, setUsageState] = createSignal(start.state)
  const view = createMemo(() => selectUsageDialogView(usageState()))

  const ready = createMemo(() => {
    const current = view()

    return current.status === "ready" ? current.info : undefined
  })

  let timer: ReturnType<typeof setTimeout> | undefined

  const dispatch = (event: UsageDialogEvent) => {
    const previous = untrack(usageState)
    const next = transitionUsageDialog(previous, event)

    if (next.state !== previous) setUsageState(next.state)
    next.effects.forEach(run)
  }

  const run = (effect: UsageDialogEffect) => {
    if (effect.type === "timer.stop") return clearTimeout(timer)

    const attempt = effect.attempt

    if (effect.type === "timer.start") {
      timer = setTimeout(() => dispatch({ type: "load.timed-out", attempt }), effect.timeoutMs)

      return
    }

    const location = untrack(() => props.location)
    data.location.usage.invalidate(location)
    data.location.usage
      .sync(location)
      .then(() => {
        const limits = data.location.usage.limits(location)

        // The server answers null when signed out; a load that leaves nothing cached found nothing to show.
        if (limits === undefined) return dispatch({ type: "load.failed", attempt })
        dispatch({
          type: "load.succeeded",
          attempt,
          outcome: limits === null ? { kind: "signed-out" } : { kind: "limits", info: limits },
        })
      })
      .catch(() => dispatch({ type: "load.failed", attempt }))
  }

  onMount(() => start.effects.forEach(run))
  createEffect(
    on(
      () => props.location,
      (location) =>
        dispatch({ type: "location.changed", key: key(location), cached: data.location.usage.limits(location) }),
      { defer: true },
    ),
  )
  createEffect(
    on(
      () => data.location.usage.limits(props.location),
      (limits) => dispatch({ type: "cache.synced", key: key(untrack(() => props.location)), limits }),
      { defer: true },
    ),
  )
  onCleanup(() => dispatch({ type: "disposed" }))

  return (
    <Show
      when={ready()}
      fallback={
        <UsageFrame>
          <Switch>
            <Match when={view().status === "signed-out"}>
              <div class="flex flex-col px-3 pb-3">
                <Panel gap={8}>
                  <Message
                    title={language.t("usage.signedOut.title")}
                    body={language.t("usage.signedOut.body")}
                  />
                </Panel>
              </div>
            </Match>
            <Match when={true}>
              <div class="flex min-h-[120px] items-center justify-center px-4 pb-4">
                <Switch>
                  <Match when={view().status === "loading"}>
                    <Loader />
                  </Match>
                  <Match when={view().status === "failed"}>
                    <div class="flex flex-col items-center gap-3">
                      <span class="text-[13px] leading-text-compact font-[440] tracking-[-0.04px] text-v2-text-text-muted">
                        {language.t("usage.error")}
                      </span>
                      <Button variant="neutral" onClick={() => dispatch({ type: "retry" })}>
                        {language.t("usage.retry")}
                      </Button>
                    </div>
                  </Match>
                </Switch>
              </div>
            </Match>
          </Switch>
        </UsageFrame>
      }
    >
      {(info) => (
        <UsageDialogContent
          info={info()}
          model={props.model}
          credits={props.credits}
          onSwitchModel={props.onSwitchModel}
        />
      )}
    </Show>
  )
}

/** The dialog for usage limits already loaded. */
export function UsageDialogContent(props: {
  info: UsageLimitsInfo
  model?: CurrentModel
  credits?: boolean
  onSwitchModel?: () => void
}) {
  const language = useLanguage()
  const platform = usePlatform()
  const dialog = useDialog()
  const format = useUsageFormat()
  const view = () => usageView(props.info, { model: props.model, credits: props.credits })
  const workspace = () => view().workspace ?? language.t("usage.workspace.fallback")

  const vendors = (list: readonly string[]) =>
    new Intl.ListFormat(language.intl(), { style: "long", type: "conjunction" }).format(list)

  const label = (value: BudgetLabel): string => {
    if (value.kind === "all") return language.t("usage.budget.all")

    if (value.kind === "each") return language.t("usage.budget.each")

    if (value.kind === "vendors") {
      const params = {
        vendors: vendors(value.vendors),
        price: value.price === undefined ? "" : format.money(value.price, "auto"),
      }

      if (value.price !== undefined)
        return language.t(value.each ? "usage.budget.vendorsPriceEach" : "usage.budget.vendorsPrice", params)

      return language.t(value.each ? "usage.budget.vendorsEach" : "usage.budget.vendors", params)
    }

    if (value.kind === "price")
      return language.t(value.each ? "usage.budget.priceEach" : "usage.budget.price", {
        price: format.money(value.price, "auto"),
      })

    const models =
      value.names.length > 2
        ? language.plural("usage.budget.modelsMore", value.names.length - 2, {
            first: value.names[0],
            second: value.names[1],
          })
        : vendors(value.names)

    return value.each ? language.t("usage.budget.modelsEach", { models }) : models
  }

  const scope = (row: BudgetRow) => {
    const params = { limit: format.money(row.limit, "auto"), workspace: workspace() }

    const amount = {
      you: row.perModel ? "usage.budget.youEach" : "usage.budget.you",
      everyone: row.perModel ? "usage.budget.everyoneEach" : "usage.budget.everyone",
      group: row.perModel ? "usage.budget.groupEach" : "usage.budget.group",
    } as const

    return [language.t(amount[row.sharing], params), ...row.notes.map((value) => note(value, row))].join(" · ")
  }

  const note = (value: BudgetNote, row: BudgetRow) => {
    if (value.kind === "runs-out-first") return language.t("usage.note.runsOutFirst")

    if (value.kind === "paused") return language.t("usage.note.paused", { label: label(row.label) })

    if (value.kind === "includes-web-search") return language.t("usage.note.webSearch")

    if (value.kind === "paused-by")
      return language.t(value.shared ? "usage.note.pausedByWorkspace" : "usage.note.pausedByBudget")

    return language.t("usage.note.currentModel", { model: value.name })
  }

  const footer = () => {
    const value = view().footer

    if (value.kind === "google") {
      if (value.resetsAt === undefined) return ""

      return language.t("usage.footer.resets", { time: format.time(value.resetsAt) })
    }

    if (value.kind === "credits-only") return language.t("usage.footer.creditsOnly", { workspace: workspace() })

    return language.t(value.kind === "budgets-reset" ? "usage.footer.budgetsReset" : "usage.footer.resets", {
      time: format.time(value.resetsAt),
    })
  }

  const callout = (value: Callout) => {
    if (value.kind === "credits")
      return {
        title: language.t("usage.callout.credits.title", { workspace: workspace() }),
        body: language.t("usage.callout.credits.body"),
      }
    const params = { workspace: workspace(), time: format.time(value.resetsAt) }

    if (value.kind === "workspace")
      return {
        title: language.t("usage.callout.workspace.title"),
        body: language.t("usage.callout.workspace.body", params),
      }

    return {
      title: language.t("usage.callout.personal.title"),
      body: language.t("usage.callout.personal.body", params),
    }
  }

  const action = (value: LimitAction) => {
    if (value.kind === "other-models")
      return {
        title: language.t("usage.action.otherModels.title"),
        body:
          value.vendors.length > 0
            ? language.t("usage.action.otherModels.vendors", { vendors: vendors(value.vendors) })
            : language.t("usage.action.otherModels.body"),
      }
    const limit = format.money(value.limit, "auto")

    return {
      title:
        value.vendors.length > 0
          ? language.t("usage.action.each.titleVendors", { vendors: vendors(value.vendors) })
          : language.t("usage.action.each.title"),
      body: value.suggestion
        ? language.t("usage.action.each.suggestion", {
            limit,
            model: value.suggestion.name,
            left: format.money(value.suggestion.left),
          })
        : language.t("usage.action.each.body", { limit }),
    }
  }

  const switchModel = () => {
    dialog.close()
    props.onSwitchModel?.()
  }

  return (
    <UsageFrame
      footer={
        <>
          <span class="flex h-7 min-w-0 flex-1 items-center">
            <Line class="text-v2-text-text-faint">{footer()}</Line>
          </span>
          <Show
            when={props.info.workspace}
            fallback={
              <Button
                variant="ghost"
                class="text-v2-text-text-muted!"
                onClick={() => platform.openExternal(GOOGLE_GUIDE_URL)}
              >
                {language.t("common.learnMore")}
              </Button>
            }
          >
            {(current) => (
              <Button
                variant="ghost"
                class="text-v2-text-text-muted!"
                onClick={() => platform.openExternal(current().usageURL)}
              >
                {language.t("usage.footer.details")}
              </Button>
            )}
          </Show>
        </>
      }
    >
      <Show when={view().callout}>
        {(value) => (
          <div data-slot="usage-callout" class="flex items-stretch gap-0.5 px-4">
            <div class="w-0.5 shrink-0 bg-v2-state-fg-danger" />
            <div class="flex flex-1 flex-col gap-1.5 rounded-r-md bg-v2-state-bg-danger p-3">
              <Line class="font-[530] text-[var(--usage-reached)]">{callout(value()).title}</Line>
              <p class="m-0 text-[13px] leading-text-base font-[440] tracking-[-0.04px] text-[var(--usage-reached)]">
                {callout(value()).body}
              </p>
            </div>
          </div>
        )}
      </Show>
      <Show when={view().google}>{(google) => <GoogleSection google={google()} />}</Show>
      <Show when={view().go}>
        {(rows) => (
          <Section label={language.t("usage.section.go")}>
            <Panel>
              <For each={rows()}>
                {(row, index) => (
                  <>
                    <Show when={index() > 0}>
                      <Divider />
                    </Show>
                    <GoItem row={row} used={language.t("usage.go.used", { percent: Math.round(row.percent) })}>
                      {language.t("usage.go.resetsIn", { duration: format.duration(row.resetsAt) })}
                    </GoItem>
                  </>
                )}
              </For>
            </Panel>
          </Section>
        )}
      </Show>
      <Show when={view().console}>
        <Section label={language.t("usage.section.console")} badge={view().workspace} dimmed={view().dimmed}>
          <Show
            when={view().budgets.length > 0}
            fallback={
              <Panel gap={8}>
                <Message
                  title={language.t("usage.empty.title")}
                  body={language.t("usage.empty.body", { workspace: workspace() })}
                />
              </Panel>
            }
          >
            <Panel>
              <For each={view().budgets}>
                {(row, index) => (
                  <>
                    <Show when={index() > 0}>
                      <Divider />
                    </Show>
                    <Item>
                      <div class="flex items-start justify-between self-stretch">
                        <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                          <Line class="font-[530] text-v2-text-text-base">{label(row.label)}</Line>
                          <p class="m-0 text-[13px] leading-text-compact font-[440] tracking-[-0.04px] text-v2-text-text-muted">
                            {scope(row)}
                          </p>
                        </div>
                        <Spend
                          status={
                            row.reached
                              ? language.t("usage.budget.reached")
                              : language.t("usage.budget.left", { amount: format.money(row.left) })
                          }
                          reached={row.reached}
                        >
                          {row.reached
                            ? language.t("usage.budget.spentOf", {
                                spent: format.money(row.spent),
                                limit: format.money(row.limit, "auto"),
                              })
                            : language.t("usage.budget.of", { limit: format.money(row.limit, "auto") })}
                        </Spend>
                      </div>
                      <Track fill={row.fill} reached={row.reached} />
                    </Item>
                  </>
                )}
              </For>
              <Show when={view().action}>
                {(value) => (
                  <div class="flex items-center gap-4 self-stretch px-4">
                    <div class="flex min-w-0 flex-1 flex-col gap-1">
                      <Line class="font-[530] text-v2-text-text-base">{action(value()).title}</Line>
                      <p class="m-0 text-[13px] leading-text-base font-[440] tracking-[-0.04px] text-v2-text-text-muted">
                        {action(value()).body}
                      </p>
                    </div>
                    <Button variant="neutral" onClick={switchModel}>
                      {language.t("usage.action.switch")}
                    </Button>
                  </div>
                )}
              </Show>
            </Panel>
          </Show>
        </Section>
      </Show>
    </UsageFrame>
  )
}

function GoogleSection(props: { google: GoogleView }) {
  const language = useLanguage()
  const format = useUsageFormat()

  return (
    <Section label={language.t("usage.section.google")}>
      <Show
        when={props.google.status === "available" ? props.google : undefined}
        fallback={
          <Panel gap={8}>
            <Message
              title={language.t("usage.google.unavailable.title")}
              body={language.t("usage.google.unavailable.body")}
            />
          </Panel>
        }
      >
        {(available) => (
          <Panel>
            <Item>
              <div class="flex items-start justify-between gap-2 self-stretch">
                <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                  <Line class="font-[530] text-v2-text-text-base">{language.t("usage.google.monthly")}</Line>
                  <Show when={available().resetsAt}>
                    {(at) => (
                      <Line class="text-v2-text-text-muted">
                        {language.t("usage.go.resetsIn", { duration: format.duration(at()) })}
                      </Line>
                    )}
                  </Show>
                </div>
                <Spend
                  status={language.t("usage.go.used", { percent: formatPercent(available().usedPercent) })}
                  tone={available().tone}
                >
                  {language.t("usage.google.remaining", { percent: formatPercent(available().remainingPercent) })}
                </Spend>
              </div>
              <Track fill={available().usedPercent / 100} tone={available().tone} />
            </Item>
            <Show when={available().models.length > 0}>
              <Divider />
              <Item>
                <ModelShareBreakdown models={available().models} />
              </Item>
            </Show>
          </Panel>
        )}
      </Show>
    </Section>
  )
}

/**
 * Per-model breakdown of a pooled allowance: one stacked proportion bar whose colored segments sum to 100% of usage so
 * far, paired with a compact color legend clearly subtitled as a share of the unified monthly allowance.
 */
export function ModelShareBreakdown(props: { models: readonly GoogleModelShare[]; compact?: boolean }) {
  const language = useLanguage()

  return (
    <div data-slot="usage-model-breakdown" class={props.compact ? "flex flex-col gap-1.5" : "flex flex-col gap-3"}>
      <div class="flex flex-col gap-0.5">
        <Show when={!props.compact}>
          <Line class="font-[530] text-v2-text-text-base">{language.t("usage.google.byModel")}</Line>
        </Show>
        <span
          class={
            props.compact
              ? "text-[11px] leading-4 font-[530] tracking-[0.05px] text-v2-text-text-faint"
              : "text-[12px] leading-4 text-v2-text-text-muted"
          }
        >
          {language.t("usage.google.shareSubtitle")}
        </span>
      </div>
      <div
        data-slot="usage-stacked-bar"
        class="flex h-2 items-center gap-[1px] self-stretch overflow-hidden rounded-[2px] bg-v2-background-bg-layer-03"
      >
        <For each={props.models}>
          {(model, index) => (
            <div
              data-slot="usage-stacked-segment"
              class="h-2 min-w-[2px]"
              style={{
                width: `${model.share}%`,
                "background-color": MODEL_SHARE_COLORS[index() % MODEL_SHARE_COLORS.length],
              }}
            />
          )}
        </For>
      </div>
      <div
        data-slot="usage-model-legend"
        class={props.compact ? "flex flex-wrap items-center gap-x-2.5 gap-y-1" : "flex flex-wrap items-center gap-x-4 gap-y-1.5"}
      >
        <For each={props.models}>
          {(model, index) => (
            <span class="inline-flex min-w-0 items-center gap-1.5 text-[12px] leading-4 text-v2-text-text-muted">
              <span
                aria-hidden="true"
                class="size-2 shrink-0 rounded-[2px]"
                style={{ "background-color": MODEL_SHARE_COLORS[index() % MODEL_SHARE_COLORS.length] }}
              />
              <span class="truncate text-v2-text-text-base">{model.name}</span>
              <span class="shrink-0 tabular-nums">{formatPercent(model.percent)}%</span>
            </span>
          )}
        </For>
      </div>
    </div>
  )
}

function UsageFrame(props: { children: JSX.Element; footer?: JSX.Element }) {
  const language = useLanguage()

  return (
    <Dialog fit>
      <div data-component="usage-dialog" class="flex flex-col self-stretch">
        <DialogHeader>
          <DialogTitleGroup title={language.t("usage.title")} />
        </DialogHeader>
        <DialogBody>
          <div class="flex flex-col gap-4">{props.children}</div>
        </DialogBody>
        <Show when={props.footer}>
          <DialogFooter>{props.footer}</DialogFooter>
        </Show>
      </div>
    </Dialog>
  )
}

function Section(props: { label: string; badge?: string; dimmed?: boolean; children: JSX.Element }) {
  return (
    <div class="flex flex-col gap-3" classList={{ "opacity-60": props.dimmed }}>
      <div class="flex items-center gap-2 pr-5 pl-4">
        <Line class="text-v2-text-text-muted">{props.label}</Line>
        <Show when={props.badge}>
          {(badge) => (
            <span class="flex h-4 items-center rounded-[2px] bg-v2-background-bg-layer-03 px-1 text-[11px] leading-text-tight font-[530] tracking-[0.05px] text-v2-text-text-muted">
              {badge()}
            </span>
          )}
        </Show>
      </div>
      <div class="flex flex-col px-3">{props.children}</div>
    </div>
  )
}

function Panel(props: { gap?: 8 | 16; children: JSX.Element }) {
  return (
    <div
      class="flex flex-col self-stretch rounded-lg border-[0.5px] border-v2-border-border-base bg-v2-background-bg-base py-4"
      classList={{ "gap-2": props.gap === 8, "gap-4": props.gap !== 8 }}
    >
      {props.children}
    </div>
  )
}

function Item(props: { children: JSX.Element }) {
  return <div class="flex flex-col gap-4 self-stretch px-4">{props.children}</div>
}

function Message(props: { title: string; body: string }) {
  return (
    <div class="flex flex-col gap-1 self-stretch px-4">
      <Line class="font-[530] text-v2-text-text-base">{props.title}</Line>
      <p class="m-0 text-[13px] leading-text-base font-[440] tracking-[-0.04px] text-v2-text-text-muted">
        {props.body}
      </p>
    </div>
  )
}

function Divider() {
  return <div class="h-[0.5px] shrink-0 self-stretch bg-v2-border-border-base" />
}

/** One line of 13px text that truncates rather than wraps. */
function Line(props: { class?: string; children: JSX.Element }) {
  return (
    <span
      class={`min-w-0 truncate text-[13px] leading-text-compact font-[440] tracking-[-0.04px] ${props.class ?? ""}`}
    >
      {props.children}
    </span>
  )
}

function GoItem(props: { row: GoRow; used: string; children: JSX.Element }) {
  const language = useLanguage()

  return (
    <Item>
      <div class="flex items-center justify-between self-stretch">
        <Line class="font-[530] text-v2-text-text-base">{language.t(`usage.go.${props.row.window}`)}</Line>
        <Spend status={props.used} reached={props.row.limited}>
          {props.children}
        </Spend>
      </div>
      <Track fill={props.row.percent / 100} reached={props.row.limited} />
    </Item>
  )
}

function resolveTone(props: { reached?: boolean; tone?: UsageTone }): UsageTone {
  if (props.tone) return props.tone

  if (props.reached) return "danger"

  return "neutral"
}

function toneTextClass(tone: UsageTone) {
  if (tone === "danger") return "text-[var(--usage-reached)]"

  if (tone === "warning") return "text-[var(--usage-warning)]"

  return "text-v2-text-text-base"
}

function Spend(props: { status: string; reached?: boolean; tone?: UsageTone; children: JSX.Element }) {
  const tone = () => resolveTone(props)

  return (
    <div class="flex shrink-0 items-center gap-1.5">
      <Line class={`font-[530] tabular-nums ${toneTextClass(tone())}`}>{props.status}</Line>
      <svg width="3" height="3" viewBox="0 0 3 3" aria-hidden="true" class="shrink-0 text-v2-icon-icon-muted">
        <circle cx="1.5" cy="1.5" r="0.5625" fill="currentColor" />
      </svg>
      <Line class="text-v2-text-text-muted tabular-nums">{props.children}</Line>
    </div>
  )
}

export function Track(props: { fill: number; reached?: boolean; tone?: UsageTone }) {
  const tone = () => resolveTone(props)

  return (
    <div class="flex h-2 items-center self-stretch overflow-hidden rounded-[2px] bg-v2-background-bg-layer-03">
      <div
        data-slot="usage-track-fill"
        data-tone={tone()}
        class="h-2"
        classList={{
          "bg-v2-background-bg-inverse": tone() === "neutral",
          "bg-[var(--usage-warning)]": tone() === "warning",
          "bg-[var(--usage-reached)]": tone() === "danger",
        }}
        style={{ width: `${Math.max(0, Math.min(1, props.fill)) * 100}%` }}
      />
    </div>
  )
}