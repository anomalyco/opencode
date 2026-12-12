import type { ModelInfo, SessionMessageAssistant } from "@opencode/client"
import { GoRefusal } from "@opencode/schema/go-refusal"
import { TextAttributes } from "@opentui/core"
import { createEffect, createMemo, createSignal, For, Match, onCleanup, onMount, Show, Switch } from "solid-js"
import { useData } from "../context/data"
import { Keymap } from "../context/keymap"
import { useLocal } from "../context/local"
import { useLocation } from "../context/location"
import { useTheme } from "../context/theme"
import { SplitBorder } from "../ui/border"
import { Link } from "../ui/link"
import { DIALOG_LIST_INSET, DialogHeader, DialogLayout, useDialog } from "../ui/dialog"
import { DialogSelect } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import {
  formatDollars,
  formatDay,
  formatPercent,
  formatReset,
  goActionLabel,
  goWindowName,
  googleTone,
  googleUsageBar,
  limitScope,
  modelUsage,
  goLimitLink,
  goLimitName,
  refusalReset,
  retryReset,
  servedByConsole,
  usageLevel,
  type ModelUsage,
} from "../util/usage-limits"

/**
 * The OpenCode Console limits on this location's models. Limits load once; `refresh` reloads them, since spend moves
 * with every request, and keeps showing the ones already loaded meanwhile.
 */
export function useUsageLimits() {
  const data = useData()
  const location = useLocation()
  const ref = () => location.ref ?? data.location.default()
  const providers = createMemo(() => new Map((data.location.provider.list(ref()) ?? []).map((item) => [item.id, item])))
  const info = () => data.location.usage.limits(ref())
  const usage = (model: ModelInfo) => {
    const value = info()
    return value ? modelUsage(value, model, providers().get(model.providerID)) : undefined
  }
  return {
    /** Undefined until loaded, and null when the location isn't signed in to OpenCode Console. */
    info,
    load: (refresh = false) => {
      if (refresh) data.location.usage.invalidate(ref())
      void data.location.usage.sync(ref()).catch(() => undefined)
    },
    models: () => data.location.model.list(ref()) ?? [],
    usage,
    /** The workspace's Go allowance, shown at the top of `/usage`. */
    go: () => info()?.go,
    /** The connected Google AI Ultra plan's monthly allowance, if signed in. */
    google: () => info()?.google,
    served: (providerID: string) => servedByConsole(providers().get(providerID)),
    /** Whether OpenCode Console serves the provider, Go included. */
    fromConsole: (providerID: string) => providers().get(providerID)?.integrationID === "opencode",
    /** A paid model OpenCode Console serves without any limit on it. */
    unlimited: (model: ModelInfo) =>
      Boolean(info()) &&
      servedByConsole(providers().get(model.providerID)) &&
      !model.cost.every((cost) => cost.input === 0) &&
      usage(model) === undefined,
  }
}

/** How a model's limits read where they are short on space: nothing while there's plenty left. */
export function limitLabel(usage: ModelUsage | undefined, model: ModelInfo) {
  if (!usage) return undefined
  const level = usageLevel(usage, model)
  if (level === "plenty") return undefined
  if (level === "reached") return { text: "Limit reached", danger: true }
  return { text: `${formatDollars(usage.left)} left`, danger: level === "out" }
}

