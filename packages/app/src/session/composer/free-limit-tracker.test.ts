import { expect, test } from "bun:test"
import type { SessionStepEnded, SessionStepFailed, SessionStepStarted } from "@opencode/client/promise"
import { createFreeLimitTracker } from "./free-limit-tracker"

const started = (assistantMessageID: string, providerID: string) =>
  ({ data: { assistantMessageID, model: { providerID } } }) as unknown as SessionStepStarted

const ended = (assistantMessageID: string, finish: SessionStepEnded["data"]["finish"]) =>
  ({ data: { assistantMessageID, finish } }) as unknown as SessionStepEnded

const failed = (assistantMessageID: string) =>
  ({ data: { assistantMessageID } }) as unknown as SessionStepFailed

test("a successful OpenCode step clears the stale free-limit reset time", () => {
  let clears = 0
  const tracker = createFreeLimitTracker(() => clears++)

  tracker.started(started("msg_1", "opencode"))
  tracker.ended(ended("msg_1", "tool-calls"))

  expect(clears).toBe(1)
})

test("a failed or non-OpenCode step does not clear the free-limit reset time", () => {
  let clears = 0
  const tracker = createFreeLimitTracker(() => clears++)

  tracker.started(started("msg_1", "opencode"))
  tracker.failed(failed("msg_1"))
  tracker.ended(ended("msg_1", "stop"))

  tracker.started(started("msg_2", "ollama"))
  tracker.ended(ended("msg_2", "stop"))

  tracker.started(started("msg_3", "opencode"))
  tracker.ended(ended("msg_3", "error"))

  expect(clears).toBe(0)
})
