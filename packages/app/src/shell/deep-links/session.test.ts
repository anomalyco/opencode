import { describe, expect, test } from "bun:test"
import { ServerKey } from "@/runtime/server/persistence"
import { findSession } from "./session"

const first = ServerKey.make("first")

const second = ServerKey.make("second")

/** The sessions the fake servers know; a subagent's session has its root as its parent. */
function session(id: string) {
  if (id === "ses_child") return { id, parentID: "ses_parent" }

  if (id === "ses_parent" || id === "ses_root") return { id }

  return undefined
}

describe("session deep links", () => {
  test("finds the first server that has the session, under its root session", async () => {
    const checked: string[] = []

    const result = await findSession({
      sessionID: "ses_child",
      servers: [first, second],
      cached: () => undefined,
      fetch: (server, id) => {
        checked.push(`${server}:${id}`)

        return Promise.resolve(server === second ? session(id) : undefined)
      },
    })

    expect(checked).toEqual([`${first}:ses_child`, `${second}:ses_child`, `${second}:ses_parent`])
    expect(result).toEqual({ status: "found", server: second, session: session("ses_child"), rootID: "ses_parent" })
  })

  test("reads a known session before asking its server", async () => {
    const fetched: string[] = []

    const result = await findSession({
      sessionID: "ses_root",
      servers: [first],
      cached: (_server, id) => session(id),
      fetch: (_server, id) => {
        fetched.push(id)

        return Promise.resolve(undefined)
      },
    })

    expect(fetched).toEqual([])
    expect(result).toMatchObject({ status: "found", server: first, rootID: "ses_root" })
  })

  test("reports not-found when no server has the session", async () => {
    const result = await findSession({
      sessionID: "ses_missing",
      servers: [first, second],
      cached: () => undefined,
      fetch: () => Promise.resolve(undefined),
    })

    expect(result).toEqual({ status: "not-found" })
  })

  test("a server that fails is passed over", async () => {
    const result = await findSession({
      sessionID: "ses_root",
      servers: [first, second],
      cached: () => undefined,
      fetch: (server, id) => (server === first ? Promise.reject(new Error("offline")) : Promise.resolve(session(id))),
    })

    expect(result).toMatchObject({ status: "found", server: second })
  })

  test("gives up on a server that never answers, and aborts the lookup", async () => {
    const checked: string[] = []
    const signals: AbortSignal[] = []

    const result = await findSession(
      {
        sessionID: "ses_child",
        servers: [first, second],
        cached: () => undefined,
        fetch: (server, _id, signal) => {
          checked.push(`${server}`)
          signals.push(signal)

          return new Promise(() => undefined)
        },
      },
      undefined,
      10,
    )

    expect(result).toEqual({ status: "not-found" })
    expect(signals[0]?.aborted).toBe(true)
    // The timeout ends the lookup, so the servers after the hanging one are never asked.
    expect(checked).toEqual([`${first}`])
  })

  test("an aborted lookup stops without asking again", async () => {
    const controller = new AbortController()
    const checked: string[] = []

    const pending = findSession(
      {
        sessionID: "ses_root",
        servers: [first, second],
        cached: () => undefined,
        fetch: (server) => {
          checked.push(`${server}`)

          return new Promise(() => undefined)
        },
      },
      controller.signal,
    )

    controller.abort()

    expect(await pending).toEqual({ status: "not-found" })
    expect(checked).toEqual([`${first}`])
  })
})
