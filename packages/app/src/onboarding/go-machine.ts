import type { UsageLimitsInfo } from "@opencode/client/promise"
import { goURL } from "@/providers/console-url"
import { isFreeModel } from "@/providers/models/free"
import type { GoArm } from "./arm"

/** The provider controller's device-sign-in poll interval. */
export const SIGN_IN_POLL_MS = 500

/** A device code that never reports its expiry fails after ten minutes. */
export const SIGN_IN_TIMEOUT_MS = 10 * 60_000

/** One usage read after sign-in may take this long before the dialog offers Try again. */
export const CHECK_TIMEOUT_MS = 15_000

/** Checkout checks usage this often while the window is focused, and more slowly while it is blurred. */
export const CHECKOUT_POLL_FOCUSED_MS = 3_000

export const CHECKOUT_POLL_BLURRED_MS = 15_000

/** Checkout shows the slow copy after this long, and stops polling for Check again after the stall. */
export const CHECKOUT_SLOW_AFTER_MS = 3 * 60_000

export const CHECKOUT_STALLED_AFTER_MS = 30 * 60_000

/** Activation waits this long for the synced catalog before it offers the model picker. */
export const MODEL_SYNC_TIMEOUT_MS = 8_000

/** Consecutive usage failures that end the wait. */
export const USAGE_ERROR_LIMIT = 3

/** A signed-out usage answer re-enters signing-in once; a second one ends the attempt instead of looping. */
export const SIGN_IN_NULL_RETRIES = 1

export type GoWorkspace = { readonly id: string; readonly name?: string }

export type GoModelSelection = { readonly providerID: string; readonly modelID: string }

/** The catalog fields the Go selection and free-model rules read. */
export type GoCatalogModel = {
  readonly id: string
  readonly provider: { readonly id: string }
  readonly status?: string
  readonly cost?: { readonly input: number }
}

export type GoMachineContext = {
  /** The window checkout returns to, sent as `window=`. */
  readonly windowID: string
  /** Which rollout arm opened checkout, sent as `arm=` only when the app assigned one. */
  readonly arm?: GoArm
  /** Core's Console origin for the signed-in credential; the public Console when omitted. */
  readonly consoleURL?: string
}

type CheckoutFields = {
  readonly workspace: GoWorkspace
  readonly startedAt: number
  readonly focused: boolean
  readonly errors: number
}

export type GoMachineState = GoMachineContext &
  (
    | { readonly type: "intro" }
    | { readonly type: "signing-in"; readonly startedAt: number; readonly nullRetries: number }
    | {
        readonly type: "checking"
        /** When this usage read began, for the check timeout. */
        readonly checkedAt: number
        /** The sign-in attempt this check followed, so a signed-out retry keeps its ten-minute deadline. */
        readonly signInStartedAt: number
        readonly nullRetries: number
      }
    | ({ readonly type: "checkout" } & CheckoutFields)
    | ({ readonly type: "slow" } & CheckoutFields)
    | ({ readonly type: "stalled" } & CheckoutFields)
    | {
        readonly type: "activating"
        readonly workspace: GoWorkspace
        readonly usage: UsageLimitsInfo
        readonly startedAt: number
      }
    | {
        readonly type: "active"
        readonly workspace: GoWorkspace
        readonly usage: UsageLimitsInfo
        /** The Go model new sessions use, when one is selected or already chosen. */
        readonly model?: GoModelSelection
        /** True when the catalog has no Go model activation can select on its own, so the dialog offers its picker. */
        readonly needsModelChoice: boolean
      }
    /**
     * Reserved. Console does not report the caller's role yet, so no event reaches this state; it is the screen for a
     * workspace member who cannot subscribe it.
     */
    | { readonly type: "not-admin"; readonly workspace: GoWorkspace }
    | {
        readonly type: "failed"
        readonly workspace?: GoWorkspace
        /** Where Try again resumes: the device sign-in, or the usage check after it. */
        readonly retryFrom: "sign-in" | "check"
      }
    | {
        readonly type: "cancelled"
        readonly workspace?: GoWorkspace
        /** The next app focus checks once more; later ones stay silent. */
        readonly checked: boolean
      }
  )

export type GoDeepLink =
  | { readonly kind: "console/authorized"; readonly windowID: string }
  | { readonly kind: "go/activated" }

