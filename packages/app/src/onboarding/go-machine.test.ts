import { describe, expect, test } from "bun:test"
import type { UsageLimitsInfo } from "@opencode/client/promise"
import {
  CHECK_TIMEOUT_MS,
  CHECKOUT_POLL_BLURRED_MS,
  CHECKOUT_POLL_FOCUSED_MS,
  CHECKOUT_SLOW_AFTER_MS,
  CHECKOUT_STALLED_AFTER_MS,
  SIGN_IN_POLL_MS,
  SIGN_IN_TIMEOUT_MS,
  MODEL_SYNC_TIMEOUT_MS,
  USAGE_ERROR_LIMIT,
  createGoMachine,
  goPollDelay,
  selectGoModel,
  transitionGoMachine,
  type GoCatalogModel,
  type GoMachineContext,
  type GoMachineState,
} from "./go-machine"

const context: GoMachineContext = { windowID: "win_1", arm: "on" }

const goWorkspace = { id: "wrk_1", name: "Personal" }

const workspace = {
  id: "wrk_1",
  name: "Personal",
  usageURL: "https://opencode.ai/console/wrk_1/activity/overview",
}

const goAllowance = {
  rolling: { percent: 12, limited: false, resetsAt: 1_000 },
  weekly: { percent: 13, limited: false, resetsAt: 2_000 },
  monthly: { percent: 14, limited: false, resetsAt: 3_000 },
}

function limits(
  input: { workspace?: UsageLimitsInfo["workspace"]; go?: boolean } = {},
): UsageLimitsInfo {
  const info: UsageLimitsInfo = {
    workspace: input.workspace ?? workspace,
    budgets: [],
  }

  return input.go ? { ...info, go: goAllowance } : info
}

const checkoutURL = "https://opencode.ai/console/wrk_1/go?from=desktop&window=win_1&arm=on"

function start(at = 0) {
  return transitionGoMachine(createGoMachine(context), { type: "start", at })
}

function checking(at = 1_000) {
  return transitionGoMachine(start(0).state, { type: "signInComplete", at }).state
}

function atCheckout(at = 2_000) {
  const state = transitionGoMachine(checking(), { type: "usage", at, info: limits() }).state

  if (state.type !== "checkout") throw new Error(`expected checkout, got ${state.type}`)

  return state
}

function atActivating(at = 30_000) {
  const state = transitionGoMachine(atCheckout(), { type: "usage", at, info: limits({ go: true }) }).state

  if (state.type !== "activating") throw new Error(`expected activating, got ${state.type}`)

  return state
}

function model(
  providerID: string,
  id: string,
  input: {
    status?: string
    inputCost?: number
    featuredRank?: number
    unavailable?: readonly ("region" | "training")[]
  } = {},
): GoCatalogModel {
  return {
    id,
    provider: { id: providerID },
    status: input.status ?? "active",
    cost: { input: input.inputCost ?? 10 },
    featuredRank: input.featuredRank,
    unavailable: input.unavailable,
  }
}

const goModel = model("opencode-go", "kimi-k3")

const freeModel = model("opencode", "big-pickle", { inputCost: 0 })

const byokModel = model("anthropic", "claude-sonnet", { inputCost: 3 })

function stateOf(result: ReturnType<typeof transitionGoMachine>) {
  return result.state
}

