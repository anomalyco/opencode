import { expect, test } from "bun:test"
import { silence } from "../src/service-probe"
import { defaultEnsureTiming } from "../src/service-timing"

const timing = { ...defaultEnsureTiming, requestTimeout: 100, unresponsiveAfter: 1_000 }
const owner = { id: "owner", version: "test", url: "http://127.0.0.1:1", pid: process.pid }

test("replaces a live owner only after a continuous unresponsive window", () => {
  const unanswered = silence(timing)
  for (let now = 0; now < 1_000; now += 100) {
    expect(unanswered.observe(owner, true, now)).toBe(false)
    expect(unanswered.waiting()).toBe(true)
  }
  expect(unanswered.observe(owner, true, 1_000)).toBe(true)
  expect(unanswered.waiting()).toBe(false)
})

test("an answer or another registration restarts the window", () => {
  const unanswered = silence(timing)
  for (let now = 0; now < 1_000; now += 100) unanswered.observe(owner, true, now)
  expect(unanswered.observe(owner, false, 1_000)).toBe(false)
  expect(unanswered.waiting()).toBe(false)
  for (let now = 1_100; now < 2_000; now += 100) unanswered.observe(owner, true, now)
  expect(unanswered.observe({ ...owner, id: "successor" }, true, 2_000)).toBe(false)
  expect(unanswered.observe({ ...owner, id: "successor" }, true, 2_900)).toBe(false)
})

test("a gap longer than one probe restarts the window because the client was suspended", () => {
  const unanswered = silence(timing)
  for (let now = 0; now < 1_000; now += 100) unanswered.observe(owner, true, now)
  expect(unanswered.observe(owner, true, 60_000)).toBe(false)
  for (let now = 60_100; now < 61_000; now += 100) expect(unanswered.observe(owner, true, now)).toBe(false)
  expect(unanswered.observe(owner, true, 61_000)).toBe(true)
})

test("never waits on or replaces an owner whose process is gone", async () => {
  const exited = Bun.spawn([process.execPath, "-e", ""])
  await exited.exited
  const unanswered = silence(timing)
  for (let now = 0; now <= 2_000; now += 100)
    expect(unanswered.observe({ ...owner, pid: exited.pid }, true, now)).toBe(false)
  expect(unanswered.waiting()).toBe(false)
})
