import { expect, test } from "bun:test"
import { Result, Schema } from "effect"
import { Agent } from "../src/agent.js"
import { Automation } from "../src/automation.js"
import { AutomationLegacy } from "../src/automation-legacy.js"

test("subagent targets accept an optional model and leave the old shape unchanged", () => {
  const helper = Agent.ID.make("helper")
  const decode = Schema.decodeUnknownSync(AutomationLegacy.Target)
  const encode = Schema.encodeSync(AutomationLegacy.Target)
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

  const rejected = Schema.decodeUnknownResult(AutomationLegacy.Target)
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
    { prompt: "x", to: {} },
    { prompt: "x", to: { session: "ses_other" } },
    { prompt: "x", to: { subagent: "helper", session: "ses_other" } },
    { prompt: "x", to: { subagent: "helper", model: "" } },
    { prompt: "x", to: { subagent: "" } },
    { prompt: "x", to: { newSession: true } },
  ])
    expect(Result.isFailure(Automation.decodeCodeResult({ state: 1, done: true, send }))).toBe(true)
  expect(Result.isFailure(Automation.decodeCodeResult({ done: "yes", send: { prompt: "x" } }))).toBe(true)
})

test("stable schemas encode tagged unions, integer instants, and null-vs-omitted updates", () => {
  const helper = Agent.ID.make("helper")
  const decodeTarget = Schema.decodeUnknownSync(Automation.Target)
  const encodeTarget = Schema.encodeSync(Automation.Target)
  expect(encodeTarget(decodeTarget({ type: "session", sessionID: "ses_1" }))).toStrictEqual({
    type: "session",
    sessionID: "ses_1",
  })
  expect(
    encodeTarget(decodeTarget({ type: "subagent", agent: helper, model: { providerID: "p", id: "m", variant: "low" } })),
  ).toStrictEqual({
    type: "subagent",
    agent: helper,
    model: { providerID: "p", id: "m", variant: "low" },
  })
  expect(encodeTarget({ type: "subagent", agent: helper, model: undefined })).toStrictEqual({
    type: "subagent",
    agent: helper,
  })

  // Fractional instants are rejected on the wire; cron requires tz.
  const decodeTrigger = Schema.decodeUnknownResult(Automation.TimerTrigger)
  expect(Result.isFailure(decodeTrigger({ type: "at", at: 1000.5 }))).toBe(true)
  expect(Result.isFailure(decodeTrigger({ type: "cron", cron: "0 9 * * *" }))).toBe(true)
  expect(Result.isSuccess(decodeTrigger({ type: "cron", cron: "0 9 * * *", tz: "UTC" }))).toBe(true)
  expect(Result.isFailure(decodeTrigger({ type: "event", server: "ci", event: "x" }))).toBe(true)

  // Update distinguishes omitted (undefined) from explicit null.
  const encodeUpdate = Schema.encodeSync(Automation.Update)
  const decodeUpdate = Schema.decodeUnknownSync(Automation.Update)
  expect(
    encodeUpdate({ expires: undefined, action: { type: "code", state: null, args: undefined, timeout: null } }),
  ).toStrictEqual({ action: { type: "code", state: null, timeout: null } })
  expect(decodeUpdate({ expires: null, action: { type: "code", state: null } })).toStrictEqual({
    expires: null,
    action: { type: "code", state: null },
  })
})