describe("signing in", () => {
  test("start opens the device flow and begins polling", () => {
    const result = start(1_000)

    expect(stateOf(result)).toMatchObject({ type: "signing-in", startedAt: 1_000, windowID: "win_1" })
    expect(result.effects).toEqual([
      { type: "startSignIn" },
      { type: "pollStatus", delayMs: SIGN_IN_POLL_MS },
    ])
  })

  test("a completed sign-in stops the device poll and reads usage once", () => {
    const result = transitionGoMachine(start(0).state, { type: "signInComplete", at: 1_000 })

    expect(stateOf(result)).toMatchObject({
      type: "checking",
      checkedAt: 1_000,
      signInStartedAt: 0,
      nullRetries: 0,
    })
    expect(result.effects).toEqual([{ type: "stopPolling" }, { type: "readUsage" }])
  })

  test("an expired or failed device sign-in ends in failed, and Try again restarts it", () => {
    for (const event of [{ type: "signInExpired" as const }, { type: "signInError" as const }]) {
      const failed = transitionGoMachine(start(0).state, event)

      expect(stateOf(failed)).toMatchObject({ type: "failed", retryFrom: "sign-in" })
      expect(failed.effects).toEqual([{ type: "stopPolling" }])

      const retried = transitionGoMachine(failed.state, { type: "retry", at: 20_000 })

      expect(stateOf(retried)).toMatchObject({ type: "signing-in", startedAt: 20_000 })
      expect(retried.effects).toEqual([
        { type: "startSignIn" },
        { type: "pollStatus", delayMs: SIGN_IN_POLL_MS },
      ])
    }
  })

  test("a device code that never reports expiry fails after ten minutes", () => {
    const waiting = start(0).state

    const before = transitionGoMachine(waiting, { type: "tick", now: SIGN_IN_TIMEOUT_MS - 1 })
    expect(stateOf(before)).toBe(waiting)

    const failed = transitionGoMachine(waiting, { type: "tick", now: SIGN_IN_TIMEOUT_MS })
    expect(stateOf(failed)).toMatchObject({ type: "failed", retryFrom: "sign-in" })
  })

  test("cancelling the device sign-in returns to intro", () => {
    const result = transitionGoMachine(start(0).state, { type: "cancel" })

    expect(stateOf(result)).toMatchObject({ type: "intro" })
    expect(result.effects).toEqual([{ type: "stopPolling" }])
  })

  test("events for another phase leave the state untouched", () => {
    const intro = createGoMachine(context)

    const result = transitionGoMachine(intro, { type: "signInComplete", at: 0 })

    expect(stateOf(result)).toBe(intro)
    expect(result.effects).toEqual([])
  })
})