/** `/usage`: the models the workspace limits, with what each has left. */
export function DialogUsage() {
  const limits = useUsageLimits()
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  onMount(() => limits.load(true))
  const key = (model: ModelInfo) => `${model.providerID}/${model.id}`
  const rows = createMemo(() =>
    limits
      .models()
      .flatMap((model) => {
        const usage = limits.usage(model)
        return usage ? [{ model, usage, level: usageLevel(usage, model) }] : []
      })
      .toSorted((a, b) => a.model.name.localeCompare(b.model.name)),
  )
  // The Go allowance comes first, above the Console limits.
  const go = createMemo(() => {
    const value = limits.go()
    if (!value) return []
    return GO_WINDOWS.map(([window, title]) => ({ title, value: `go:${window}`, meter: value[window] }))
  })
  const google = () => limits.google()
  const toneColor = (usedPercent: number) => {
    const tone = googleTone(usedPercent)
    if (tone === "danger") return theme.text.feedback.error.base
    if (tone === "warning") return theme.text.feedback.warning.base
    return undefined
  }
  const googleOptions = createMemo(() => {
    const value = google()
    if (!value) return []
    if (value.status !== "available")
      return [
        {
          title: "Monthly allowance",
          value: "google:allowance",
          category: "Google AI Ultra",
          description: "Usage temporarily unavailable",
        },
      ]
    const bar = googleUsageBar(value.usedPercent)
    const remaining = `${formatPercent(value.remainingPercent)}% remaining`
    const reset = value.resetsAt === undefined ? "" : ` · resets ${formatReset(value.resetsAt)}`
    const open = () => dialog.replace(() => <DialogUsageGoogle />)
    return [
      {
        title: "Monthly allowance",
        value: "google:allowance",
        category: "Google AI Ultra",
        description: `${bar} ${remaining}${reset}`,
        footer: `${formatPercent(value.usedPercent)}% used`,
        footerColor: toneColor(value.usedPercent),
        onSelect: open,
      },
      ...(value.usedPercent > 0
        ? value.models.map((item) => ({
            title: `  ${item.name}`,
            value: `google:model:${item.modelID}`,
            category: "Google AI Ultra",
            description: "share of total usage",
            footer: `${formatPercent(item.percent)}%`,
            onSelect: open,
          }))
        : []),
    ]
  })
  // Spend shared between models would look counted twice on every row, so only the selected one shows it.
  const [active, setActive] = createSignal<string>()
  const selected = () =>
    active() ?? googleOptions()[0]?.value ?? go()[0]?.value ?? (rows()[0] ? key(rows()[0].model) : undefined)
  const resets = () => Math.min(...rows().map((row) => row.usage.resetsAt))

  return (
    <Switch>
      <Match when={limits.info() && !limits.info()?.workspace && limits.info()?.google ? limits.info() : undefined}>
        <DialogUsageGoogle standalone />
      </Match>
      <Match when={limits.info()}>
        {(info) => (
          <DialogSelect
            title="Usage"
            description={[
              info().workspace?.name ? `Workspace: ${info().workspace?.name}` : undefined,
              rows().length > 0
                ? `${go().length > 0 || google() ? "Console limits reset" : "Resets"} ${formatReset(resets())}`
                : undefined,
            ]
              .filter(Boolean)
              .join(" · ")}
            placeholder="Search models"
            options={[
              ...googleOptions(),
              ...go().map((row) => ({
                title: row.title,
                value: row.value,
                category: "OpenCode Go",
                description: `resets ${formatReset(row.meter.resetsAt)}`,
                footer: `${Math.round(row.meter.percent)}% used`,
                footerColor: row.meter.limited ? theme.text.feedback.error.base : undefined,
              })),
              ...rows().map((row) => ({
                title: row.model.name,
                value: key(row.model),
                category: go().length > 0 || google() ? "Console limits" : undefined,
                footer: selected() === key(row.model) ? `${formatDollars(row.usage.left)} left` : undefined,
                footerColor:
                  row.level === "out" || row.level === "reached" ? theme.text.feedback.error.base : undefined,
                onSelect: () => dialog.replace(() => <DialogUsageModel model={row.model} />),
              })),
            ]}
            onMove={(option) => setActive(option.value)}
            emptyView={
              <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
                <text fg={theme.text.muted} wrapMode="word">
                  No limits apply to your models. Paid models stop only if the workspace runs out of credits.
                </text>
              </box>
            }
          />
        )}
      </Match>
      <Match when={limits.info() === null}>
        <DialogLayout header={<DialogHeader title="Usage" />}>
          <text fg={theme.text.muted} wrapMode="word">
            Sign in to OpenCode Console with /connect to see your workspace's usage limits.
          </text>
        </DialogLayout>
      </Match>
      <Match when={true}>
        <DialogLayout header={<DialogHeader title="Usage" />}>
          <text fg={theme.text.muted}>Loading…</text>
        </DialogLayout>
      </Match>
    </Switch>
  )
}

