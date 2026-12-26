import { expect, test } from "bun:test"
import type { SessionMessageAssistant } from "@opencode/client"
import { sessionMetrics } from "../src/util/session-metrics"

const step: SessionMessageAssistant = {
  id: "msg_local",
  type: "assistant",
  agent: "build",
  model: { providerID: "ollama", id: "qwen3", variant: "fast" },
  content: [{ type: "text", text: "private response" }],
  time: { created: 100, streamed: 300, completed: 500 },
}

test("exports recorded timing and usage without transcript or credentials", () => {
  const metrics = sessionMetrics("ses_local", [
    { id: "msg_user", type: "user", text: "private prompt", time: { created: 50 } },
    {
      ...step,
      credentialID: "private credential",
      metadata: { secret: "private metadata" },
      native: { token: "private token" },
      tokens: { input: 12, output: 3, reasoning: 0, cache: { read: 0, write: 0 } },
      cost: 0,
    },
  ])
  expect(metrics).toEqual({
    version: 1,
    sessionID: "ses_local",
    operations: [
      {
        operationID: "msg_local",
        model: { providerID: "ollama", id: "qwen3", variant: "fast" },
        startedAt: 100,
        completedAt: 500,
        durationMs: 400,
        responseDurationMs: 200,
        status: "completed",
        errorType: null,
        tokens: { input: 12, output: 3, reasoning: 0, cache: { read: 0, write: 0 } },
        storedCostUSD: 0,
        costBasis: "stored-accounting",
      },
    ],
  })
  expect(JSON.stringify(metrics)).not.toContain("private")
})

test("distinguishes missing usage and timing from recorded zeros", () => {
  const metrics = sessionMetrics("ses_local", [
    { ...step, time: { created: 100 } },
    {
      ...step,
      time: { created: 100, streamed: 100, completed: 100 },
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    },
    { ...step, time: { created: 100, streamed: 99, completed: 99 } },
  ])
  expect(metrics.operations[0]).toMatchObject({
    status: "unfinished",
    completedAt: null,
    durationMs: null,
    responseDurationMs: null,
    tokens: null,
    storedCostUSD: null,
    costBasis: null,
  })
  expect(metrics.operations[1]).toMatchObject({
    durationMs: 0,
    responseDurationMs: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  })
  expect(metrics.operations[2]).toMatchObject({ durationMs: null, responseDurationMs: null })
})

test("exports failures and cancellations without sensitive error details", () => {
  const metrics = sessionMetrics("ses_local", [
    { ...step, error: { type: "api", message: "private error", response: { body: "private body" } } },
    { ...step, error: { type: "aborted", message: "private cancellation" } },
  ])
  expect(metrics.operations.map((operation) => [operation.status, operation.errorType])).toEqual([
    ["failed", "api"],
    ["cancelled", "aborted"],
  ])
  expect(JSON.stringify(metrics)).not.toContain("private")
})
