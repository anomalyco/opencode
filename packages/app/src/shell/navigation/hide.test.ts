import { describe, expect, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"
import { ServerConnection } from "@/runtime/server/registry"
import { navigationKey, type HiddenUntilReply, type NavSession, type RowKey } from "./contract"
import { hide, isHiddenUntilReply, pruneReplied, repliedSince, trackHideUntilReply, unhide } from "./hide"

const NOW = 1_800_000_000_000

const minute = 60_000

const LOCAL = ServerConnection.Key.make("local")

const session = (id: string, patch: Partial<NavSession> = {}): NavSession => ({
  key: navigationKey(LOCAL, id),
  id,
  server: LOCAL,
  title: id,
  projectID: "app",
  directory: "/repo/app",
  worktree: undefined,
  parentID: undefined,
  created: NOW - 60 * minute,
  activity: NOW - 10 * minute,
  archived: false,
  status: "idle",
  muted: false,
  ...patch,
})

describe("repliedSince", () => {
  test("an idle session with no newer activity has not replied", () => {
    expect(repliedSince(session("a"), NOW)).toBe(false)
  })

  test("activity after hiding is a reply once the run ends", () => {
    expect(repliedSince(session("a", { activity: NOW + minute }), NOW)).toBe(true)
    expect(repliedSince(session("a", { activity: NOW + minute, status: "failed" }), NOW)).toBe(true)
  })

  test("a run that starts after hiding is not a reply yet", () => {
    expect(repliedSince(session("a", { activity: NOW + minute, status: "working", runSince: NOW + minute }), NOW)).toBe(
      false,
    )
  })

  test("a request after hiding is a reply, one from before is not", () => {
    expect(
      repliedSince(session("a", { status: "question", requestSince: NOW + minute, activity: NOW + minute }), NOW),
    ).toBe(true)
    expect(
      repliedSince(session("a", { status: "working", requestSince: NOW - minute, activity: NOW - minute }), NOW),
    ).toBe(false)
  })
})

describe("isHiddenUntilReply", () => {
  test("needs an entry and no reply since", () => {
    expect(isHiddenUntilReply(session("a"), undefined)).toBe(false)
    expect(isHiddenUntilReply(session("a"), NOW)).toBe(true)
    expect(isHiddenUntilReply(session("a", { activity: NOW + minute }), NOW)).toBe(false)
  })
})

describe("hide and unhide", () => {
  const key = navigationKey(LOCAL, "a")

  test("hide records when, and returns the same object when nothing changes", () => {
    const state = hide({}, key, NOW)

    expect(state).toEqual({ [key]: NOW })
    expect(hide(state, key, NOW)).toBe(state)
    expect(hide(state, key, NOW + minute)).toEqual({ [key]: NOW + minute })
  })

  test("unhide drops the entry, and returns the same object when it is absent", () => {
    const state: HiddenUntilReply = { [key]: NOW, other: NOW }

    expect(unhide(state, key)).toEqual({ other: NOW })
    expect(unhide(state, "missing")).toBe(state)
  })
})

describe("pruneReplied", () => {
  test("drops replied sessions and keeps the rest, including keys with no loaded session", () => {
    const quiet = session("quiet")

    const replied = session("replied", { activity: NOW + minute })

    const state: HiddenUntilReply = { [quiet.key]: NOW, [replied.key]: NOW, [navigationKey(LOCAL, "gone")]: NOW }

    expect(pruneReplied(state, [quiet, replied])).toEqual({ [quiet.key]: NOW, [navigationKey(LOCAL, "gone")]: NOW })
  })

  test("returns the same object when nothing replied", () => {
    const state: HiddenUntilReply = { [session("a").key]: NOW }

    expect(pruneReplied(state, [session("a")])).toBe(state)
  })
})

describe("trackHideUntilReply", () => {
  const setup = (initial: NavSession[], selected?: RowKey) =>
    createRoot((dispose) => {
      const [sessions, setSessions] = createSignal(initial)

      const [stored, setStored] = createSignal<Record<string, number>>({ a: NOW, b: NOW })

      const shown: string[] = []

      const unread: string[] = []

      const pruned = trackHideUntilReply({
        sessions,
        selected: () => selected,
        hiddenAt: (_server, id) => stored()[id],
        showAgain: (_server, id) => {
          shown.push(id)
          setStored((current) => Object.fromEntries(Object.entries(current).filter((entry) => entry[0] !== id)))
        },
        markUnread: (item) => unread.push(item.id),
      })

      return { dispose, pruned, setSessions, shown, unread }
    })

  test("keys stored entries by session and keeps unreplied ones hidden", () => {
    const state = setup([session("a"), session("b"), session("c")])

    expect(state.pruned()).toEqual({ [session("a").key]: NOW, [session("b").key]: NOW })
    expect(state.shown).toEqual([])
    state.dispose()
  })

  test("a reply shows the session again for good and marks it unread", () => {
    const state = setup([session("a"), session("b")])

    state.setSessions([session("a", { activity: NOW + minute }), session("b")])

    expect(state.pruned()).toEqual({ [session("b").key]: NOW })
    expect(state.shown).toEqual(["a"])
    expect(state.unread).toEqual(["a"])

    state.setSessions([session("a", { activity: NOW + 2 * minute }), session("b")])

    expect(state.shown).toEqual(["a"])
    state.dispose()
  })

  test("does not mark the selected session unread", () => {
    const state = setup([session("a", { activity: NOW + minute }), session("b")], session("a").key)

    expect(state.shown).toEqual(["a"])
    expect(state.unread).toEqual([])
    state.dispose()
  })
})