/** Every limit on one model, the one setting what's left marked. */
export function DialogUsageModel(props: { model: ModelInfo }) {
  const limits = useUsageLimits()
  const theme = useTheme().surface("dialog")
  const usage = () => limits.usage(props.model)
  const short = () => {
    const value = usage()
    if (!value) return false
    const level = usageLevel(value, props.model)
    return level === "out" || level === "reached"
  }
  const workspace = () => limits.info()?.workspace?.name

  return (
    <DialogLayout
      header={
        <DialogHeader
          titleView={
            <text fg={theme.text.base}>
              <span style={{ fg: theme.text.muted }}>Usage › </span>
              {props.model.name}
            </text>
          }
        />
      }
    >
      <Show when={usage()} fallback={<text fg={theme.text.muted}>No limits apply to {props.model.name}.</text>}>
        {(value) => (
          <box gap={1}>
            <box>
              <text fg={short() ? theme.text.feedback.error.base : theme.text.base} attributes={TextAttributes.BOLD}>
                {formatDollars(value().left)} remaining
              </text>
              <text fg={theme.text.muted}>Resets {formatReset(value().resetsAt)}</text>
            </box>
            <box>
              <text fg={theme.text.muted}>Limits</text>
              <For each={value().limits}>
                {(item, index) => (
                  <box>
                    <text fg={theme.text.base}>
                      <span
                        style={{
                          fg:
                            index() > 0
                              ? theme.text.muted
                              : value().reached
                                ? theme.text.feedback.error.base
                                : theme.text.feedback.warning.base,
                        }}
                      >
                        {index() === 0 ? "•" : "-"}{" "}
                      </span>
                      {formatDollars(item.spent)} used of {formatDollars(item.budget.limit)}
                    </text>
                    <box paddingLeft={2}>
                      <text fg={theme.text.muted} wrapMode="word">
                        {limitScope(item.budget, workspace())}
                      </text>
                    </box>
                  </box>
                )}
              </For>
            </box>
          </box>
        )}
      </Show>
    </DialogLayout>
  )
}

/** Google AI Ultra pooled monthly allowance: one ASCII bar and plain labeled per-model shares. */
export function DialogUsageGoogle(props: { standalone?: boolean } = {}) {
  const limits = useUsageLimits()
  const theme = useTheme().surface("dialog")
  const google = () => limits.google()
  const toneColor = (usedPercent: number) => {
    const tone = googleTone(usedPercent)
    if (tone === "danger") return theme.text.feedback.error.base
    if (tone === "warning") return theme.text.feedback.warning.base
    return theme.text.base
  }

  return (
    <DialogLayout
      header={
        props.standalone ? (
          <DialogHeader title="Usage" />
        ) : (
          <DialogHeader
            titleView={
              <text fg={theme.text.base}>
                <span style={{ fg: theme.text.muted }}>Usage › </span>
                Google AI Ultra
              </text>
            }
          />
        )
      }
    >
      <Show
        when={(() => {
          const value = google()
          return value?.status === "available" ? value : undefined
        })()}
        fallback={
          <box>
            <Show when={props.standalone}>
              <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
                Google AI Ultra
              </text>
            </Show>
            <text fg={theme.text.muted} wrapMode="word">
              Usage temporarily unavailable
            </text>
          </box>
        }
      >
        {(value) => (
          <box gap={1}>
            <box>
              <Show when={props.standalone}>
                <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
                  Google AI Ultra
                </text>
              </Show>
              <text fg={toneColor(value().usedPercent)}>
                Monthly allowance: {formatPercent(value().usedPercent)}% used ({formatPercent(value().remainingPercent)}
                % remaining)
              </text>
              <text fg={toneColor(value().usedPercent)}>
                {googleUsageBar(value().usedPercent)} {formatPercent(value().usedPercent)}% used
              </text>
              <Show when={value().resetsAt !== undefined}>
                <text fg={theme.text.muted}>Resets {formatReset(value().resetsAt!)}</text>
              </Show>
            </box>
            <Show when={value().usedPercent > 0 && value().models.length > 0}>
              <box>
                <text fg={theme.text.muted}>Usage by model (share of total usage):</text>
                <For each={value().models}>
                  {(item) => (
                    <text fg={theme.text.base}>
                      {"  "}
                      {item.name}: {formatPercent(item.percent)}%
                    </text>
                  )}
                </For>
              </box>
            </Show>
          </box>
        )}
      </Show>
    </DialogLayout>
  )
}

