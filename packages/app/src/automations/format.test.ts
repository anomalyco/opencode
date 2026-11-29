import { afterEach, describe, expect, setSystemTime, test } from "bun:test"
import type { AutomationInfo } from "@opencode/client/promise"
import { dict } from "@opencode/ui/i18n/en"
import { resolveTemplate } from "@opencode/ui/context/i18n"
import en from "@/runtime/i18n/en"
import type { useLanguage } from "@/runtime/i18n/language"
import { rowNote, statusLabel } from "./format"

const strings = new Map(Object.entries({ ...dict, ...en }))

const t: ReturnType<typeof useLanguage>["t"] = (key, params) => resolveTemplate(strings.get(key) ?? key, params)

const language = {
  intl: () => "en-US",
  t,
}

const now = Date.UTC(2026, 10, 17, 9, 0)

function automation(overrides: Partial<AutomationInfo> = {}): AutomationInfo {
  return {
    id: "aut_test",
    name: "Smoke test",
    projectID: "proj_test",
    directory: "/projects/test",
    tz: "UTC",
    trigger: { type: "every", every: "15 minutes" },
    action: { type: "shell", command: "bun test" },
    status: "active",
    runCount: 1,
    time: { created: now, updated: now },
    ...overrides,
  }
}

afterEach(() => {
  setSystemTime()
})

describe("automation rowNote", () => {
  const eventTrigger: AutomationInfo["trigger"] = {
    type: "event",
    server: "deployments",
    event: "deployment.finished",
  }

  test.each([
    {
      name: "active timer with failed last outcome",
      overrides: { status: "active" as const, lastOutcome: "failed" as const, nextDueAt: now + 5 * 60_000 },
      expected: { tone: "danger", icon: "warning", text: "Failed" },
    },
    {
      name: "active event watch with failed last outcome",
      overrides: { status: "active" as const, lastOutcome: "failed" as const, trigger: eventTrigger },
      expected: { tone: "danger", icon: "warning", text: "Failed" },
    },
    {
      name: "paused after failure",
      overrides: { status: "paused" as const, lastOutcome: "failed" as const },
      expected: { tone: "danger", icon: "warning", text: "Failed" },
    },
    {
      name: "done one-shot after failure",
      overrides: { status: "done" as const, lastOutcome: "failed" as const },
      expected: { tone: "danger", icon: "warning", text: "Failed" },
    },
    {
      name: "done after expiring",
      overrides: { status: "done" as const, lastOutcome: "expired" as const },
      expected: { tone: "muted", icon: "clock", text: "Ended" },
    },
    {
      name: "done after firing",
      overrides: { status: "done" as const, lastOutcome: "fired" as const },
      expected: undefined,
    },
    {
      name: "paused after firing",
      overrides: { status: "paused" as const, lastOutcome: "fired" as const },
      expected: undefined,
    },
    {
      name: "healthy active event watch",
      overrides: { status: "active" as const, lastOutcome: "fired" as const, trigger: eventTrigger },
      expected: { tone: "live", text: "Live" },
    },
    {
      name: "healthy active timer with nextDueAt",
      overrides: { status: "active" as const, lastOutcome: "fired" as const, nextDueAt: now + 5 * 60_000 },
      expected: { tone: "muted", text: "5m" },
    },
    {
      name: "healthy active timer without nextDueAt",
      overrides: { status: "active" as const, lastOutcome: "fired" as const },
      expected: undefined,
    },
  ])("$name", ({ overrides, expected }) => {
    setSystemTime(now)

    expect(rowNote(automation(overrides), language)).toEqual(expected)
  })
})

describe("automation statusLabel", () => {
  test.each([
    { status: "active" as const, lastOutcome: undefined, expected: "Active" },
    { status: "active" as const, lastOutcome: "fired" as const, expected: "Active" },
    { status: "active" as const, lastOutcome: "failed" as const, expected: "Active, last run failed" },
    { status: "paused" as const, lastOutcome: undefined, expected: "Paused" },
    { status: "paused" as const, lastOutcome: "failed" as const, expected: "Paused after a failure" },
    { status: "done" as const, lastOutcome: "fired" as const, expected: "Completed" },
    { status: "done" as const, lastOutcome: "expired" as const, expected: "Timed out" },
    { status: "done" as const, lastOutcome: "failed" as const, expected: "Failed" },
  ])("formats $status / $lastOutcome as $expected", ({ status, lastOutcome, expected }) => {
    expect(statusLabel(automation({ status, lastOutcome }), t)).toBe(expected)
  })
})