export type GoMachineEvent =
  | { readonly type: "start"; readonly at: number }
  | { readonly type: "signInComplete"; readonly at: number }
  | { readonly type: "signInExpired" }
  | { readonly type: "signInError" }
  | { readonly type: "usage"; readonly at: number; readonly info: UsageLimitsInfo | null }
  | { readonly type: "usageError"; readonly at: number }
  | { readonly type: "tick"; readonly now: number }
  | { readonly type: "focus"; readonly focused: boolean; readonly at: number }
  | { readonly type: "deepLink"; readonly link: GoDeepLink; readonly at: number }
  | { readonly type: "cancel" }
  | { readonly type: "reopenCheckout" }
  | { readonly type: "checkAgain"; readonly at: number }
  | {
      readonly type: "modelsSynced"
      readonly at: number
      readonly models: readonly GoCatalogModel[]
      readonly selection?: GoModelSelection
    }
  | { readonly type: "retry"; readonly at: number }

export type GoMachineEffect =
  | { readonly type: "startSignIn" }
  | { readonly type: "pollStatus"; readonly delayMs: number }
  | { readonly type: "openCheckout"; readonly url: string }
  | { readonly type: "readUsage" }
  | { readonly type: "refresh" }
  | { readonly type: "selectModel"; readonly model: GoModelSelection }
  | { readonly type: "stopPolling" }

export type GoMachineTransition = {
  readonly state: GoMachineState
  readonly effects: readonly GoMachineEffect[]
}

const NONE: readonly GoMachineEffect[] = Object.freeze([])

const GO_PROVIDER = "opencode-go"

export function createGoMachine(context: GoMachineContext): GoMachineState {
  return { type: "intro", ...context }
}

/**
 * The delay before the next checkout check, or undefined when this state does not poll. The driver owns the timer and
 * rereads this after each event, so focus changes and the stall stop the loop without the machine holding a timer.
 */
export function goPollDelay(state: GoMachineState) {
  if (state.type !== "checkout" && state.type !== "slow") return

  return state.focused ? CHECKOUT_POLL_FOCUSED_MS : CHECKOUT_POLL_BLURRED_MS
}

/**
 * The model activation selects itself: the first non-deprecated Go model in catalog order that a workspace with the
 * default privacy regions can use, but only when the current selection is unset or a free model. A BYOK or configured
 * model is never replaced, and neither is a Go model the workspace already uses.
 */
export function selectGoModel(
  models: readonly GoCatalogModel[],
  current: GoModelSelection | undefined,
): GoModelSelection | undefined {
  if (current) {
    const selected = models.find(
      (model) => model.provider.id === current.providerID && model.id === current.modelID,
    )

    if (!selected || !isFreeModel(selected)) return
  }

  const go = firstGoModel(models)

  return go && { providerID: go.provider.id, modelID: go.id }
}

export function transitionGoMachine(state: GoMachineState, event: GoMachineEvent): GoMachineTransition {
  if (event.type === "start") {
    if (state.type !== "intro") return noop(state)

    return {
      state: { ...contextOf(state), type: "signing-in", startedAt: event.at, nullRetries: 0 },
      effects: [
        { type: "startSignIn" },
        { type: "pollStatus", delayMs: SIGN_IN_POLL_MS },
      ],
    }
  }

  if (event.type === "signInComplete") {
    if (state.type !== "signing-in") return noop(state)

    return {
      state: {
        ...contextOf(state),
        type: "checking",
        checkedAt: event.at,
        signInStartedAt: state.startedAt,
        nullRetries: state.nullRetries,
      },
      effects: [{ type: "stopPolling" }, { type: "readUsage" }],
    }
  }

  if (event.type === "signInExpired" || event.type === "signInError") {
    if (state.type !== "signing-in") return noop(state)

    return failed(state, undefined, "sign-in")
  }

  if (event.type === "usage") return usage(state, event.at, event.info)

  if (event.type === "usageError") return usageError(state, event.at)

  if (event.type === "tick") return tick(state, event.now)

  if (event.type === "focus") {
    if (state.type === "checkout" || state.type === "slow") {
      if (state.focused === event.focused) return noop(state)

      const focused = { ...state, focused: event.focused }

      if (!event.focused) return { state: focused, effects: NONE }

      const checked = checkoutAt(focused, event.at)

      return { state: checked.state, effects: [{ type: "readUsage" }, ...checked.effects] }
    }

    if (state.type === "stalled") {
      if (state.focused === event.focused) return noop(state)

      return { state: { ...state, focused: event.focused }, effects: NONE }
    }

    if (state.type === "cancelled") {
      if (!event.focused || state.checked) return noop(state)

      return { state: { ...state, checked: true }, effects: [{ type: "readUsage" }] }
    }

    return noop(state)
  }

  if (event.type === "deepLink") return deepLink(state, event.link, event.at)

  if (event.type === "cancel") return cancel(state)

  if (event.type === "reopenCheckout") return reopenCheckout(state)

  if (event.type === "checkAgain") {
    if (state.type !== "stalled") return noop(state)

    return {
      state: {
        ...contextOf(state),
        type: "checkout",
        workspace: state.workspace,
        startedAt: event.at,
        focused: state.focused,
        errors: 0,
      },
      effects: [{ type: "readUsage" }],
    }
  }

  if (event.type === "modelsSynced") {
    if (state.type !== "activating") return noop(state)

    const go = firstGoModel(event.models)
    const selected = selectGoModel(event.models, event.selection)

    const model =
      selected ??
      (event.selection?.providerID === GO_PROVIDER ? event.selection : undefined)

    const active = {
      ...contextOf(state),
      type: "active" as const,
      workspace: state.workspace,
      usage: state.usage,
      needsModelChoice: !go,
    }

    return {
      state: model ? { ...active, model } : active,
      effects: selected ? [{ type: "selectModel", model: selected }] : NONE,
    }
  }

  if (event.type === "retry") {
    if (state.type !== "failed") return noop(state)

    if (state.retryFrom === "sign-in")
      return {
        state: { ...contextOf(state), type: "signing-in", startedAt: event.at, nullRetries: 0 },
        effects: [
          { type: "startSignIn" },
          { type: "pollStatus", delayMs: SIGN_IN_POLL_MS },
        ],
      }

    return {
      state: {
        ...contextOf(state),
        type: "checking",
        checkedAt: event.at,
        signInStartedAt: event.at,
        nullRetries: 0,
      },
      effects: [{ type: "readUsage" }],
    }
  }

  return noop(state)
}