const GO_WINDOWS = [
  ["rolling", "5-hour"],
  ["weekly", "Weekly"],
  ["monthly", "Monthly"],
] as const

// Each warning shows once per model while OpenCode runs, however many sessions use the model.
const warned = new Set<string>()

/** Reloads limits as the session's turns end, and warns once as the selected model runs low and once at its limit. */
export function useUsageAlerts(sessionID: () => string) {
  const data = useData()
  const local = useLocal()
  const toast = useToast()
  const keymap = Keymap.use()
  const limits = useUsageLimits()
  onCleanup(
    data.on("session.execution.succeeded", (event) => {
      if (event.data.sessionID === sessionID() && limits.info()) limits.load(true)
    }),
  )
  createEffect(() => {
    const selected = local.model.current()
    const model = limits
      .models()
      .find((item) => item.providerID === selected?.providerID && item.id === selected?.modelID)
    const usage = model && limits.usage(model)
    if (!model || !usage) return
    const level = usageLevel(usage, model)
    if (level === "plenty") return
    const key = `${model.providerID}/${model.id}:${level === "reached" ? "reached" : "low"}`
    if (warned.has(key)) return
    warned.add(key)
    if (level === "reached") {
      toast.show({
        title: `${model.name} limit reached`,
        message: `Resets ${formatReset(usage.resetsAt)}`,
        variant: "error",
        action: { label: "Switch model", run: () => keymap.dispatch("model.list") },
      })
      return
    }
    toast.show({
      title: `Running low on ${model.name}`,
      message: `${formatDollars(usage.left)} left · resets ${formatReset(usage.resetsAt)}`,
      variant: "warning",
      action: { label: "View usage", run: () => keymap.dispatch("usage.show") },
    })
  })
}

/** Why a turn stopped at a usage limit or for lack of credits, and how to keep going; nothing for other errors. */
export function useLimitNotice(message: () => SessionMessageAssistant) {
  const limits = useUsageLimits()
  const shortcut = Keymap.useShortcut("model.list")
  return createMemo(() => {
    const value = message()
    const error = value.error
    if (!error) return
    const reset = refusalReset(error) ?? retryReset(error, value.time.completed ?? value.time.created)
    const resets = reset === undefined ? "" : `Resets ${formatReset(reset)}. `
    const name =
      limits.models().find((item) => item.providerID === value.model.providerID && item.id === value.model.id)?.name ??
      value.model.id
    const go = goNotice(error, resets, limits.fromConsole(value.model.providerID))
    if (go) return { ...go, key: shortcut() ?? "/models" }
    if (error.type === "provider.go-limit")
      return {
        title: `OpenCode Go ${[goLimitName(error), "usage limit reached"].filter(Boolean).join(" ")}`,
        body: `${resets}Switch to a free model with`,
        key: shortcut() ?? "/models",
        link: { label: "Or turn on Extra Usage on your Go page to keep going now:", href: goLimitLink(error) },
      }
    if (error.type === "provider.model-budget-limit")
      return { title: `${name} usage limit reached`, body: `${resets}Switch model with`, key: shortcut() ?? "/models" }
    if (error.type === "provider.budget-limit")
      return {
        title: "Usage limit reached",
        body: `${resets}Paid models are paused. Switch to a free model with`,
        key: shortcut() ?? "/models",
      }
    if (error.status === 402 && limits.served(value.model.providerID))
      return {
        title: `${limits.info()?.workspace?.name ?? "Your workspace"} is out of credits`,
        body: "Paid models are paused until an admin adds credits in OpenCode Console.",
      }
    return undefined
  })
}

/**
 * A Go refusal, usage limit or empty balance says what happened, when Go comes back, and links the steps OpenCode
 * Console offers in its metadata. Without an offered step it is left to the notice or error line shown before, except
 * that a limit or empty balance names who can take the step.
 */
