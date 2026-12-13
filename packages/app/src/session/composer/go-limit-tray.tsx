import { createEffect, createMemo, createSignal, For, on, onCleanup, Show, untrack } from "solid-js"
import { Option, Schema } from "effect"
import type { SessionMessageInfo, SessionStepFailed } from "@opencode/client/promise"
import { GoRefusal } from "@opencode/schema/go-refusal"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useData } from "@/runtime/server/current"
import { useGlobal } from "@/runtime/server/runtime"
import { useWorkspaceLocation } from "@/workspaces/location"
import { CONSOLE_URL, goURL } from "@/providers/console-url"
import { isFreeModel } from "@/providers/models/models"
import type { ModelSelection } from "@/providers/models/selection"
import { formatLimitReset } from "../usage-exceeded-dialogs"
import { Grow } from "./spring-height"

// OpenCode Console names the workspace and the limit (5 hour, weekly or monthly) in its Go usage limit refusal.
const decodeGoLimitBody = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      metadata: Schema.Struct({ workspace: Schema.optional(Schema.String), limitName: Schema.optional(Schema.String) }),
    }),
  ),
)

// Checks whether the raw refusal metadata included an `action` or `secondary` field (even one with a future kind
// unknown to this client), so an owner isn't shown "An owner or admin can..." when Console actually offered a step.
const decodeRawActions = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      metadata: Schema.Struct({ action: Schema.optional(Schema.Unknown), secondary: Schema.optional(Schema.Unknown) }),
    }),
  ),
)

function hasRawAction(body: string | undefined) {
  const meta = Option.getOrUndefined(decodeRawActions(body))?.metadata

  return meta?.action !== undefined || meta?.secondary !== undefined
}

type GoLimit = {
  name?: string
  reset?: string
  link: string
  /** The free limit refused a workspace that has Go; the fix is choosing a Go model, not subscribing. */
  goActive?: boolean
  /** What the gateway's metadata says, and the steps it offers. */
  next?: GoNext
}

type GoNext = {
  title: string
  body?: string
  actions: ReadonlyArray<{ label: string; url: string }>
}

const actionKeys = {
  renew: "session.goAction.renew",
  pay: "session.goAction.pay",
  update_payment: "session.goAction.updatePayment",
  resume: "session.goAction.resume",
  extra_usage: "session.goAction.extraUsage",
  upgrade: "session.goAction.upgrade",
  add_balance: "session.goAction.addBalance",
} as const

type StepFailure = Pick<SessionStepFailed, "created" | "data">

// Which refusals the tray and the prompt restore already handled, for the whole app rather than one session view, so
// leaving a session and coming back while its refusal is still fresh doesn't offer it again.
const handled = { tray: new Set<string>(), recall: new Set<string>() }

/** Claims `failure` for `use`, once per session and failed step: false when it was already handled. */
export function claimFailure(use: keyof typeof handled, failure: StepFailure) {
  // A retry can fail the same step again, so when it failed is part of the step's failure.
  const key = `${failure.data.sessionID}:${failure.data.assistantMessageID}:${failure.created}`

  if (handled[use].has(key)) return false
  handled[use].add(key)

  return true
}

/**
 * The failure that ended the session's last step, read from its history while it is fresh. A new session's first
 * prompt can be refused before the session view listens for it, while the draft is still becoming the session.
 */
export function recentFailure(
  sessionID: string | undefined,
  messages: ReadonlyArray<SessionMessageInfo>,
): StepFailure | undefined {
  // The run's end marker follows the refused step.
  const last = messages.findLast((item) => item.type !== "idle")

  if (!sessionID || last?.type !== "assistant" || !last.error || last.time.completed === undefined) return

  if (Date.now() - last.time.completed > 60_000) return

  return { created: last.time.completed, data: { sessionID, assistantMessageID: last.id, error: last.error } }
}

const windowKeys = {
  "5 hour": "session.goLimit.window.fiveHour",
  weekly: "session.goLimit.window.weekly",
  monthly: "session.goLimit.window.monthly",
} as const

function goLimit(locale: string, event: StepFailure): GoLimit {
  const metadata = Option.getOrUndefined(decodeGoLimitBody(event.data.error.response?.body))?.metadata
  const workspace = metadata?.workspace

  return {
    name: metadata?.limitName,
    reset:
      event.data.error.type === "provider.go-limit"
        ? formatLimitReset(locale, event.created, event.data.error.retryAfterMs)
        : undefined,
    // The Go page is where the workspace turns on Use balance to keep going on its balance.
    link: workspace ? goURL({ workspaceID: workspace }) : CONSOLE_URL,
  }
}

