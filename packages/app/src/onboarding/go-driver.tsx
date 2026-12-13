import { useDialog } from "@opencode/ui/context/dialog"
import {
  createEffect,
  createMemo,
  createRoot,
  createSignal,
  getOwner,
  onCleanup,
  runWithOwner,
  untrack,
} from "solid-js"
import { CONSOLE_INTEGRATION } from "@/providers/connect/dialog-machine"
import { createProviderDialogController } from "@/providers/connect/controller"
import type { ModelSelection } from "@/providers/models/selection"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useData } from "@/runtime/server/current"
import { DialogUsage } from "@/usage/dialog"
import { useGoOnboardingArm } from "./arm"
import type { GoOnboardingAction } from "./go-dialog"
import {
  createGoMachine,
  goPollDelay,
  selectGoModel,
  transitionGoMachine,
  type GoMachineEffect,
  type GoMachineEvent,
} from "./go-machine"

type SignIn = {
  status: () => "pending" | "complete" | "failed"
  /** The browser didn't open, so the dialog offers the sign-in link instead. */
  browserFailed: () => boolean
  copied: () => boolean
  openBrowser: () => void
  copyLink: () => void
  dispose: () => void
}

// One focus recheck at a time, however many cancelled dialogs closed before the app regained focus.
let recheck: AbortController | undefined