function goNotice(error: NonNullable<SessionMessageAssistant["error"]>, resets: string, fromConsole: boolean) {
  // Console's free limit says the workspace has Go while this client is still on a free model: the fix is to pick a
  // Go model, not a step in Console's metadata.
  if (error.type === "provider.go-active")
    return { title: "OpenCode Go is active", body: "Switch to an OpenCode Go model with" }
  // Any provider can answer 402 with a body, so only OpenCode Console's own gets Go's wording.
  const funding = error.status === 402 && fromConsole
  if (!funding && error.type !== "provider.go-limit" && error.type !== "provider.go-access") return
  const refusal = GoRefusal.decode(error.response?.body)
  if (!refusal) return
  const plan = GoRefusal.planName(refusal.product)
  const links = [refusal.action, refusal.secondary].flatMap((action) =>
    action ? [{ label: `${goActionLabel(action.kind, plan)}:`, href: action.url }] : [],
  )
  // Console offers no step to a plain member or a service key, only who can take it, so the notice says the same.
  const admin = (text: string) => (links.length > 0 ? "" : `${text} `)
  if (funding) {
    if (refusal.source === undefined || (links.length === 0 && refusal.workspace === undefined)) return
    const title = refusal.source === "go_balance" ? "OpenCode Go limit used up" : "Your balance is empty"
    const empty = refusal.source === "go_balance" ? "Your balance has run out. " : ""
    return {
      title,
      body: `${empty}${admin("An owner or admin can add balance.")}Switch to a free model with`,
      links,
    }
  }
  if (error.type === "provider.go-limit") {
    const title = `OpenCode ${plan} ${[goWindowName(refusal.limitName), "limit reached"].filter(Boolean).join(" ")}`
    if (links.length === 0 && refusal.workspace === undefined) return
    return {
      title,
      body: `${resets}${admin("An owner or admin can turn on Use balance.")}Switch to a free model with`,
      links,
    }
  }
  if (links.length === 0) return
  const body = (text: string) => ({ body: `${text} Switch to a free model with`, links })
  if (refusal.reason === "ended")
    return { title: `OpenCode ${plan} has ended`, ...body("Your sessions and settings are unchanged.") }
  if (refusal.reason === "paused")
    return refusal.resumesAt === undefined
      ? { title: `OpenCode ${plan} is paused`, ...body("It resumes on its own at the end of the pause.") }
      : {
          title: `OpenCode ${plan} is paused until ${formatDay(refusal.resumesAt)}`,
          ...body("It resumes on its own then."),
        }
  if (refusal.reason === "lapsed")
    return {
      title: `OpenCode ${plan} is waiting for its renewal`,
      ...body(
        refusal.action?.kind === "pay"
          ? `${plan} comes back as soon as next month is paid.`
          : `${plan} comes back once the payment method is updated.`,
      ),
    }
  return undefined
}

export function UsageLimitNotice(props: {
  notice: {
    title: string
    body: string
    key?: string
    link?: { label: string; href: string }
    links?: ReadonlyArray<{ label: string; href: string }>
  }
}) {
  const theme = useTheme()
  return (
    <box
      marginLeft={2}
      border={["left"]}
      customBorderChars={SplitBorder.customBorderChars}
      borderColor={theme.border.base}
      paddingLeft={1}
      paddingTop={1}
      paddingBottom={1}
    >
      <text fg={theme.text.base}>{props.notice.title}</text>
      <text fg={theme.text.muted} wrapMode="word">
        {props.notice.body}
        <Show when={props.notice.key}>
          {(key) => (
            <>
              {" "}
              <span style={{ fg: theme.text.base }}>{key()}</span> to continue.
            </>
          )}
        </Show>
      </text>
      <Show when={props.notice.link}>
        {(link) => (
          <box paddingTop={1}>
            <text fg={theme.text.muted} wrapMode="word">
              {link().label}
            </text>
            <Link href={link().href} fg={theme.text.base} />
          </box>
        )}
      </Show>
      <Show when={props.notice.links?.length}>
        <box paddingTop={1}>
          <For each={props.notice.links}>
            {(link, index) => (
              <box paddingTop={index() > 0 ? 1 : 0}>
                <text fg={theme.text.muted} wrapMode="word">
                  {link.label}
                </text>
                <Link href={link.href} fg={theme.text.base} />
              </box>
            )}
          </For>
        </box>
      </Show>
    </box>
  )
}