describe("checking usage after sign-in", () => {
  test("Go already present activates without opening checkout", () => {
    const result = transitionGoMachine(checking(), { type: "usage", at: 3_000, info: limits({ go: true }) })

    expect(stateOf(result)).toMatchObject({
      type: "activating",
      workspace: goWorkspace,
      usage: limits({ go: true }),
      startedAt: 3_000,
    })
    expect(result.effects).toEqual([{ type: "stopPolling" }, { type: "refresh" }])
  })

  test("no Go opens the workspace's checkout with return window and arm", () => {
    const result = transitionGoMachine(checking(), { type: "usage", at: 3_000, info: limits() })

    expect(stateOf(result)).toMatchObject({
      type: "checkout",
      workspace: goWorkspace,
      startedAt: 3_000,
      focused: true,
      errors: 0,
    })
    expect(result.effects).toEqual([{ type: "openCheckout", url: checkoutURL }])
  })

  test("checkout omits arm and uses Console's origin from core when unset", () => {
    const base = createGoMachine({ windowID: "win_2", consoleURL: "https://console.example" })

    const state = transitionGoMachine(
      transitionGoMachine(transitionGoMachine(base, { type: "start", at: 0 }).state, {
        type: "signInComplete",
        at: 1_000,
      }).state,
      { type: "usage", at: 2_000, info: limits() },
    )

    expect(state.effects).toEqual([
      {
        type: "openCheckout",
        url: "https://console.example/wrk_1/go?from=desktop&window=win_2",
      },
    ])
  })

  test("a signed-out answer returns to signing in and polls again without resetting the deadline", () => {
    const result = transitionGoMachine(checking(), { type: "usage", at: 4_000, info: null })

    expect(stateOf(result)).toMatchObject({ type: "signing-in", startedAt: 0, nullRetries: 1 })
    expect(result.effects).toEqual([{ type: "pollStatus", delayMs: SIGN_IN_POLL_MS }])
  })

  test("a second signed-out answer fails instead of looping", () => {
    const first = transitionGoMachine(checking(), { type: "usage", at: 4_000, info: null })
    const again = transitionGoMachine(first.state, { type: "signInComplete", at: 4_500 }).state

    const failed = transitionGoMachine(again, { type: "usage", at: 5_000, info: null })

    expect(stateOf(failed)).toMatchObject({ type: "failed", retryFrom: "sign-in" })
    expect(failed.effects).toEqual([{ type: "stopPolling" }])
  })

  test("the signed-out retry keeps the original ten-minute sign-in deadline", () => {
    const retry = transitionGoMachine(checking(), { type: "usage", at: 4_000, info: null }).state

    expect(stateOf(transitionGoMachine(retry, { type: "tick", now: SIGN_IN_TIMEOUT_MS - 1 }))).toBe(retry)
    expect(
      stateOf(transitionGoMachine(retry, { type: "tick", now: SIGN_IN_TIMEOUT_MS })),
    ).toMatchObject({ type: "failed", retryFrom: "sign-in" })
  })

  test("a usage error fails the check, and Try again checks again", () => {
    const failed = transitionGoMachine(checking(), { type: "usageError", at: 4_000 })

    expect(stateOf(failed)).toMatchObject({ type: "failed", retryFrom: "check" })

    const retried = transitionGoMachine(failed.state, { type: "retry", at: 5_000 })

    expect(stateOf(retried)).toMatchObject({ type: "checking", checkedAt: 5_000 })
    expect(retried.effects).toEqual([{ type: "readUsage" }])
  })

  test("a usage read that never answers fails after fifteen seconds", () => {
    const state = checking(1_000)

    expect(stateOf(transitionGoMachine(state, { type: "tick", now: 1_000 + CHECK_TIMEOUT_MS - 1 }))).toBe(state)
    expect(
      stateOf(transitionGoMachine(state, { type: "tick", now: 1_000 + CHECK_TIMEOUT_MS })),
    ).toMatchObject({ type: "failed", retryFrom: "check" })
  })
})