// A tray that grows out from under the composer, like the queue panel, when an OpenCode Go subscriber reaches a usage
// limit: when Go is back, and how to keep going now.
export function SessionGoLimitTray(props: {
  sessionID: string | undefined
  messages: () => ReadonlyArray<SessionMessageInfo>
  selection: () => ModelSelection | undefined
}) {
  const language = useLanguage()
  const platform = usePlatform()
  const dialog = useDialog()
  const data = useData()
  const global = useGlobal()
  const location = useWorkspaceLocation()
  const [limit, setLimit] = createSignal<GoLimit>()

  // A Go refusal, limit or empty balance names what happened and links the steps OpenCode Console offers in its
  // metadata. Console offers no step to a plain member or a service key, so a limit or empty balance then says who can
  // take it; other refusals without a step keep the tray out of the way.
  const next = (event: StepFailure): GoNext | undefined => {
    const refusal = GoRefusal.decode(event.data.error.response?.body)

    if (!refusal) return

    // Go Plus and Go Teams name themselves. Titles name OpenCode, as the TUI's notices do.
    const product = GoRefusal.planName(refusal.product)
    const plan = `OpenCode ${product}`

    const actions = [refusal.action, refusal.secondary].flatMap((action) =>
      action ? [{ label: language.t(actionKeys[action.kind], { product }), url: action.url }] : [],
    )

    const rawAction = hasRawAction(event.data.error.response?.body)

    if (event.data.error.status === 402) {
      if (refusal.source === undefined || (actions.length === 0 && (refusal.workspace === undefined || rawAction)))
        return

      const empty = refusal.source === "go_balance" ? language.t("session.goBalance.empty") : undefined
      const admin = actions.length === 0 ? language.t("session.goBalance.ownerOrAdmin") : undefined

      return {
        title: language.t(refusal.source === "go_balance" ? "session.goBalance.goTitle" : "session.goBalance.title"),
        body: [empty, admin].filter(Boolean).join(" ") || undefined,
        actions,
      }
    }

    if (event.data.error.type === "provider.go-limit") {
      const window =
        refusal.limitName === "5 hour" || refusal.limitName === "weekly" || refusal.limitName === "monthly"
          ? windowKeys[refusal.limitName]
          : undefined

      const title = window
        ? language.t("session.goLimit.titleWindow", { product: plan, name: language.t(window) })
        : language.t("session.goLimit.title")

      if (actions.length > 0) return { title, actions }

      if (refusal.workspace !== undefined && !rawAction)
        return { title, body: language.t("session.goLimit.ownerOrAdmin"), actions }

      return
    }

    if (actions.length === 0) return

    if (refusal.reason === "ended")
      return {
        title: language.t("session.goAccess.ended", { product: plan }),
        body: language.t("session.goAccess.unchanged"),
        actions,
      }

    if (refusal.reason === "lapsed") {
      const kind = (refusal.action ?? refusal.secondary)?.kind

      const lapsedBody = {
        pay: "session.goAccess.lapsedPay",
        update_payment: "session.goAccess.lapsedUpdatePayment",
      } as const

      return {
        title: language.t("session.goAccess.lapsed", { product: plan }),
        body: kind === "pay" || kind === "update_payment" ? language.t(lapsedBody[kind]) : undefined,
        actions,
      }
    }

    if (refusal.reason === "paused")
      return refusal.resumesAt === undefined
        ? {
            title: language.t("session.goAccess.pausedUndated", { product: plan }),
            actions,
          }
        : {
            title: language.t("session.goAccess.paused", {
              product: plan,
              date: new Intl.DateTimeFormat(language.locale(), { month: "short", day: "numeric" }).format(
                refusal.resumesAt,
              ),
            }),
            body: language.t("session.goAccess.pausedBody"),
            actions,
          }

    return
  }

  const model = createMemo(() => {
    const current = props.selection()?.current()

    return current && `${current.provider.id}:${current.id}`
  })

  // Switching models dismisses the tray; the session's model loading after a refusal it shows from history does not.
  createEffect(
    on(
      model,
      (next, previous) => {
        if (previous !== undefined && next !== previous) setLimit(undefined)
      },
      { defer: true },
    ),
  )

  const show = (event: StepFailure) => {
    if (!props.sessionID || event.data.sessionID !== props.sessionID || !claimFailure("tray", event)) return

    const type = event.data.error.type

    if (
      type !== "provider.go-limit" &&
      type !== "provider.go-access" &&
      type !== "provider.go-active" &&
      event.data.error.status !== 402
    )
      return

    if (type === "provider.go-active") {
      setLimit({
        ...goLimit(language.locale(), event),
        goActive: true,
        next: {
          title: language.t("session.goActive.title"),
          body: language.t("session.goActive.body"),
          actions: [],
        },
      })

      return
    }

    const notice = next(event)

    if (type !== "provider.go-limit" && !notice) return

    setLimit({ ...goLimit(language.locale(), event), next: notice })
  }

  onCleanup(location().event.on("session.step.failed", show))

  // A refusal that arrived before the tray listened for this session still shows once the session's history has it.
  createEffect(() => {
    const failure = recentFailure(props.sessionID, props.messages())

    if (failure) untrack(() => show(failure))
  })

  // The next step means the user found a way to keep going, so the tray has done its job.
  onCleanup(
    location().event.on("session.step.started", (event) => {
      if (event.data.sessionID === props.sessionID) setLimit(undefined)
    }),
  )

  const title = (current: GoLimit) => {
    if (current.next) return current.next.title
    const name = current.name

    return name ? language.t("session.goLimit.titleNamed", { name }) : language.t("session.goLimit.title")
  }

  const freeModel = () => props.selection()?.list().find(isFreeModel)

  const switchToFree = () => {
    const model = freeModel()

    if (!model) return
    props.selection()?.set({ providerID: model.provider.id, modelID: model.id }, { recent: true })
    setLimit(undefined)
  }

  // Reload the catalog first: the refusal can arrive before the periodic Console config refresh brought Go in.
  const chooseGo = async () => {
    const ref = location().ref
    data.location.provider.invalidate(ref)
    data.location.model.invalidate(ref)

    const synced = await Promise.all([data.location.provider.sync(ref), data.location.model.sync(ref)]).then(
      () => true,
      () => false,
    )

    const models =
      props
        .selection?.()
        ?.list()
        .filter((model) => model.provider.id === "opencode-go") ?? []

    // A failed sync leaves the tray in place so the user can try again; it says nothing about the workspace.
    if (!synced) return

    setLimit(undefined)

    // The refusal names the workspace that has Go. If this client is signed in to another one, its catalog has no Go
    // models to pick, so connecting the OpenCode account is the step that fixes it.
    if (models.length === 0) {
      const { DialogConnectProvider, useProviderConnectController } = await import("@/providers/connect/dialog")
      const controller = useProviderConnectController()
      controller.select("opencode")
      void dialog.show(() => (
        <DialogConnectProvider
          controller={controller}
          directory={location().directory}
          selection={props.selection?.()}
          standalone
        />
      ))

      return
    }

    global.models.show(models.map((model) => ({ providerID: model.provider.id, modelID: model.id })))

    const { DialogSelectModel } = await import("@/providers/models/select-dialog")

    void dialog.show(() => <DialogSelectModel provider="opencode-go" model={props.selection?.()} />)
  }

  return (
    <Grow when={limit()} fade class="relative z-0">
      {(current) => (
        <div
          data-component="session-go-limit-tray"
          role="status"
          class="relative z-0 -mb-3 flex items-center gap-2.5 rounded-xl bg-v2-background-bg-base ps-3 pe-1.5 pt-1.5 pb-[18px] shadow-[inset_0_0_0_0.5px_var(--v2-border-border-base)]"
          classList={{ "flex-wrap gap-y-1": !!current.next }}
        >
          {/* The title and the sentence that says when Go comes back each get a line and never truncate: the buttons
              wrap below them instead. */}
          <div
            data-slot="session-go-limit-message"
            class="min-w-0 flex-1 text-[13px] font-[440] leading-[var(--line-height-compact)] text-v2-text-text-muted [font-variant-numeric:tabular-nums]"
            classList={{ truncate: !current.next, "min-w-[min(100%,18rem)]": !!current.next }}
          >
            <span class="font-[530] text-v2-text-text-base" classList={{ block: !!current.next }}>
              {title(current)}
            </span>
            <Show when={current.reset}>{(time) => <> {language.t("session.goLimit.reset", { time: time() })}</>}</Show>
            <Show when={current.next?.body}>{(body) => <> {body()}</>}</Show>
          </div>
          <div
            class="ms-auto flex items-center gap-1"
            classList={{ "shrink-0": !current.next, "max-w-full flex-wrap justify-end": !!current.next }}
          >
            <Show when={current.goActive}>
              <Button
                data-action="session-go-active-choose"
                type="button"
                size="small"
                variant="contrast"
                class="![font-weight:530]"
                onClick={() => void chooseGo()}
              >
                {language.t("session.goActive.choose")}
              </Button>
            </Show>
            <Show when={!current.goActive && current.next}>
              {(notice) => (
                <For each={notice().actions}>
                  {(action, index) => (
                    <Button
                      data-action={`session-go-next-${index()}`}
                      type="button"
                      size="small"
                      variant={index() === 0 && !freeModel() ? "contrast" : "ghost-faint"}
                      class="![font-weight:530]"
                      onClick={() => platform.openExternal(action.url)}
                    >
                      {action.label}
                    </Button>
                  )}
                </For>
              )}
            </Show>
            <Show when={!current.next}>
              <Button
                data-action="session-go-limit-extra-usage"
                type="button"
                size="small"
                variant={freeModel() ? "ghost-faint" : "contrast"}
                class="![font-weight:530]"
                onClick={() => platform.openExternal(current.link)}
              >
                {language.t("session.goLimit.extraUsage")}
              </Button>
            </Show>
            <Show when={!current.goActive && freeModel()}>
              <Button
                data-action="session-go-limit-free"
                type="button"
                size="small"
                variant="contrast"
                class="![font-weight:530]"
                onClick={switchToFree}
              >
                {language.t("session.goLimit.switchFree")}
              </Button>
            </Show>
            <IconButton
              data-action="session-go-limit-dismiss"
              type="button"
              size="small"
              variant="ghost-muted"
              icon={<Icon name="close" />}
              aria-label={language.t("common.dismiss")}
              onClick={() => setLimit(undefined)}
            />
          </div>
        </div>
      )}
    </Grow>
  )
}
