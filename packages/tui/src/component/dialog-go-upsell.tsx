import { RGBA, TextAttributes, type Renderable } from "@opentui/core"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import type { FormAnswer, IntegrationOauthConnectOutput, IntegrationOAuthMethod } from "@opencode/client"
import * as Open from "@opencode/util/open"
import { firstAllowedGoModel } from "@opencode/util/go-models"
import { createEffect, createMemo, createSignal, For, Match, onCleanup, Show, Switch } from "solid-js"
import { useConfig } from "../config"
import { useClient } from "../context/client"
import { useClipboard } from "../context/clipboard"
import { useData } from "../context/data"
import { Keymap } from "../context/keymap"
import { useLocal } from "../context/local"
import { useLocation } from "../context/location"
import { useTheme } from "../context/theme"
import { tint } from "../theme/color"
import { DialogFooter, type DialogFooterActions, DialogHeader, DialogLayout, useDialog } from "../ui/dialog"
import { Link } from "../ui/link"
import { useToast } from "../ui/toast"
import { errorMessage } from "../util/error"
import { credentialConnections } from "./dialog-integration"
import { DialogModel } from "./dialog-model"
import "./go-upsell-art"

export const GO_URL = "https://opencode.ai/go"
export const GO_UPSELL_URL = "https://opencode.ai/go?utm_source=opencode-tui&utm_medium=app&utm_campaign=go-upsell"
const ACTIONS = ["don't show again", "dismiss", "subscribe"] as const
type Action = (typeof ACTIONS)[number]
type IntegrationAttempt = IntegrationOauthConnectOutput["data"]
type ConnectPhase = "loading" | "auth" | "waiting" | "error"
type ErrorKind = "missing" | "request"
const OAUTH_CODE = /[A-Z0-9]{4}-[A-Z0-9]{4,5}/
const WAIT_POLL_MS = 5_000
const MISSING_INTEGRATION = "OpenCode Console integration is unavailable. Retry to check again."
const MISSING_METHOD = "OpenCode Console device sign-in is unavailable. Retry or connect with /connect."

let inflightConnect: Promise<void> = Promise.resolve()
function trackConnect(task: Promise<void>) {
  const next = task.catch(() => undefined)
  inflightConnect = inflightConnect.then(() => next)
}

export function waitForGoUpsellConnect() {
  return inflightConnect
}

function openGoUrl(toast: ReturnType<typeof useToast>) {
  Open.openUrl(GO_UPSELL_URL).catch(() =>
    toast.show({
      message: `Could not open the browser. Open ${GO_URL} manually or press u to copy the link.`,
      variant: "warning",
    }),
  )
}