describe("waiting for checkout", () => {
  test("Go appearing during checkout stops polling and starts activation", () => {
    const state = atCheckout()

    const result = transitionGoMachine(state, { type: "usage", at: 10_000, info: limits({ go: true }) })

    expect(stateOf(result)).toMatchObject({ type: "activating", startedAt: 10_000 })
    expect(result.effects).toEqual([{ type: "stopPolling" }, { type: "refresh" }])
  })

  test("a signed-out answer during checkout fails instead of polling forever", () => {
    const result = transitionGoMachine(atCheckout(), { type: "usage", at: 10_000, info: null })

    expect(stateOf(result)).toMatchObject({ type: "failed", retryFrom: "check", workspace: goWorkspace })
  })

  test("three consecutive usage errors fail, and one success resets the count", () => {
    const first = transitionGoMachine(atCheckout(), { type: "usageError", at: 3_000 })
    const second = transitionGoMachine(first.state, { type: "usageError", at: 4_000 })

    expect(stateOf(first)).toMatchObject({ type: "checkout", errors: 1 })
    expect(stateOf(second)).toMatchObject({ type: "checkout", errors: 2 })

    const recovered = transitionGoMachine(second.state, { type: "usage", at: 5_000, info: limits() })
    expect(stateOf(recovered)).toMatchObject({ type: "checkout", errors: 0 })

    const one = transitionGoMachine(recovered.state, { type: "usageError", at: 6_000 }).state
    const two = transitionGoMachine(one, { type: "usageError", at: 7_000 }).state
    const failed = transitionGoMachine(two, { type: "usageError", at: 8_000 })

    expect(USAGE_ERROR_LIMIT).toBe(3)
    expect(stateOf(failed)).toMatchObject({ type: "failed", retryFrom: "check", workspace: goWorkspace })
  })

  test("checkout turns slow after three minutes and keeps polling", () => {
    const state = atCheckout(2_000)

    const before = transitionGoMachine(state, {
      type: "tick",
      now: 2_000 + CHECKOUT_SLOW_AFTER_MS - 1,
    })

    expect(stateOf(before)).toBe(state)

    const slow = transitionGoMachine(state, { type: "tick", now: 2_000 + CHECKOUT_SLOW_AFTER_MS })

    expect(stateOf(slow)).toMatchObject({ type: "slow", startedAt: 2_000, focused: true })
    expect(slow.effects).toEqual([])
    expect(goPollDelay(slow.state)).toBe(CHECKOUT_POLL_FOCUSED_MS)
  })

  test("checkout stalls after thirty minutes, including from slow, and stops polling", () => {
    const state = atCheckout(2_000)
    const slow = transitionGoMachine(state, { type: "tick", now: 2_000 + CHECKOUT_SLOW_AFTER_MS }).state

    const stalled = transitionGoMachine(slow, {
      type: "tick",
      now: 2_000 + CHECKOUT_STALLED_AFTER_MS,
    })

    expect(stateOf(stalled)).toMatchObject({ type: "stalled", startedAt: 2_000, errors: 0 })
    expect(stalled.effects).toEqual([{ type: "stopPolling" }])
    expect(goPollDelay(stalled.state)).toBeUndefined()
  })

  test("an absent answer at the stall deadline stalls in the same transition", () => {
    const result = transitionGoMachine(atCheckout(2_000), {
      type: "usage",
      at: 2_000 + CHECKOUT_STALLED_AFTER_MS,
      info: limits(),
    })

    expect(stateOf(result)).toMatchObject({ type: "stalled" })
    expect(result.effects).toEqual([{ type: "stopPolling" }])
  })

  test("Check again resumes a fresh checkout window", () => {
    const stalled = transitionGoMachine(atCheckout(2_000), {
      type: "tick",
      now: 2_000 + CHECKOUT_STALLED_AFTER_MS,
    }).state

    const result = transitionGoMachine(stalled, { type: "checkAgain", at: 4_000_000 })

    expect(stateOf(result)).toMatchObject({ type: "checkout", startedAt: 4_000_000, errors: 0 })
    expect(result.effects).toEqual([{ type: "readUsage" }])
    expect(goPollDelay(result.state)).toBe(CHECKOUT_POLL_FOCUSED_MS)
  })

  test("Reopen checkout opens the same page and keeps the wait", () => {
    const state = atCheckout()

    const result = transitionGoMachine(state, { type: "reopenCheckout" })

    expect(stateOf(result)).toBe(state)
    expect(result.effects).toEqual([{ type: "openCheckout", url: checkoutURL }])

    const stalled = transitionGoMachine(state, { type: "tick", now: 2_000 + CHECKOUT_STALLED_AFTER_MS }).state
    expect(transitionGoMachine(stalled, { type: "reopenCheckout" }).effects).toEqual([
      { type: "openCheckout", url: checkoutURL },
    ])
  })
})

