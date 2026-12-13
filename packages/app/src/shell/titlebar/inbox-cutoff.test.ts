import { describe, expect, test } from "bun:test"
import { inboxArchivedPassesCutoff, inboxPassesCutoff, reconcileInboxServerCutoffs } from "./inbox-cutoff"

describe("reconcileInboxServerCutoffs", () => {
  test("restores the earliest cutoff when a health probe identifies a re-added server", () => {
    const current = { old: 0, alias: 500, next: 1000 }

    const replacements = new Map([
      ["old", "next"],
      ["alias", "next"],
    ])

    const next = reconcileInboxServerCutoffs(current, ["next"], 2000, replacements)

    expect(next?.next).toBe(0)
    expect(reconcileInboxServerCutoffs(next, ["next"], 3000, replacements)).toBeUndefined()
  })

  test("does nothing before any servers are known", () => {
    expect(reconcileInboxServerCutoffs(undefined, [], 1_000)).toBeUndefined()
  })

  test("seeds already-connected servers with 0 on first initialization", () => {
    expect(reconcileInboxServerCutoffs(undefined, ["local", "http://remote-a:4096"], 1_000)).toEqual({
      local: 0,
      "http://remote-a:4096": 0,
    })
  })

  test("returns undefined when all scopes are already recorded", () => {
    const current = { local: 0, "http://remote-a:4096": 500 }

    expect(reconcileInboxServerCutoffs(current, ["local", "http://remote-a:4096"], 1_000)).toBeUndefined()
  })

  test("records now for newly added servers without changing existing cutoffs", () => {
    const current = { local: 0, "http://remote-a:4096": 500 }

    expect(
      reconcileInboxServerCutoffs(current, ["local", "http://remote-a:4096", "http://remote-b:4096"], 2_000),
    ).toEqual({
      local: 0,
      "http://remote-a:4096": 500,
      "http://remote-b:4096": 2_000,
    })
  })

  test("keeps stored cutoffs for servers temporarily absent from the list", () => {
    const current = { local: 0, "plugin:ssh:box": 500 }

    expect(reconcileInboxServerCutoffs(current, ["local"], 2_000)).toBeUndefined()
  })
})

describe("inboxPassesCutoff", () => {
  const session = (time: { created: number; updated: number; idle?: number }) => ({ time })

  test("allows everything when cutoff is undefined or 0", () => {
    expect(inboxPassesCutoff(session({ created: 10, updated: 20 }), 20, undefined)).toBe(true)
    expect(inboxPassesCutoff(session({ created: 10, updated: 20 }), 20, 0)).toBe(true)
  })

  test("hides settled sessions whose activity predates the server cutoff", () => {
    expect(inboxPassesCutoff(session({ created: 100, updated: 500, idle: 500 }), 500, 1_000)).toBe(false)
  })

  test("shows sessions created, updated, or finished at or after the server cutoff", () => {
    expect(inboxPassesCutoff(session({ created: 1_000, updated: 1_000 }), 1_000, 1_000)).toBe(true)
    expect(inboxPassesCutoff(session({ created: 100, updated: 1_200, idle: 500 }), 500, 1_000)).toBe(true)
    expect(inboxPassesCutoff(session({ created: 100, updated: 500, idle: 1_100 }), 1_100, 1_000)).toBe(true)
  })
})

describe("inboxArchivedPassesCutoff", () => {
  const session = (archived?: number) => ({ time: { created: 10, updated: 20, archived } })

  test("allows everything when cutoff is undefined or 0", () => {
    expect(inboxArchivedPassesCutoff(session(50), undefined)).toBe(true)
    expect(inboxArchivedPassesCutoff(session(50), 0)).toBe(true)
  })

  test("filters archived sessions against their archived timestamp", () => {
    expect(inboxArchivedPassesCutoff(session(999), 1_000)).toBe(false)
    expect(inboxArchivedPassesCutoff(session(1_000), 1_000)).toBe(true)
    expect(inboxArchivedPassesCutoff(session(1_500), 1_000)).toBe(true)
  })
})