export function DialogGoUpsell(props: {
  canContinue?: () => boolean
  onSubscribe: () => void
  onDontShowAgain: () => void
}) {
  const dialog = useDialog()
  const toast = useToast()
  const dimensions = useTerminalDimensions()
  const theme = useTheme().surface("dialog")
  const config = useConfig().data
  const narrow = () => dimensions().width < 52
  const short = () => dimensions().height < 22
  const compact = () => short() || dimensions().height < (narrow() ? 26 : 22)
  const animate = () => (config.animations ?? true) && !compact()
  const [selected, setSelected] = createSignal<Action>("subscribe")
  const [anchor, setAnchor] = createSignal<Renderable>()
  // Text sits on a translucent panel so the rings stay legible behind it.
  const textBg = () => {
    const [r, g, b] = theme.background.base.toInts()
    return RGBA.fromInts(r, g, b, 186)
  }
  const primary = () => theme.background.action.primary.focused

  createEffect(() => {
    if (!short()) return
    dialog.setCentered(true)
    onCleanup(() => {
      if (dialog.stack.length > 0) dialog.setCentered(false)
    })
  })

  const run = (action: Action) => {
    if (action === "subscribe") {
      openGoUrl(toast)
      dialog.replace(() => <DialogGoUpsellConnect canContinue={props.canContinue} onSubscribed={props.onSubscribe} />)
      return
    }
    if (action === "don't show again") props.onDontShowAgain()
    dialog.clear()
  }
  const step = (by: number) =>
    setSelected((value) => ACTIONS[(ACTIONS.indexOf(value) + by + ACTIONS.length) % ACTIONS.length]!)

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      { bind: "return", title: "Confirm Go option", group: "Dialog", run: () => run(selected()) },
      { bind: "left", title: "Previous Go option", group: "Dialog", run: () => step(-1) },
      { bind: "up", title: "Previous Go option", group: "Dialog", run: () => step(-1) },
      { bind: "shift+tab", title: "Previous Go option", group: "Dialog", run: () => step(-1) },
      { bind: "right", title: "Next Go option", group: "Dialog", run: () => step(1) },
      { bind: "down", title: "Next Go option", group: "Dialog", run: () => step(1) },
      { bind: "tab", title: "Next Go option", group: "Dialog", run: () => step(1) },
    ],
  }))

  const button = (action: Action) => (
    <box
      paddingLeft={2}
      paddingRight={2}
      backgroundColor={selected() === action ? primary() : RGBA.fromInts(0, 0, 0, 0)}
      onMouseOver={() => setSelected(action)}
      onMouseUp={() => run(action)}
    >
      <text
        fg={
          selected() === action
            ? theme.text.action.primary.focused
            : action === "subscribe"
              ? theme.text.base
              : theme.text.muted
        }
        bg={selected() === action ? undefined : textBg()}
        attributes={selected() === action ? TextAttributes.BOLD : undefined}
      >
        {action}
      </text>
    </box>
  )

  const inset = () => (narrow() ? 2 : 3)
  const bodyMaxHeight = () => {
    const topInset = short() ? 1 : Math.floor(dimensions().height / 4) + 1
    const footerRows = narrow() ? ACTIONS.length : 1
    const gaps = short() ? 1 : 4
    return Math.max(2, dimensions().height - topInset - footerRows - gaps)
  }

  return (
    <box>
      <Show when={!compact()}>
        <box position="absolute" top={-1} left={0} right={0} bottom={0} zIndex={0}>
          <go_upsell_art
            width="100%"
            height="100%"
            animate={animate()}
            background={theme.background.base}
            primary={primary()}
            logoBase={tint(theme.background.base, theme.text.base, 0.62)}
            logoAnchor={anchor()}
          />
        </box>
      </Show>
      <box zIndex={1} paddingLeft={inset()} paddingRight={inset()} paddingBottom={short() ? 0 : 1} gap={short() ? 0 : 1}>
        <box flexDirection="row" justifyContent="space-between" flexShrink={0}>
          <text attributes={TextAttributes.BOLD} fg={theme.text.base} bg={textBg()}>
            Free limit reached
          </text>
          <text fg={theme.text.muted} bg={textBg()} onMouseUp={() => dialog.clear()}>
            esc
          </text>
        </box>
        <Show
          when={!compact()}
          fallback={
            <scrollbox maxHeight={bodyMaxHeight()} flexShrink={1}>
              <text fg={theme.text.muted} bg={textBg()} wrapMode="word">
                You've used today's free messages.
              </text>
              <text fg={theme.text.muted} bg={textBg()} wrapMode="word">
                OpenCode Go gives you reliable access to the best open-source models for $10/month.
              </text>
              <Link href={GO_UPSELL_URL} fg={primary()} bg={textBg()} wrapMode="none">
                {GO_URL}
              </Link>
            </scrollbox>
          }
        >
          <box>
            <text fg={theme.text.muted} bg={textBg()} wrapMode="word">
              You've used today's free messages.
            </text>
            <text fg={theme.text.muted} bg={textBg()} wrapMode="word">
              OpenCode Go gives you reliable access to the best open-source models for $10/month.
            </text>
          </box>
          <box ref={setAnchor} height={7} paddingBottom={1} alignItems="center" justifyContent="flex-end">
            <Link href={GO_UPSELL_URL} fg={primary()} bg={textBg()} wrapMode="none">
              {GO_URL}
            </Link>
          </box>
        </Show>
        <Show
          when={!narrow()}
          fallback={
            <box flexDirection="column" alignItems="flex-start" flexShrink={0}>
              <For each={ACTIONS}>{(action) => button(action)}</For>
            </box>
          }
        >
          <box flexDirection="row" justifyContent="space-between" flexShrink={0}>
            {button("don't show again")}
            <box flexDirection="row" gap={1}>
              <For each={["dismiss", "subscribe"] as const}>{(action) => button(action)}</For>
            </box>
          </box>
        </Show>
      </box>
    </box>
  )
}

