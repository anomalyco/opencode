import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import {
  createSessionTitleRegenerateState,
  selectSessionTitleRegenerating,
  SESSION_TITLE_REGENERATE_TIMEOUT_MS,
  transitionSessionTitleRegenerate,
  type SessionTitleRegenerateTarget,
} from "./regenerate-title-machine"

const target = (sessionID: string, server = "http://localhost:4096"): SessionTitleRegenerateTarget => ({
  server: ServerConnection.Key.make(server),
  sessionID,
})

describe("transitionSessionTitleRegenerate", () => {
  test("claims a session synchronously and ignores duplicate triggers while in flight", () => {
    const first = transitionSessionTitleRegenerate(createSessionTitleRegenerateState(), {
      type: "regenerate.requested",
      target: target("ses_a"),
    })

    expect(selectSessionTitleRegenerating(first.state, target("ses_a"))).toBe(true)
    expect(selectSessionTitleRegenerating(first.state, target("ses_b"))).toBe(false)
    expect(first.effects).toEqual([
      {
        type: "regenerate.run",
        attempt: 1,
        target: target("ses_a"),
        timeoutMs: SESSION_TITLE_REGENERATE_TIMEOUT_MS,
      },
    ])

    const duplicate = transitionSessionTitleRegenerate(first.state, {
      type: "regenerate.requested",
      target: target("ses_a"),
    })

    expect(duplicate.state).toBe(first.state)
    expect(duplicate.effects).toEqual([])
  })

  test("isolates distinct sessions and distinct servers and ignores stale results", () => {
    const a = transitionSessionTitleRegenerate(createSessionTitleRegenerateState(), {
      type: "regenerate.requested",
      target: target("ses_a", "http://server-a:4096"),
    })

    const b = transitionSessionTitleRegenerate(a.state, {
      type: "regenerate.requested",
      target: target("ses_a", "http://server-b:4096"),
    })

    expect(selectSessionTitleRegenerating(b.state, target("ses_a", "http://server-a:4096"))).toBe(true)
    expect(selectSessionTitleRegenerating(b.state, target("ses_a", "http://server-b:4096"))).toBe(true)

    const stale = transitionSessionTitleRegenerate(b.state, {
      type: "regenerate.succeeded",
      attempt: 99,
      target: target("ses_a", "http://server-a:4096"),
      previousTitle: "Old",
    })

    expect(stale.state).toBe(b.state)

    const doneA = transitionSessionTitleRegenerate(b.state, {
      type: "regenerate.succeeded",
      attempt: 1,
      target: target("ses_a", "http://server-a:4096"),
      previousTitle: "Old",
    })

    expect(selectSessionTitleRegenerating(doneA.state, target("ses_a", "http://server-a:4096"))).toBe(false)
    expect(selectSessionTitleRegenerating(doneA.state, target("ses_a", "http://server-b:4096"))).toBe(true)
    expect(doneA.effects).toEqual([
      {
        type: "session.refresh",
        target: target("ses_a", "http://server-a:4096"),
        previousTitle: "Old",
        outcome: "succeeded",
      },
    ])
  })

  test("reports failures and aborts plus refreshes timed-out requests", () => {
    const started = transitionSessionTitleRegenerate(createSessionTitleRegenerateState(), {
      type: "regenerate.requested",
      target: target("ses_a"),
    })

    const failed = transitionSessionTitleRegenerate(started.state, {
      type: "regenerate.failed",
      attempt: 1,
      target: target("ses_a"),
      message: "provider error",
    })

    expect(selectSessionTitleRegenerating(failed.state, target("ses_a"))).toBe(false)
    expect(failed.effects).toEqual([{ type: "toast.regenerate-failed", message: "provider error" }])

    const retried = transitionSessionTitleRegenerate(failed.state, {
      type: "regenerate.requested",
      target: target("ses_a"),
    })

    const timedOut = transitionSessionTitleRegenerate(retried.state, {
      type: "regenerate.timed-out",
      attempt: 2,
      target: target("ses_a"),
      previousTitle: "Old",
    })

    expect(selectSessionTitleRegenerating(timedOut.state, target("ses_a"))).toBe(false)
    expect(timedOut.effects).toEqual([
      { type: "regenerate.abort", attempt: 2 },
      { type: "session.refresh", target: target("ses_a"), previousTitle: "Old", outcome: "timed-out" },
    ])
  })

  test("aborts every in-flight regeneration on dispose and ignores later events", () => {
    const a = transitionSessionTitleRegenerate(createSessionTitleRegenerateState(), {
      type: "regenerate.requested",
      target: target("ses_a"),
    })

    const b = transitionSessionTitleRegenerate(a.state, {
      type: "regenerate.requested",
      target: target("ses_b"),
    })

    const disposed = transitionSessionTitleRegenerate(b.state, { type: "disposed" })

    expect(disposed.state.status).toBe("disposed")
    expect(disposed.effects).toEqual([
      { type: "regenerate.abort", attempt: 1 },
      { type: "regenerate.abort", attempt: 2 },
    ])

    const after = transitionSessionTitleRegenerate(disposed.state, {
      type: "regenerate.requested",
      target: target("ses_c"),
    })

    expect(after.state).toBe(disposed.state)
    expect(after.effects).toEqual([])
  })
})
