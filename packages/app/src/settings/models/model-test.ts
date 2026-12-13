import { Predicate } from "effect"
import { createSignal, onCleanup, untrack } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import {
  createModelTestState,
  modelTestBusy,
  modelTestResult,
  modelTestRunning,
  transitionModelTest,
  type ModelTestEvent,
  type ModelTestKey,
  type ModelTestResult,
} from "./model-test-machine"

/** Long enough for a slow provider, short enough that a hung request cannot block the queue forever. */
const TEST_TIMEOUT_MS = 30_000

/**
 * `generate.text` runs in the server's base configuration Location, whose plugin catalog loads after the first request
 * reaches it. A cold server answers `ModelNotFoundError` for a model the settings page already lists, so the driver
 * keeps asking until the catalog settles, as clients do for other plugin-provided entries.
 */
const CATALOG_RETRY_MS = 400

/** Stop re-asking this long before the attempt's own timeout, so the timeout stays the outer bound. */
const CATALOG_WAIT_MS = 20_000

const MAX_ERROR_LENGTH = 160

/**
 * Real, minimal provider requests for the model-test buttons. Models are tested one at a time, so a provider-wide run
 * does not send every request at once and the rows report in the order they were asked for.
 */
export function useModelTests() {
  const sdk = useServerSDK()
  const language = useLanguage()
  const [state, setState] = createSignal(createModelTestState())
  let current: { attempt: number; controller: AbortController; timer: ReturnType<typeof setTimeout> } | undefined

  const dispatch = (event: ModelTestEvent) => {
    const previous = untrack(state)
    const next = transitionModelTest(previous, event)
    if (next !== previous) setState(next)
  }

  const stopCurrent = () => {
    if (!current) return
    clearTimeout(current.timer)
    current.controller.abort()
    current = undefined
  }

  const settle = (attempt: number, result: ModelTestResult) => {
    stopCurrent()
    dispatch({ type: "test.settled", attempt, result })
    pump()
  }

  const pump = () => {
    const idle = untrack(state)
    if (idle.active || idle.queue.length === 0) return
    dispatch({ type: "test.started" })
    const active = untrack(state).active
    if (!active) return
    const attempt = active.attempt
    const controller = new AbortController()
    const timer = setTimeout(
      () => controller.abort(new DOMException("The model test timed out", "TimeoutError")),
      TEST_TIMEOUT_MS,
    )
    current = { attempt, controller, timer }
    void testModel(sdk, active.key, controller.signal).then(
      () => settle(attempt, { type: "passed" }),
      (cause: unknown) => settle(attempt, { type: "failed", message: describeTestError(cause, language) }),
    )
  }

  onCleanup(() => {
    stopCurrent()
    dispatch({ type: "disposed" })
  })

  return {
    state,
    result: (key: ModelTestKey) => modelTestResult(state(), key),
    running: (key: ModelTestKey) => modelTestRunning(state(), key),
    busy: () => modelTestBusy(state()),
    run: (keys: readonly ModelTestKey[]) => {
      dispatch({ type: "tests.requested", keys })
      pump()
    },
  }
}

function describeTestError(cause: unknown, language: ReturnType<typeof useLanguage>) {
  if (cause instanceof DOMException && (cause.name === "TimeoutError" || cause.name === "AbortError"))
    return language.t("settings.models.test.timeout")

  const text = formatServerError(cause, language.t)
  const line = text
    .split("\n")
    .map((value) => value.trim())
    .find(Boolean)
  if (!line) return language.t("settings.models.test.failed")
  return line.length > MAX_ERROR_LENGTH ? `${line.slice(0, MAX_ERROR_LENGTH - 1)}…` : line
}

type ServerSDK = ReturnType<typeof useServerSDK>

async function testModel(sdk: ServerSDK, key: ModelTestKey, signal: AbortSignal) {
  const until = Date.now() + CATALOG_WAIT_MS
  for (;;) {
    try {
      await sdk.api.experimental.generate.text(
        { prompt: "ping", model: { providerID: key.providerID, id: key.modelID }, maxTokens: 1 },
        { signal },
      )
      return
    } catch (cause) {
      if (!isModelNotFound(cause) || Date.now() + CATALOG_RETRY_MS >= until) throw cause
      await wait(CATALOG_RETRY_MS, signal)
    }
  }
}

function isModelNotFound(cause: unknown) {
  return Predicate.isObjectOrArray(cause) && Predicate.hasProperty(cause, "_tag") && cause._tag === "ModelNotFoundError"
}

function wait(ms: number, signal: AbortSignal) {
  return new Promise<void>((resolve, reject) => {
    if (signal.aborted) return reject(signal.reason)
    const abort = () => {
      clearTimeout(timer)
      reject(signal.reason)
    }
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", abort)
      resolve()
    }, ms)
    signal.addEventListener("abort", abort, { once: true })
  })
}