/** Runs the Go machine's effects for one open dialog: sign-in, checkout, usage polling and activation. */
export function createGoOnboarding(options: { directory?: string; selection?: ModelSelection }) {
  const platform = usePlatform()
  const language = useLanguage()
  const data = useData()
  const dialog = useDialog()
  const owner = getOwner()
  const directory = options.directory
  const location = directory ? { directory } : undefined
  // Checkout tells Console which arm opened it; the machine sends it only when defined.
  const experimentArm = useGoOnboardingArm(() => directory)
  // Usage limits are read at the default Location when the dialog has no directory of its own.
  const usageRef = () => location ?? data.location.default()
  const limits = () => data.location.usage.limits(usageRef())
  const [state, setState] = createSignal(createGoMachine({ windowID: platform.windowID ?? "", arm: experimentArm() }))
  const [synced, setSynced] = createSignal(false)
  const queue: GoMachineEvent[] = []
  let draining = false
  // The machine decides when sign-in and checkout polling stop; these only hold the timers and the sign-in.
  let statusTimer: ReturnType<typeof setTimeout> | undefined
  let pollTimer: ReturnType<typeof setTimeout> | undefined
  const [signIn, setSignIn] = createSignal<SignIn>()

  const catalog = createMemo(() =>
    options.selection
      ? options.selection.list()
      : (data.location.model.list(location) ?? []).map((model) => ({
          id: model.id,
          name: model.name,
          provider: { id: model.providerID },
          status: model.status,
          featuredRank: model.experimental?.featuredRank,
          unavailable: model.experimental?.unavailable,
        })),
  )

  const dispatch = (event: GoMachineEvent) => {
    queue.push(event)

    if (draining) return
    draining = true

    try {
      while (queue.length > 0) {
        const previous = untrack(state)
        const result = transitionGoMachine(previous, queue[0])
        queue.shift()
        setState(result.state)

        result.effects.forEach((effect) => void Promise.try(() => run(effect)).catch(console.error))

        if (result.state !== previous) arm()
      }
    } finally {
      // A transition that throws drops the events queued behind it rather than replaying them on the next dispatch.
      queue.length = 0
      draining = false
    }
  }

  const run = (effect: GoMachineEffect) => {
    if (effect.type === "startSignIn") {
      if (limits()) return dispatch({ type: "signInComplete", at: Date.now() })

      return connect()
    }

    if (effect.type === "pollStatus") {
      clearTimeout(statusTimer)
      statusTimer = setTimeout(checkSignIn, effect.delayMs)

      return
    }

    if (effect.type === "openCheckout") return platform.openExternal(effect.url)

    if (effect.type === "readUsage") return readUsage()

    if (effect.type === "refresh") return void refresh()

    if (effect.type === "selectModel") return options.selection?.set(effect.model, { recent: true })

    if (effect.type === "stopPolling") return stopPolling()
  }

  const stopPolling = () => {
    clearTimeout(statusTimer)
    clearTimeout(pollTimer)
    statusTimer = undefined
    pollTimer = undefined

    // Abandons a sign-in still in the browser; one that completed keeps its credential.
    const current = untrack(signIn)

    if (current?.status() !== "pending") return
    current.dispose()
    setSignIn(undefined)
  }

  // Device sign-in through the provider controller, headless: it picks the OpenCode sign-in method on its own.
  const connect = () => {
    untrack(signIn)?.dispose()

    const next = runWithOwner(owner, () =>
      createRoot((dispose) => {
        const [status, setStatus] = createSignal<"pending" | "complete" | "failed">("pending")

        const controller = createProviderDialogController({
          directory,
          standalone: true,
          selected: () => CONSOLE_INTEGRATION,
          onSelect: () => undefined,
          onConnected: () => setStatus("complete"),
        })

        createEffect(() => {
          const view = controller.view()

          if (view.body.kind === "console-start") controller.input({ type: "method.selected", index: view.body.signIn })

          if (view.connect?.status === "failed") setStatus("failed")
        })

        return {
          status,
          browserFailed: () => !!controller.view().connect?.browserFailed,
          copied: () => {
            const body = controller.view().body

            return body.kind === "console-sign-in" && body.copy === "copied"
          },
          openBrowser: () => controller.input({ type: "browser.open" }),
          copyLink: () => void controller.copyLink(),
          dispose,
        }
      }),
    )

    setSignIn(next)
  }

  const checkSignIn = () => {
    statusTimer = undefined

    if (untrack(state).type !== "signing-in") return

    if (!untrack(signIn)) connect()
    const status = untrack(signIn)?.status()

    if (status === "complete") return dispatch({ type: "signInComplete", at: Date.now() })

    if (status === "failed") return dispatch({ type: "signInError" })
    statusTimer = setTimeout(checkSignIn, 500)
  }

  const readUsage = () => {
    const ref = usageRef()
    data.location.usage.invalidate(ref)
    void data.location.usage
      .sync(ref)
      .then(() => {
        const info = data.location.usage.limits(ref)

        if (info === undefined) return dispatch({ type: "usageError", at: Date.now() })
        dispatch({ type: "usage", at: Date.now(), info })
      })
      .catch(() => dispatch({ type: "usageError", at: Date.now() }))
  }

  // Checkout polls at the machine's pace; it rereads the delay after every change, so focus and the stall apply at once.
  const arm = () => {
    clearTimeout(pollTimer)
    const delay = goPollDelay(untrack(state))
    pollTimer = delay === undefined ? undefined : setTimeout(readUsage, delay)
  }

  const refresh = () => {
    setSynced(false)
    data.location.integration.invalidate(location)
    data.location.provider.invalidate(location)
    data.location.model.invalidate(location)

    return Promise.all([
      data.location.integration.sync(location),
      data.location.provider.sync(location),
      data.location.model.sync(location),
    ])
      .catch(() => undefined)
      .then(() => setSynced(true))
  }

  // The install id can finish loading after the dialog opens; checkout still reports the arm it resolves to.
  createEffect(() => {
    const value = experimentArm()

    if (!value || untrack(state).arm === value) return
    setState((previous) => ({ ...previous, arm: value }))
  })

  // Activation waits for a Go model to reach the catalog; the machine's own timeout covers one that never does.
  createEffect(() => {
    if (state().type !== "activating" || !synced()) return
    const models = catalog()

    if (!models.some((model) => model.provider.id === "opencode-go")) return
    const current = options.selection?.current()
    untrack(() =>
      dispatch({
        type: "modelsSynced",
        at: Date.now(),
        models,
        selection: current && { providerID: current.provider.id, modelID: current.id },
      }),
    )
  })

  createEffect(() => {
    if (state().type === "cancelled") dialog.close()
  })

  const focus = (focused: boolean) => () => dispatch({ type: "focus", focused, at: Date.now() })
  const onFocus = focus(true)
  const onBlur = focus(false)
  window.addEventListener("focus", onFocus)
  window.addEventListener("blur", onBlur)
  // This dialog runs its own checks, so a recheck left by an earlier one is dropped.
  recheck?.abort()
  recheck = undefined

  const ticker = setInterval(() => dispatch({ type: "tick", now: Date.now() }), 1_000)
  void data.location.usage.sync(usageRef()).catch(() => undefined)

  onCleanup(() => {
    dispatch({ type: "cancel" })
    window.removeEventListener("focus", onFocus)
    window.removeEventListener("blur", onBlur)
    clearInterval(ticker)
    clearTimeout(statusTimer)
    clearTimeout(pollTimer)
    untrack(signIn)?.dispose()

    if (untrack(state).type !== "cancelled") return

    recheck?.abort()
    recheck = new AbortController()
    window.addEventListener("focus", () => void activateLate().catch(() => undefined), {
      once: true,
      signal: recheck.signal,
    })
  })

  // A cancelled checkout checks once more on the next app focus, as the machine's cancelled state does, so a payment
  // finished after closing still activates Go: the dialog is gone, so this runs its activation directly.
  const activateLate = async () => {
    const ref = usageRef()
    data.location.usage.invalidate(ref)
    await data.location.usage.sync(ref)

    if (!data.location.usage.limits(ref)?.go) return
    await refresh()

    const selection = options.selection

    if (!selection) return
    const current = selection.current()
    const model = selectGoModel(selection.list(), current && { providerID: current.provider.id, modelID: current.id })

    if (model) selection.set(model, { recent: true })
  }

  const chooseModel = () => {
    const selection = options.selection

    if (!selection) return dialog.close()
    void import("@/providers/models/select-dialog").then((x) =>
      dialog.show(() => <x.DialogSelectModel provider="opencode-go" model={selection} />),
    )
  }

  // The not-admin screen's way out: the OpenCode accounts, where another workspace can be added or picked.
  const switchWorkspace = () =>
    void import("@/providers/connect/dialog").then((x) => {
      const controller = x.useProviderConnectController()
      controller.select(CONSOLE_INTEGRATION)
      void dialog.show(() => (
        <x.DialogConnectProvider
          controller={controller}
          directory={directory}
          selection={options.selection}
          standalone
          accounts
        />
      ))
    })

  return {
    state,
    signedIn: () => {
      const info = limits()

      return info ? (info.workspace.name ?? language.t("usage.workspace.fallback")) : undefined
    },
    model: () => {
      const current = state()
      const selected = current.type === "active" ? current.model : undefined

      return selected && catalog().find((m) => m.provider.id === selected.providerID && m.id === selected.modelID)?.name
    },
    /** Set while a sign-in waits on a browser that didn't open. */
    signInHelp: () => {
      const current = signIn()

      return current?.browserFailed() ? { copied: current.copied() } : undefined
    },
    act: (action: GoOnboardingAction) => {
      if (action === "start") return dispatch({ type: "start", at: Date.now() })

      if (action === "cancel") return dispatch({ type: "cancel" })

      if (action === "reopen") return dispatch({ type: "reopenCheckout" })

      if (action === "checkAgain") return dispatch({ type: "checkAgain", at: Date.now() })

      if (action === "retry") return dispatch({ type: "retry", at: Date.now() })

      if (action === "viewUsage") return void dialog.show(() => <DialogUsage location={usageRef()} />)

      if (action === "chooseModel") return chooseModel()

      if (action === "switchWorkspace") return switchWorkspace()

      if (action === "openSignIn") return untrack(signIn)?.openBrowser()

      if (action === "copySignIn") return untrack(signIn)?.copyLink()
      dialog.close()
    },
  }
}