function usage(state: GoMachineState, at: number, info: UsageLimitsInfo | null): GoMachineTransition {
  if (state.type === "checking") {
    if (!info) {
      if (state.nullRetries >= SIGN_IN_NULL_RETRIES) return failed(state, undefined, "sign-in")

      return {
        state: {
          ...contextOf(state),
          type: "signing-in",
          startedAt: state.signInStartedAt,
          nullRetries: state.nullRetries + 1,
        },
        effects: [{ type: "pollStatus", delayMs: SIGN_IN_POLL_MS }],
      }
    }

    if (info.go) return activating(state, info, at)

    return checkout(state, info, at)
  }

  if (state.type === "checkout" || state.type === "slow") {
    if (!info) return failed(state, state.workspace, "check")

    if (info.go) return activating(state, info, at)

    return checkoutAt({ ...state, workspace: workspaceOf(info), errors: 0 }, at)
  }

  if (state.type === "stalled") {
    if (info?.go) return activating(state, info, at)

    return noop(state)
  }

  if (state.type === "cancelled") {
    if (info?.go) return activating(state, info, at)

    return noop(state)
  }

  return noop(state)
}

function usageError(state: GoMachineState, at: number): GoMachineTransition {
  if (state.type === "checking") return failed(state, undefined, "check")

  if (state.type !== "checkout" && state.type !== "slow") return noop(state)

  const errors = state.errors + 1

  if (errors >= USAGE_ERROR_LIMIT) return failed(state, state.workspace, "check")

  return checkoutAt({ ...state, errors }, at)
}

function tick(state: GoMachineState, now: number): GoMachineTransition {
  if (state.type === "signing-in") {
    if (now - state.startedAt < SIGN_IN_TIMEOUT_MS) return noop(state)

    return failed(state, undefined, "sign-in")
  }

  if (state.type === "checking") {
    if (now - state.checkedAt < CHECK_TIMEOUT_MS) return noop(state)

    return failed(state, undefined, "check")
  }

  if (state.type === "checkout" || state.type === "slow") return checkoutAt(state, now)

  if (state.type === "activating") {
    if (now - state.startedAt < MODEL_SYNC_TIMEOUT_MS) return noop(state)

    return {
      state: {
        ...contextOf(state),
        type: "active",
        workspace: state.workspace,
        usage: state.usage,
        needsModelChoice: true,
      },
      effects: NONE,
    }
  }

  return noop(state)
}

function deepLink(state: GoMachineState, link: GoDeepLink, at: number): GoMachineTransition {
  const forThisWindow = link.kind === "go/activated" || link.windowID === state.windowID

  if (!forThisWindow) return noop(state)

  if (state.type === "checkout" || state.type === "slow")
    return { state, effects: [{ type: "readUsage" }] }

  if (state.type === "stalled")
    return {
      state: {
        ...contextOf(state),
        type: "checkout",
        workspace: state.workspace,
        startedAt: at,
        focused: state.focused,
        errors: 0,
      },
      effects: [{ type: "readUsage" }],
    }

  if (state.type === "cancelled")
    return { state: { ...state, checked: true }, effects: [{ type: "readUsage" }] }

  return noop(state)
}