describe("focus and deep links", () => {
  test("focus reports change the cadence and a gained focus checks at once", () => {
    const state = atCheckout()

    const blurred = transitionGoMachine(state, { type: "focus", focused: false, at: 3_000 })
    expect(blurred.effects).toEqual([])
    expect(goPollDelay(blurred.state)).toBe(CHECKOUT_POLL_BLURRED_MS)

    const focused = transitionGoMachine(blurred.state, { type: "focus", focused: true, at: 4_000 })
    expect(focused.effects).toEqual([{ type: "readUsage" }])
    expect(goPollDelay(focused.state)).toBe(CHECKOUT_POLL_FOCUSED_MS)

    const again = transitionGoMachine(focused.state, { type: "focus", focused: true, at: 5_000 })
    expect(stateOf(again)).toBe(focused.state)
    expect(again.effects).toEqual([])
  })

  test("the authorized deep link checks only its own window, while the Go link checks any", () => {
    const state = atCheckout()

    const other = transitionGoMachine(state, {
      type: "deepLink",
      link: { kind: "console/authorized", windowID: "win_other" },
      at: 3_000,
    })

    expect(stateOf(other)).toBe(state)
    expect(other.effects).toEqual([])

    const matching = transitionGoMachine(state, {
      type: "deepLink",
      link: { kind: "console/authorized", windowID: "win_1" },
      at: 4_000,
    })

    expect(matching.effects).toEqual([{ type: "readUsage" }])

    const activated = transitionGoMachine(state, {
      type: "deepLink",
      link: { kind: "go/activated" },
      at: 5_000,
    })

    expect(activated.effects).toEqual([{ type: "readUsage" }])
  })

  test("the Go deep link resumes a stalled wait", () => {
    const stalled = transitionGoMachine(atCheckout(2_000), {
      type: "tick",
      now: 2_000 + CHECKOUT_STALLED_AFTER_MS,
    }).state

    const result = transitionGoMachine(stalled, {
      type: "deepLink",
      link: { kind: "go/activated" },
      at: 5_000_000,
    })

    expect(stateOf(result)).toMatchObject({ type: "checkout", startedAt: 5_000_000, errors: 0 })
    expect(result.effects).toEqual([{ type: "readUsage" }])
  })
})

describe("cancelling checkout", () => {
  test("cancel closes silently and the next focus checks once", () => {
    const state = atCheckout()

    const cancelled = transitionGoMachine(state, { type: "cancel" })
    expect(stateOf(cancelled)).toMatchObject({
      type: "cancelled",
      workspace: goWorkspace,
      checked: false,
    })
    expect(cancelled.effects).toEqual([{ type: "stopPolling" }])

    const blur = transitionGoMachine(cancelled.state, { type: "focus", focused: false, at: 3_000 })
    expect(blur.effects).toEqual([])

    const focus = transitionGoMachine(blur.state, { type: "focus", focused: true, at: 4_000 })
    expect(stateOf(focus)).toMatchObject({ type: "cancelled", checked: true })
    expect(focus.effects).toEqual([{ type: "readUsage" }])

    expect(
      transitionGoMachine(focus.state, { type: "focus", focused: true, at: 5_000 }).effects,
    ).toEqual([])
  })

  test("an answer after cancel keeps the close, and Go found there still activates", () => {
    const cancelled = transitionGoMachine(atCheckout(), { type: "cancel" }).state

    expect(
      transitionGoMachine(cancelled, { type: "usage", at: 3_000, info: limits() }).state,
    ).toBe(cancelled)

    const active = transitionGoMachine(cancelled, {
      type: "usage",
      at: 4_000,
      info: limits({ go: true }),
    })

    expect(stateOf(active)).toMatchObject({ type: "activating", workspace: goWorkspace })
    expect(active.effects).toEqual([{ type: "stopPolling" }, { type: "refresh" }])
  })

  test("the Go deep link checks a cancelled wait too", () => {
    const cancelled = transitionGoMachine(atCheckout(), { type: "cancel" }).state

    const result = transitionGoMachine(cancelled, {
      type: "deepLink",
      link: { kind: "go/activated" },
      at: 3_000,
    })

    expect(stateOf(result)).toMatchObject({ type: "cancelled", checked: true })
    expect(result.effects).toEqual([{ type: "readUsage" }])
  })
})

