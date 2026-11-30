import { expect, test } from "bun:test"
import type { JsonValue } from "@opencode/client/promise"
import { decisionSections } from "./decision-sections"

const row = (key: string, updated: number, decisionInbox?: JsonValue) => ({
  key,
  session: { metadata: decisionInbox === undefined ? undefined : { decisionInbox }, time: { updated } },
})

const keys = (rows: { key: string }[]) => rows.map((item) => item.key)

test("orders pending decisions by priority, then recency, and pins the newest digest", () => {
  const result = decisionSections(
    [
      row("low", 30, { kind: "decision", priority: 1 }),
      row("high", 10, { kind: "decision", priority: 5 }),
      row("tie-new", 20, { kind: "decision", priority: 3 }),
      row("tie-old", 5, { kind: "decision", priority: 3 }),
      row("digest-old", 1, { kind: "digest" }),
      row("digest", 2, { kind: "digest", summary: "Sent 3 replies" }),
      row("plain", 40),
    ],
    0,
  )

  expect(result.enabled).toBe(true)
  expect(keys(result.decisions.map((item) => item.row))).toEqual(["high", "tie-new", "tie-old", "low"])
  expect(result.digest?.key).toBe("digest")
  expect(keys(result.rest)).toEqual(["digest-old", "plain"])
})

test("answered and still-snoozed decisions return to the usual sections; a due snooze comes back", () => {
  const result = decisionSections(
    [
      row("answered", 1, { kind: "decision", priority: 9, status: "answered" }),
      row("snoozed", 2, { kind: "decision", priority: 9, status: "snoozed", snoozedUntil: 200 }),
      row("due", 3, { kind: "decision", priority: 9, status: "snoozed", snoozedUntil: 50 }),
    ],
    100,
  )

  expect(keys(result.decisions.map((item) => item.row))).toEqual(["due"])
  expect(keys(result.rest)).toEqual(["answered", "snoozed"])
})

test("hides agent sessions everywhere and stays disabled without inbox items", () => {
  const result = decisionSections(
    [row("overseer", 1, { kind: "agent" }), row("plain", 2), row("malformed", 3, { kind: "decision" })],
    0,
  )

  expect(result.enabled).toBe(false)
  expect(result.decisions).toEqual([])
  expect(result.digest).toBeUndefined()
  expect(keys(result.rest)).toEqual(["plain", "malformed"])
})