export function DialogGoUpsellConnect(props: {
  canContinue?: () => boolean
  onSubscribed: () => void
  pollIntervalMs?: number
}) {
  const data = useData()
  const currentLocation = useLocation()
  const location = currentLocation.ref ?? data.location.default()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const clipboard = useClipboard()
  const local = useLocal()
  const theme = useTheme().surface("dialog")
  const [phase, setPhase] = createSignal<ConnectPhase>("loading")
  const [attempt, setAttempt] = createSignal<IntegrationAttempt>()
  const [error, setError] = createSignal<string>()
  const [errorKind, setErrorKind] = createSignal<ErrorKind>()
  const [checking, setChecking] = createSignal(false)
  const [checkedOnce, setCheckedOnce] = createSignal(false)
  const [checkError, setCheckError] = createSignal<string>()

  const integrations = createMemo(() => data.location.integration.list(location))
  const integration = createMemo(() => integrations()?.find((item) => item.id === "opencode"))
  const method = createMemo(() =>
    integration()?.methods.find((item): item is IntegrationOAuthMethod => item.type === "oauth" && item.id === "device"),
  )
  const code = createMemo(() => attempt()?.instructions.match(OAUTH_CODE)?.[0])
  const goModel = createMemo(() =>
    firstAllowedGoModel(data.location.model.list(location) ?? [], (item) => ({
      providerID: item.providerID,
      modelID: item.id,
      status: item.status,
    })),
  )

  let started = false
  let loadingIntegrations = false
  let syncing = false
  let settled = false
  let closed = false
  let timer: ReturnType<typeof setTimeout> | undefined
  let pendingAttemptID: string | undefined

  const clearTimer = () => {
    if (!timer) return
    clearTimeout(timer)
    timer = undefined
  }

  const valid = () => {
    const current = integration()
    const active = current ? credentialConnections(current)[0] : undefined
    return Boolean(active && !active.status)
  }

  const fail = (message: string, kind: ErrorKind) => {
    clearTimer()
    setAttempt(undefined)
    setError(message)
    setErrorKind(kind)
    setPhase("error")
  }

  const finish = () => {
    if (props.canContinue && !props.canContinue()) {
      clearTimer()
      closed = true
      dialog.clear()
      return true
    }
    const selected = goModel()
    if (!selected) return false
    clearTimer()
    closed = true
    local.model.set({ providerID: selected.providerID, modelID: selected.id }, { recent: true })
    dialog.clear()
    props.onSubscribed()
    return true
  }

  const reauth = () => {
    const oauthMethod = method()
    if (oauthMethod) {
      startOAuth(oauthMethod)
      return
    }
    fail(integration() ? MISSING_METHOD : MISSING_INTEGRATION, "missing")
  }

  const scheduleWaitPoll = () => {
    const interval = props.pollIntervalMs ?? WAIT_POLL_MS
    if (closed || interval <= 0) return
    clearTimer()
    timer = setTimeout(() => {
      if (closed || phase() !== "waiting") return
      trackConnect(
        sync({ announce: false, source: "poll" }).then((ok) => {
          if (ok === null && !closed) reauth()
        }),
      )
    }, interval)
  }

  const sync = async (options: { announce: boolean; source: "initial" | "manual" | "poll" }) => {
    if (syncing) return false
    syncing = true
    clearTimer()
    if (options.source !== "initial") setChecking(true)
    if (options.source === "manual") setCheckError(undefined)
    data.location.usage.invalidate(location)
    data.location.integration.invalidate(location)
    data.location.model.invalidate(location)
    data.location.provider.invalidate(location)
    try {
      // Refresh usage first so the server triggers an opencode provider reload once Go becomes active.
      await data.location.usage.sync(location).catch(() => undefined)
      if (closed || dialog.stack.length === 0) return false
      await Promise.all([
        data.location.integration.sync(location),
        data.location.model.sync(location),
        data.location.provider.sync(location),
      ])
    } catch (cause) {
      if (closed || dialog.stack.length === 0) return false
      if (options.source === "initial") {
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
        return false
      }
      if (options.source === "manual") setCheckError(errorMessage(cause))
      scheduleWaitPoll()
      return false
    } finally {
      syncing = false
      if (!closed) setChecking(false)
    }
    if (closed || dialog.stack.length === 0) return false
    if (!valid()) return null
    if (options.announce) {
      toast.show({ variant: "success", message: `Connected ${integration()?.name ?? "OpenCode Console"}` })
    }
    if (finish()) return true
    if (options.source === "manual") setCheckedOnce(true)
    setAttempt(undefined)
    setPhase("waiting")
    scheduleWaitPoll()
    return true
  }

  const pollOAuth = (current: IntegrationAttempt) => {
    trackConnect(
      (async () => {
        try {
          const result = await client.api.integration.oauth.status({
            integrationID: "opencode",
            attemptID: current.attemptID,
            location: { directory: location.directory },
          })
          if (closed) return
          const status = result.data
          if (status.status === "pending") {
            timer = setTimeout(() => pollOAuth(current), 500)
            return
          }
          settled = true
          pendingAttemptID = undefined
          if (status.status === "complete") {
            const ok = await sync({ announce: true, source: "initial" })
            if (ok === null && !closed) dialog.clear()
            return
          }
          fail(status.status === "failed" ? status.message : "Authorization expired. Retry to get a new code.", "request")
        } catch (cause) {
          if (closed) return
          settled = true
          pendingAttemptID = undefined
          fail(errorMessage(cause), "request")
        }
      })(),
    )
  }

  const startOAuth = (oauthMethod: IntegrationOAuthMethod) => {
    clearTimer()
    settled = false
    pendingAttemptID = undefined
    setAttempt(undefined)
    setError(undefined)
    setErrorKind(undefined)
    setPhase("loading")
    const answer: FormAnswer = {}
    for (const field of oauthMethod.form ?? []) {
      if (field.type !== "external" && field.default !== undefined) {
        answer[field.key] = field.default
      }
    }
    trackConnect(
      (async () => {
        try {
          const base = {
            integrationID: "opencode",
            location: { directory: location.directory },
            methodID: oauthMethod.id,
          }
          const result = await client.api.integration.oauth.connect(
            Object.keys(answer).length > 0 ? { ...base, answer } : base,
          )
          if (closed) {
            void client.api.integration.oauth.cancel({
              integrationID: "opencode",
              attemptID: result.data.attemptID,
              location: { directory: location.directory },
            })
            return
          }
          pendingAttemptID = result.data.attemptID
          setAttempt(result.data)
          setPhase("auth")
          pollOAuth(result.data)
        } catch (cause) {
          if (closed) return
          fail(errorMessage(cause), "request")
        }
      })(),
    )
  }

  const begin = () => {
    if (started || closed) return
    if (integrations() === undefined) {
      if (loadingIntegrations) return
      loadingIntegrations = true
      trackConnect(
        data.location.integration
          .sync(location)
          .catch((cause) => {
            if (closed || integrations() !== undefined) return
            started = true
            fail(errorMessage(cause), "request")
          })
          .finally(() => {
            loadingIntegrations = false
          }),
      )
      return
    }
    started = true
    if (valid()) {
      trackConnect(
        sync({ announce: false, source: "initial" }).then((ok) => {
          if (ok === null && !closed) reauth()
        }),
      )
      return
    }
    reauth()
  }

  createEffect(() => {
    // Recover automatically if the opencode integration loads asynchronously after an initial empty list.
    if (phase() === "error" && errorKind() === "missing" && (valid() || method())) {
      started = false
      setError(undefined)
      setErrorKind(undefined)
      setPhase("loading")
    }
    begin()
  })

  createEffect(() => {
    if (closed || phase() !== "waiting") return
    if (!valid() || !goModel()) return
    finish()
  })

  onCleanup(() => {
    closed = true
    clearTimer()
    if (settled || !pendingAttemptID) return
    void client.api.integration.oauth.cancel({
      integrationID: "opencode",
      attemptID: pendingAttemptID,
      location: { directory: location.directory },
    })
  })

  const copyText = (value: string, message: string) => {
    clipboard
      .write(value)
      .then(() => toast.show({ message, variant: "info" }))
      .catch(toast.error)
  }

  const openAuth = () => {
    const current = attempt()
    if (!current) return
    Open.openUrl(current.url).catch(() =>
      toast.show({
        message: "Could not open the browser. Press u to copy the link and continue manually.",
        variant: "warning",
      }),
    )
  }

  const copyCode = () => {
    const value = code()
    if (!value) return
    copyText(value, "Copied code to clipboard")
  }

  const copyAuthLink = () => {
    const current = attempt()
    if (!current) return
    copyText(current.url, "Copied link to clipboard")
  }

  const openGo = () => openGoUrl(toast)
  const copyGo = () => copyText(GO_URL, "Copied link to clipboard")
  const browseModels = () => dialog.replace(() => <DialogModel />)

  const checkAgain = () => {
    if (closed || syncing) return
    trackConnect(
      sync({ announce: false, source: "manual" }).then((ok) => {
        if (ok === null && !closed) reauth()
      }),
    )
  }

  const retry = () => {
    if (closed) return
    clearTimer()
    settled = false
    pendingAttemptID = undefined
    started = true
    setAttempt(undefined)
    setError(undefined)
    setErrorKind(undefined)
    setPhase("loading")
    data.location.integration.invalidate(location)
    trackConnect(
      (async () => {
        try {
          await data.location.integration.sync(location)
        } catch (cause) {
          if (closed) return
          fail(errorMessage(cause), "request")
          return
        }
        if (closed) return
        started = false
        begin()
      })(),
    )
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    enabled: () => phase() === "auth" && Boolean(attempt()),
    commands: [
      { bind: "return", title: "Open authorization URL", group: "Dialog", run: openAuth },
      { bind: "o", title: "Open authorization URL", group: "Dialog", run: openAuth },
      ...(code() ? [{ bind: "c", title: "Copy authorization code", group: "Dialog", run: copyCode }] : []),
      { bind: "u", title: "Copy authorization URL", group: "Dialog", run: copyAuthLink },
    ],
  }))

  Keymap.createLayer(() => ({
    mode: "modal",
    enabled: () => phase() === "waiting",
    commands: [
      { bind: "return", title: "Check Go subscription", group: "Dialog", run: checkAgain },
      { bind: "r", title: "Check Go subscription", group: "Dialog", run: checkAgain },
      { bind: "o", title: "Open OpenCode Go", group: "Dialog", run: openGo },
      { bind: "u", title: "Copy OpenCode Go URL", group: "Dialog", run: copyGo },
      { bind: "m", title: "Browse models", group: "Dialog", run: browseModels },
    ],
  }))

  Keymap.createLayer(() => ({
    mode: "modal",
    enabled: () => phase() === "error",
    commands: [
      { bind: "return", title: "Retry connecting", group: "Dialog", run: retry },
      { bind: "r", title: "Retry connecting", group: "Dialog", run: retry },
      { bind: "u", title: "Copy OpenCode Go URL", group: "Dialog", run: copyGo },
      { bind: "m", title: "Browse models", group: "Dialog", run: browseModels },
    ],
  }))

  const title = () => {
    if (phase() === "waiting") return "Waiting for OpenCode Go"
    if (phase() === "error") return method()?.label ?? "Connect OpenCode Console"
    return method()?.label ?? "Connect an integration"
  }

  const footerActions = (): DialogFooterActions => {
    if (phase() === "auth" && attempt()) {
      return {
        secondary: [
          ...(code() ? [{ title: "copy code", key: "c", onTrigger: copyCode }] : []),
          { title: "copy link", key: "u", onTrigger: copyAuthLink },
        ],
        primary: [{ title: "open link", key: "enter", onTrigger: openAuth }],
      }
    }
    if (phase() === "waiting") {
      return {
        secondary: [
          { title: "open link", key: "o", onTrigger: openGo },
          { title: "copy link", key: "u", onTrigger: copyGo },
          { title: "browse models", key: "m", onTrigger: browseModels },
        ],
        primary: [{ title: "check again", key: "enter", onTrigger: checkAgain, disabled: checking() }],
      }
    }
    if (phase() === "error") {
      return {
        secondary: [
          { title: "copy link", key: "u", onTrigger: copyGo },
          { title: "browse models", key: "m", onTrigger: browseModels },
        ],
        primary: [{ title: "retry", key: "enter", onTrigger: retry }],
      }
    }
    return {}
  }

  const legacyActions = (): DialogFooterActions => {
    if (phase() === "auth" && attempt()) {
      return {
        secondary: [
          { title: "open", key: "o", onTrigger: openAuth },
          ...(code() ? [{ title: "copy code", key: "c", onTrigger: copyCode }] : []),
          { title: "copy link", key: "u", onTrigger: copyAuthLink },
        ],
      }
    }
    if (phase() === "waiting") {
      return {
        secondary: [
          { title: "check again", key: "enter", onTrigger: checkAgain, disabled: checking() },
          { title: "open", key: "o", onTrigger: openGo },
          { title: "copy", key: "u", onTrigger: copyGo },
          { title: "models", key: "m", onTrigger: browseModels },
        ],
      }
    }
    if (phase() === "error") {
      return {
        secondary: [
          { title: "retry", key: "enter", onTrigger: retry },
          { title: "copy", key: "u", onTrigger: copyGo },
          { title: "models", key: "m", onTrigger: browseModels },
        ],
      }
    }
    return {}
  }

  return (
    <DialogLayout
      header={<DialogHeader title={title()} />}
      footer={{ actions: footerActions() }}
      legacyFooter={<DialogFooter actions={legacyActions()} />}
    >
      <Switch fallback={<text fg={theme.text.muted}>Starting authorization…</text>}>
        <Match when={phase() === "auth" && attempt()}>
          {(current) => (
            <box gap={1}>
              <box>
                <text fg={theme.text.muted} wrapMode="word">
                  Step 1: Subscribe to OpenCode Go at opencode.ai/go.
                </text>
                <text fg={theme.text.base} wrapMode="word">
                  Step 2: Connect your OpenCode account:
                </text>
              </box>
              <Link href={current().url} fg={theme.markdown.link} />
              <Show when={current().instructions}>
                {(instructions) => <text fg={theme.text.muted}>{instructions()}</text>}
              </Show>
              <text fg={theme.text.muted}>Waiting for authorization…</text>
            </box>
          )}
        </Match>
        <Match when={phase() === "waiting"}>
          <box gap={1}>
            <text fg={theme.text.muted} wrapMode="word">
              Finish subscribing to OpenCode Go in your browser, then check again.
            </text>
            <Link href={GO_UPSELL_URL} fg={theme.markdown.link}>
              {GO_URL}
            </Link>
            <Show
              when={checkError()}
              fallback={
                <text fg={theme.text.muted} wrapMode="word">
                  {checking()
                    ? "Checking subscription…"
                    : checkedOnce()
                      ? "No active Go subscription found yet. Checking automatically…"
                      : "Checking automatically…"}
                </text>
              }
            >
              {(message) => (
                <text fg={theme.text.feedback.error.base} wrapMode="word">
                  {message()}
                </text>
              )}
            </Show>
          </box>
        </Match>
        <Match when={phase() === "error"}>
          <box gap={1}>
            <text fg={theme.text.feedback.error.base} wrapMode="word">
              {error()}
            </text>
            <Link href={GO_UPSELL_URL} fg={theme.markdown.link}>
              {GO_URL}
            </Link>
          </box>
        </Match>
      </Switch>
    </DialogLayout>
  )
}