describe("activation and model selection", () => {
  test("the first non-deprecated Go model in catalog order is selected for an unset selection", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [
        model("opencode-go", "old-go", { status: "deprecated" }),
        model("anthropic", "claude-sonnet"),
        model("opencode-go", "second-go"),
        model("opencode-go", "third-go"),
      ],
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      workspace: goWorkspace,
      model: { providerID: "opencode-go", modelID: "second-go" },
      needsModelChoice: false,
    })
    expect(result.effects).toEqual([
      { type: "selectModel", model: { providerID: "opencode-go", modelID: "second-go" } },
    ])
  })

  test("the first Go model is skipped when only workspaces allowing Global regions can use it", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [
        model("opencode-go", "deepseek-v4-pro"),
        model("opencode-go", "deepseek-v4.1-flash"),
        model("opencode-go", "kimi-k3"),
      ],
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "deepseek-v4.1-flash" },
      needsModelChoice: false,
    })
    expect(result.effects).toEqual([
      { type: "selectModel", model: { providerID: "opencode-go", modelID: "deepseek-v4.1-flash" } },
    ])
  })

  test("a Go selection activation skips is kept, so a workspace that allows Global regions keeps using it", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [model("opencode-go", "deepseek-v4-pro"), model("opencode-go", "deepseek-v4.1-flash")],
      selection: { providerID: "opencode-go", modelID: "deepseek-v4-pro" },
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "deepseek-v4-pro" },
    })
    expect(result.effects).toEqual([])
  })

  test("a catalog whose Go models all need Global regions offers the picker instead of selecting one", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [model("opencode-go", "deepseek-v4-pro"), model("opencode-go", "deepseek-v4-flash")],
    })

    expect(stateOf(result)).toMatchObject({ type: "active", needsModelChoice: true })
    expect(stateOf(result)).not.toHaveProperty("model")
    expect(result.effects).toEqual([])
  })

  test("the featured Go model is selected over a newer free Go model in catalog order", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [
        model("opencode-go", "muse-ember-1.1-free", { inputCost: 0 }),
        model("opencode-go", "glm-5.3", { featuredRank: 2 }),
        model("opencode-go", "kimi-k3", { featuredRank: 1 }),
      ],
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "kimi-k3" },
      needsModelChoice: false,
    })
    expect(result.effects).toEqual([
      { type: "selectModel", model: { providerID: "opencode-go", modelID: "kimi-k3" } },
    ])
  })

  test("a featured Go model the workspace cannot use is skipped for the next rank", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [
        model("opencode-go", "contributor-go", { featuredRank: 1, unavailable: ["training"] }),
        model("opencode-go", "deepseek-v4-pro", { featuredRank: 2, unavailable: ["region"] }),
        model("opencode-go", "glm-5.3", { featuredRank: 3 }),
      ],
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "glm-5.3" },
      needsModelChoice: false,
    })
    expect(result.effects).toEqual([
      { type: "selectModel", model: { providerID: "opencode-go", modelID: "glm-5.3" } },
    ])
  })

  test("a free current selection is replaced", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [freeModel, goModel],
      selection: { providerID: "opencode", modelID: "big-pickle" },
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "kimi-k3" },
    })
    expect(result.effects).toEqual([
      { type: "selectModel", model: { providerID: "opencode-go", modelID: "kimi-k3" } },
    ])
  })

  test("a BYOK or configured selection is never replaced", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [byokModel, goModel],
      selection: { providerID: "anthropic", modelID: "claude-sonnet" },
    })

    expect(stateOf(result)).toMatchObject({ type: "active", needsModelChoice: false })
    expect(stateOf(result)).not.toHaveProperty("model")
    expect(result.effects).toEqual([])
  })

  test("a selected Go model is shown without reselecting it", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [model("opencode-go", "other-go"), goModel],
      selection: { providerID: "opencode-go", modelID: "kimi-k3" },
    })

    expect(stateOf(result)).toMatchObject({
      type: "active",
      model: { providerID: "opencode-go", modelID: "kimi-k3" },
    })
    expect(result.effects).toEqual([])
  })

  test("no Go model in the catalog offers the model picker", () => {
    const result = transitionGoMachine(atActivating(), {
      type: "modelsSynced",
      at: 31_000,
      models: [byokModel, model("opencode-go", "old-go", { status: "deprecated" })],
    })

    expect(stateOf(result)).toMatchObject({ type: "active", needsModelChoice: true })
    expect(result.effects).toEqual([])
  })

  test("the model sync timeout offers the picker without waiting for the catalog", () => {
    const activating = atActivating(30_000)

    expect(
      stateOf(transitionGoMachine(activating, { type: "tick", now: 30_000 + MODEL_SYNC_TIMEOUT_MS - 1 })),
    ).toBe(activating)

    const active = transitionGoMachine(activating, {
      type: "tick",
      now: 30_000 + MODEL_SYNC_TIMEOUT_MS,
    })

    expect(stateOf(active)).toMatchObject({ type: "active", needsModelChoice: true })
  })

  test("a catalog that arrives after the timeout cannot override the active state", () => {
    const activating = atActivating(30_000)

    const active = transitionGoMachine(activating, {
      type: "tick",
      now: 30_000 + MODEL_SYNC_TIMEOUT_MS,
    }).state

    const result = transitionGoMachine(active, {
      type: "modelsSynced",
      at: 40_000,
      models: [goModel],
    })

    expect(stateOf(result)).toBe(active)
    expect(result.effects).toEqual([])
  })

  test("cancelling while activation refreshes closes the dialog", () => {
    const result = transitionGoMachine(atActivating(), { type: "cancel" })

    expect(stateOf(result)).toMatchObject({ type: "cancelled", checked: false, workspace: goWorkspace })
    expect(result.effects).toEqual([{ type: "stopPolling" }])
  })
})

