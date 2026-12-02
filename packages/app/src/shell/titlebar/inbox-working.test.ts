import { expect, test } from "bun:test"
import { compareWorking, runningScriptRoots, workingSince } from "./inbox-working"

test("uses the current run's start", () => {
  expect(workingSince({ time: { busy: 20 } })).toBe(20)
  expect(workingSince({ time: { busy: 20, idle: 10 } })).toBe(20)
})

test("has no start while only an earlier run's start is known", () => {
  expect(workingSince({ time: { busy: 10, idle: 20 } })).toBeUndefined()
  expect(workingSince({ time: { idle: 20 } })).toBeUndefined()
  expect(workingSince({ time: {} })).toBeUndefined()
})

test("orders by run start, then puts runs with no known start last", () => {
  const entry = (key: string, time: { busy?: number; idle?: number }, since?: number) => ({
    key,
    session: { time },
    since,
  })

  const sorted = [
    entry("d", {}),
    entry("b", { busy: 30 }),
    entry("c", { busy: 5, idle: 10 }),
    entry("e", { busy: 5, idle: 10 }, 25),
    entry("a", { busy: 20, idle: 10 }),
  ].toSorted(compareWorking)

  expect(sorted.map((item) => item.key)).toEqual(["a", "e", "b", "c", "d"])
})

test("maps running codemode scripts to their root session's earliest start time", () => {
  const roots: Record<string, string> = { child: "root-a", grandchild: "root-a" }
  const resolve = (id: string) => roots[id] ?? id

  const result = runningScriptRoots(
    [
      { kind: "codemode", status: "running", sessionID: "root-a", time: { started: 300 } },
      { kind: "codemode", status: "running", sessionID: "child", time: { started: 100 } },
      { kind: "codemode", status: "running", sessionID: "grandchild", time: { started: 200 } },
      { kind: "codemode", status: "completed", sessionID: "root-b", time: { started: 50 } },
      { kind: "codemode", status: "cancelled", sessionID: "root-c", time: { started: 50 } },
      { kind: "shell", status: "running", sessionID: "root-d", time: { started: 50 } },
      { kind: "subagent", status: "running", sessionID: "root-e", time: { started: 50 } },
    ],
    resolve,
  )

  expect([...result.entries()]).toEqual([["root-a", 100]])
})