function cancel(state: GoMachineState): GoMachineTransition {
  if (state.type === "signing-in")
    return {
      state: { ...contextOf(state), type: "intro" },
      effects: [{ type: "stopPolling" }],
    }

  if (
    state.type === "checking" ||
    state.type === "checkout" ||
    state.type === "slow" ||
    state.type === "stalled" ||
    state.type === "activating"
  ) {
    const cancelled = {
      ...contextOf(state),
      type: "cancelled" as const,
      checked: false,
    }

    return {
      state: "workspace" in state ? { ...cancelled, workspace: state.workspace } : cancelled,
      effects: [{ type: "stopPolling" }],
    }
  }

  return noop(state)
}

function reopenCheckout(state: GoMachineState): GoMachineTransition {
  if (state.type !== "checkout" && state.type !== "slow" && state.type !== "stalled") return noop(state)

  return {
    state,
    effects: [{ type: "openCheckout", url: checkoutURL(state) }],
  }
}

function activating(state: GoMachineState, info: UsageLimitsInfo, at: number): GoMachineTransition {
  return {
    state: {
      ...contextOf(state),
      type: "activating",
      workspace: workspaceOf(info),
      usage: info,
      startedAt: at,
    },
    effects: [{ type: "stopPolling" }, { type: "refresh" }],
  }
}

function checkout(state: GoMachineState, info: UsageLimitsInfo, at: number): GoMachineTransition {
  const workspace = workspaceOf(info)

  return {
    state: {
      ...contextOf(state),
      type: "checkout",
      workspace,
      startedAt: at,
      focused: true,
      errors: 0,
    },
    effects: [
      {
        type: "openCheckout",
        url: goURL({
          workspaceID: workspace.id,
          consoleURL: state.consoleURL,
          windowID: state.windowID,
          arm: state.arm,
        }),
      },
    ],
  }
}

function checkoutAt(state: Extract<GoMachineState, { readonly type: "checkout" | "slow" }>, at: number) {
  if (at - state.startedAt >= CHECKOUT_STALLED_AFTER_MS)
    return {
      state: {
        ...contextOf(state),
        type: "stalled" as const,
        workspace: state.workspace,
        startedAt: state.startedAt,
        focused: state.focused,
        errors: state.errors,
      },
      effects: [{ type: "stopPolling" as const }],
    }

  if (state.type === "checkout" && at - state.startedAt >= CHECKOUT_SLOW_AFTER_MS)
    return {
      state: {
        ...contextOf(state),
        type: "slow" as const,
        workspace: state.workspace,
        startedAt: state.startedAt,
        focused: state.focused,
        errors: state.errors,
      },
      effects: NONE,
    }

  return { state, effects: NONE }
}

function failed(
  state: GoMachineState,
  workspace: GoWorkspace | undefined,
  retryFrom: "sign-in" | "check",
): GoMachineTransition {
  const failed = { ...contextOf(state), type: "failed" as const, retryFrom }

  return {
    state: workspace ? { ...failed, workspace } : failed,
    effects: [{ type: "stopPolling" }],
  }
}

function checkoutURL(state: Extract<GoMachineState, { readonly type: "checkout" | "slow" | "stalled" }>) {
  return goURL({
    workspaceID: state.workspace.id,
    consoleURL: state.consoleURL,
    windowID: state.windowID,
    arm: state.arm,
  })
}

/**
 * Go models Console serves only to workspaces whose privacy settings allow Global regions ("Allow models hosted in
 * China"), which a new workspace has off: inference answers one with `Account.RegionUnavailable`. The client is told
 * neither a workspace's regions nor a model's, so auto-selection leaves these to the model picker instead.
 * This mirrors Console's `globalRegionDefaults` (`anomalyco/opencode-console`,
 * `packages/schema/src/model-compliance.ts`), which a live registry entry can override, so keep it in sync when a Go
 * model starts or stops needing Global regions.
 */
const GLOBAL_REGION_MODELS: ReadonlySet<string> = new Set(["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"])

function firstGoModel(models: readonly GoCatalogModel[]) {
  return models.find(
    (model) =>
      model.provider.id === GO_PROVIDER && model.status !== "deprecated" && !GLOBAL_REGION_MODELS.has(model.id),
  )
}

function workspaceOf(info: UsageLimitsInfo): GoWorkspace {
  return info.workspace.name
    ? { id: info.workspace.id, name: info.workspace.name }
    : { id: info.workspace.id }
}

function contextOf(state: GoMachineState): GoMachineContext {
  return { windowID: state.windowID, arm: state.arm, consoleURL: state.consoleURL }
}

function noop(state: GoMachineState): GoMachineTransition {
  return { state, effects: NONE }
}
