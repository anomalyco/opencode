import { expect, test } from "bun:test"
import { Result, Schema } from "effect"
import { Agent } from "../src/agent.js"
import { Automation } from "../src/automation.js"

test("subagent targets accept an optional model and leave the old shape unchanged", () => {
  const helper = Agent.ID.make("helper")
  const decode = Schema.decodeUnknownSync(Automation.Target)
  const encode = Schema.encodeSync(Automation.Target)
  expect(decode({ subagent: helper, model: "provider/model#low" })).toStrictEqual({
    subagent: helper,
    model: "provider/model#low",
  })
  expect(decode({ subagent: helper, model: "openrouter/openai/gpt-5#high" })).toStrictEqual({
    subagent: helper,
    model: "openrouter/openai/gpt-5#high",
  })
  expect(decode({ subagent: helper })).toStrictEqual({ subagent: helper })
  expect(encode({ subagent: helper, model: undefined })).toStrictEqual({ subagent: helper })

  const rejected = Schema.decodeUnknownResult(Automation.Target)
  for (const model of ["", "model", "provider/", "/model", "provider/model#", "provider/model#x#y", "pro#vider/model"])
    expect(Result.isFailure(rejected({ subagent: helper, model }))).toBe(true)
  expect(Result.isFailure(rejected({ session: "ses_other", model: "provider/model" }))).toBe(true)
})

test("event triggers round-trip producer arguments and omit absent ones", () => {
  const event = { type: "event", server: "ci", event: "build.changed" } as const
  const encode = Schema.encodeSync(Automation.Trigger)
  const decode = Schema.decodeUnknownSync(Automation.Trigger)
  expect(encode({ ...event, args: undefined })).toStrictEqual(event)
  const filtered = { ...event, args: { build: 7 } }
  expect(encode(decode(filtered))).toStrictEqual(filtered)
})

test("code results independently keep JSON state, stop, or hand off one prompt", () => {
  for (const value of [
    null,
    {},
    { state: null },
    { done: true },
    { send: { prompt: "ready" } },
    {
      state: { nested: [1, "two"] },
      done: false,
      send: { prompt: "triage", to: { subagent: Agent.ID.make("reviewer"), model: "provider/model#low" } },
    },
  ])
    expect(Result.getOrThrow(Automation.decodeCodeResult(value))).toEqual(value)
})

test("code results reject unsupported destinations and malformed sends instead of stripping keys", () => {
  for (const send of [
    null,
    [],
    [{ prompt: "one" }, { prompt: "two" }],
    {},
    { prompt: "" },
    { prompt: " \n " },
    { prompt: "x", session: "ses_other" },
    { prompt: "x", delivery: "later" },
    { prompt: "x", to: {} },
    { prompt: "x", to: { session: "ses_other" } },
    { prompt: "x", to: { subagent: "helper", session: "ses_other" } },
    { prompt: "x", to: { subagent: "helper", model: "" } },
    { prompt: "x", to: { subagent: "" } },
    { prompt: "x", to: { newSession: true } },
  ])
    expect(Result.isFailure(Automation.decodeCodeResult({ state: 1, done: true, send }))).toBe(true)
  expect(Result.isFailure(Automation.decodeCodeResult({ done: "yes", send: { prompt: "x" } }))).toBe(true)
  expect(Result.getOrThrow(Automation.decodeCodeResult({ send: { prompt: "queued", delivery: "queue" } }))).toEqual({
    send: { prompt: "queued", delivery: "queue" },
  })
})

test("wait lifecycle options validate onExpire, maxFailures, delivery, and recentRuns", () => {
  const decodeRequest = Schema.decodeUnknownResult(Automation.Request)
  const decodeUpdate = Schema.decodeUnknownResult(Automation.Update)
  const decodeRun = Schema.decodeUnknownSync(Automation.RunRecord)
  const encodeRun = Schema.encodeSync(Automation.RunRecord)

  expect(
    Result.isSuccess(
      decodeRequest({
        name: "watch",
        trigger: { type: "every", every: "30 seconds" },
        action: { type: "prompt", prompt: "ping", delivery: "queue" },
        expires: "in 1 hour",
        onExpire: "notify",
        maxFailures: 5,
      }),
    ),
  ).toBe(true)

  for (const maxFailures of [0, -1, 101, 1.5, "3"]) {
    expect(
      Result.isFailure(
        decodeRequest({
          name: "bad",
          trigger: { type: "every", every: "1 minute" },
          action: { type: "prompt", prompt: "ping" },
          maxFailures,
        }),
      ),
    ).toBe(true)
  }
  expect(
    Result.isFailure(
      decodeRequest({
        name: "bad",
        trigger: { type: "every", every: "1 minute" },
        action: { type: "prompt", prompt: "ping" },
        onExpire: "loud",
      }),
    ),
  ).toBe(true)
  expect(Result.isSuccess(decodeUpdate({ maxFailures: false, onExpire: "silent" }))).toBe(true)

  const run = decodeRun({ at: 1_700_000_000_000, outcome: "fired", durationMs: 42 })
  expect(encodeRun(run)).toStrictEqual({ at: 1_700_000_000_000, outcome: "fired", durationMs: 42 })
})