describe("selectGoModel", () => {
  test("requires Go models and picks the first usable one", () => {
    expect(selectGoModel([byokModel], undefined)).toBeUndefined()
    expect(
      selectGoModel(
        [model("opencode-go", "old", { status: "deprecated" }), model("opencode-go", "new")],
        undefined,
      ),
    ).toEqual({ providerID: "opencode-go", modelID: "new" })
  })

  test("never picks a Go model that needs Global regions", () => {
    expect(selectGoModel([model("opencode-go", "deepseek-v4-pro")], undefined)).toBeUndefined()
    expect(
      selectGoModel(
        [model("opencode-go", "deepseek-v4-pro"), model("opencode-go", "kimi-k3")],
        undefined,
      ),
    ).toEqual({ providerID: "opencode-go", modelID: "kimi-k3" })
    expect(
      selectGoModel(
        [freeModel, model("opencode-go", "deepseek-v4-pro"), model("opencode-go", "kimi-k3")],
        { providerID: "opencode", modelID: "big-pickle" },
      ),
    ).toEqual({ providerID: "opencode-go", modelID: "kimi-k3" })
  })

  test("keeps a current selection it cannot prove is free", () => {
    expect(
      selectGoModel([goModel], { providerID: "anthropic", modelID: "claude-sonnet" }),
    ).toBeUndefined()
    expect(
      selectGoModel([goModel], { providerID: "opencode", modelID: "big-pickle" }),
    ).toBeUndefined()
  })

  test("replaces an unset or free selection", () => {
    const models = [freeModel, goModel]

    expect(selectGoModel(models, undefined)).toEqual({ providerID: "opencode-go", modelID: "kimi-k3" })
    expect(
      selectGoModel(models, { providerID: "opencode", modelID: "big-pickle" }),
    ).toEqual({ providerID: "opencode-go", modelID: "kimi-k3" })
  })
})

describe("reserved states", () => {
  test("not-admin is kept for Console's future role but no event reaches it", () => {
    const state: GoMachineState = {
      ...createGoMachine(context),
      type: "not-admin",
      workspace: { id: "wrk_1" },
    }

    expect(transitionGoMachine(state, { type: "tick", now: 1_000 }).state).toBe(state)
    expect(transitionGoMachine(state, { type: "cancel" }).state).toBe(state)
  })
})
