import { describe, expect, test } from "bun:test"
import {
  INITIAL_ANNOUNCEMENT_STATE,
  transitionAnnouncement,
  type AnnouncementEffect,
  type AnnouncementEvent,
  type AnnouncementPriority,
  type AnnouncementState,
} from "./announcement-machine"

// The spoken rate limit, from the product requirement that status never floods the reader.
const ANNOUNCEMENT_INTERVAL = 500

const announcement = (id: string, priority: AnnouncementPriority = "activity", group = "session") => ({
  id,
  text: id,
  priority,
  group,
})

const replay = (events: AnnouncementEvent[], state: AnnouncementState = INITIAL_ANNOUNCEMENT_STATE) =>
  events.reduce<{ state: AnnouncementState; effects: AnnouncementEffect[] }>(
    (current, event) => {
      const next = transitionAnnouncement(current.state, event)

      return { state: next.state, effects: [...current.effects, ...next.effects] }
    },
    { state, effects: [] },
  )

describe("chat announcement machine", () => {
  test("publishes immediately, then rate-limits the next announcement", () => {
    const result = replay([
      { type: "announce", announcement: announcement("responding"), now: 100 },
      { type: "announce", announcement: announcement("thinking"), now: 200 },
    ])

    expect(result.effects).toEqual([
      { type: "publish", attempt: 1, announcement: announcement("responding") },
      { type: "timer.start", attempt: 2, delay: ANNOUNCEMENT_INTERVAL - 100 },
    ])
    expect(result.state).toMatchObject({ status: "waiting", attempt: 2, queue: [announcement("thinking")] })
  })

  test("coalesces phases for one session but preserves a queued outcome", () => {
    const result = replay([
      { type: "announce", announcement: announcement("responding"), now: 0 },
      { type: "announce", announcement: announcement("thinking"), now: 100 },
      { type: "announce", announcement: announcement("tool"), now: 200 },
      { type: "announce", announcement: announcement("complete", "outcome"), now: 300 },
    ])

    expect(result.state).toMatchObject({
      status: "waiting",
      queue: [announcement("complete", "outcome")],
    })
  })

  test("prioritizes outcomes and actions across sessions over stale activity", () => {
    const result = replay([
      { type: "announce", announcement: announcement("responding"), now: 0 },
      { type: "announce", announcement: announcement("other progress", "activity", "other"), now: 50 },
      { type: "announce", announcement: announcement("approval", "action", "request"), now: 100 },
      { type: "announce", announcement: announcement("queued phase", "activity", "another"), now: 125 },
      { type: "announce", announcement: announcement("complete", "outcome"), now: 150 },
    ])

    expect(result.state).toMatchObject({
      status: "waiting",
      queue: [announcement("complete", "outcome"), announcement("approval", "action", "request")],
    })
  })

  test("preserves independent queue confirmations when a response completes", () => {
    const queued = announcement("queue-updated", "action", "session")

    const result = replay([
      { type: "announce", announcement: announcement("responding"), now: 0 },
      { type: "announce", announcement: queued, now: 100 },
      { type: "announce", announcement: announcement("complete", "outcome"), now: 200 },
    ])

    expect(result.state).toMatchObject({
      status: "waiting",
      queue: [announcement("complete", "outcome"), queued],
    })
  })

  test("cancels a request that resolves while it is queued", () => {
    const waiting = transitionAnnouncement(
      transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
        type: "announce",
        announcement: announcement("responding"),
        now: 0,
      }).state,
      {
        type: "announce",
        announcement: announcement("approval", "action"),
        now: 100,
      },
    ).state

    const cancelled = transitionAnnouncement(waiting, { type: "cancel", id: "approval" })

    expect(cancelled.state).toMatchObject({ status: "waiting", queue: [] })
    expect(transitionAnnouncement(cancelled.state, { type: "cooldown.elapsed", attempt: 2, now: 500 }).effects).toEqual(
      [],
    )
  })

  test("rejects a stale live-region publication after cancellation", () => {
    const request = announcement("approval", "action")

    const pending = transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
      type: "announce",
      announcement: request,
      now: 0,
    })

    const cancelled = transitionAnnouncement(pending.state, { type: "cancel", id: request.id })
    const stale = transitionAnnouncement(cancelled.state, { type: "publish.elapsed", attempt: 1 })

    expect(cancelled.effects).toEqual([{ type: "publish.cancel", attempt: 1 }])
    expect(stale.state).toBe(cancelled.state)
    expect(stale.effects).toEqual([])
  })

  test("discards stale group outcomes without making their IDs reusable", () => {
    const outcome = announcement("complete", "outcome")

    const waiting = transitionAnnouncement(
      transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
        type: "announce",
        announcement: announcement("responding"),
        now: 0,
      }).state,
      { type: "announce", announcement: outcome, now: 100 },
    ).state

    const discarded = transitionAnnouncement(waiting, {
      type: "discardGroup",
      group: outcome.group,
      priority: outcome.priority,
    })

    expect(discarded.state).toMatchObject({
      status: "waiting",
      queue: [],
      seen: [
        { id: "responding", group: "session" },
        { id: "complete", group: "session" },
      ],
    })
    expect(transitionAnnouncement(discarded.state, { type: "announce", announcement: outcome, now: 200 }).state).toBe(
      discarded.state,
    )
  })

  test("allows a cancelled request to be announced again", () => {
    const request = announcement("approval", "action")

    const first = transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
      type: "announce",
      announcement: request,
      now: 0,
    })

    const cancelled = transitionAnnouncement(first.state, { type: "cancel", id: request.id })

    const retried = transitionAnnouncement(cancelled.state, {
      type: "announce",
      announcement: request,
      now: ANNOUNCEMENT_INTERVAL,
    })

    expect(retried.effects).toEqual([{ type: "publish", attempt: 2, announcement: request }])
  })

  test("drops a queued stop request when its session reaches an outcome", () => {
    const stopping = { ...announcement("stop requested", "action"), cancelOnOutcome: true }

    const waiting = transitionAnnouncement(
      transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
        type: "announce",
        announcement: announcement("responding"),
        now: 0,
      }).state,
      {
        type: "announce",
        announcement: stopping,
        now: 100,
      },
    ).state

    expect(
      transitionAnnouncement(waiting, {
        type: "announce",
        announcement: announcement("stopped", "outcome"),
        now: 200,
      }).state,
    ).toMatchObject({ status: "waiting", queue: [announcement("stopped", "outcome")] })
  })

  test("disposes a pending queue and ignores its timer", () => {
    const waiting = transitionAnnouncement(
      transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
        type: "announce",
        announcement: announcement("responding"),
        now: 0,
      }).state,
      {
        type: "announce",
        announcement: announcement("complete", "outcome"),
        now: 100,
      },
    ).state

    const disposed = transitionAnnouncement(waiting, { type: "dispose" })

    expect(disposed).toEqual({
      state: { status: "disposed" },
      effects: [{ type: "timer.clear" }, { type: "publish.cancel", attempt: 1 }],
    })
    expect(transitionAnnouncement(disposed.state, { type: "cooldown.elapsed", attempt: 1, now: 500 })).toEqual({
      state: disposed.state,
      effects: [],
    })
  })

  test("keeps background groups independent and ignores duplicate event IDs", () => {
    const first = transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
      type: "announce",
      announcement: announcement("first", "outcome", "one"),
      now: 0,
    })

    const queued = transitionAnnouncement(first.state, {
      type: "announce",
      announcement: announcement("second", "outcome", "two"),
      now: 100,
    })

    expect(
      transitionAnnouncement(queued.state, {
        type: "announce",
        announcement: announcement("second", "outcome", "two"),
        now: 200,
      }).state,
    ).toBe(queued.state)
  })

  test("publishes the queued announcement and ignores stale timer events", () => {
    const waiting = transitionAnnouncement(
      transitionAnnouncement(INITIAL_ANNOUNCEMENT_STATE, {
        type: "announce",
        announcement: announcement("responding"),
        now: 0,
      }).state,
      { type: "announce", announcement: announcement("complete", "outcome"), now: 100 },
    ).state

    expect(transitionAnnouncement(waiting, { type: "cooldown.elapsed", attempt: 0, now: 500 }).state).toBe(waiting)
    expect(transitionAnnouncement(waiting, { type: "cooldown.elapsed", attempt: 2, now: 500 })).toEqual({
      state: {
        status: "ready",
        seq: 3,
        lastAt: 500,
        seen: [
          { id: "responding", group: "session", priority: "activity" },
          { id: "complete", group: "session", priority: "outcome" },
        ],
        pending: { attempt: 3, announcement: announcement("complete", "outcome") },
      },
      effects: [{ type: "publish", attempt: 3, announcement: announcement("complete", "outcome") }],
    })
  })
  test("keeps a queued result when later activity arrives for the same session", () => {
    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: announcement("shell finished", "result"), now: 200 },
      { type: "announce", announcement: announcement("responding"), now: 300 },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [{ id: "shell finished" }] })
  })

  test("keeps a waiting request when a result is queued after it", () => {
    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: { ...announcement("waiting", "action"), cancelOnOutcome: true }, now: 200 },
      { type: "announce", announcement: announcement("shell failed", "result"), now: 250 },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [{ id: "waiting" }, { id: "shell failed" }] })
  })

  test("collapses a repeated queued result with the same text", () => {
    const repeated = (id: string) => ({ ...announcement(id, "result"), text: "Shell command finished" })

    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: repeated("one"), now: 200 },
      { type: "announce", announcement: repeated("two"), now: 250 },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [{ id: "one" }] })
  })
  test("cancels one session's queued announcements and lets them be announced again", () => {
    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: announcement("shown request", "action", "shown"), now: 150 },
      { type: "announce", announcement: announcement("other request", "action", "other"), now: 160 },
      { type: "cancelGroup", group: "shown" },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [{ id: "other request" }] })
    expect(
      transitionAnnouncement(result.state, {
        type: "announce",
        announcement: announcement("shown request", "action", "shown"),
        now: 170,
      }).accepted,
    ).toBe(true)
  })

  test("cancels every announcement whose group starts with a prefix", () => {
    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: announcement("one", "action", "server-a\0one"), now: 150 },
      { type: "announce", announcement: announcement("two", "action", "server-a\0two"), now: 160 },
      { type: "announce", announcement: announcement("elsewhere", "action", "server-b\0one"), now: 170 },
      { type: "cancelPrefix", prefix: "server-a\0" },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [{ id: "elsewhere" }] })
  })
  test("keeps the IDs of everything it cancels on blur, so a replayed event is not spoken again", () => {
    const result = replay([
      { type: "announce", announcement: announcement("first"), now: 100 },
      { type: "announce", announcement: announcement("queued", "action"), now: 150 },
      { type: "cancelAll" },
    ])

    expect(result.state).toMatchObject({ status: "waiting", queue: [] })
    expect(
      transitionAnnouncement(result.state, {
        type: "announce",
        announcement: announcement("queued", "action"),
        now: 160,
      }).accepted,
    ).toBe(false)
  })
})
