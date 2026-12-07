import { describe, expect, test } from "bun:test"
import type { SessionInfo, SessionListInput } from "@opencode/client/promise"
import { HOME_SESSION_SEARCH_LIMIT, listHomeSessionSearch } from "./queries"

// SAFETY: listHomeSessionSearch only returns the rows the server listed.
const session = {
  id: "ses_0123456789abcdefghijklmnop",
  projectID: "global",
  title: "Auth redirect",
  location: { directory: "/repo" },
  time: { created: 1, updated: 1 },
} as SessionInfo

describe("listHomeSessionSearch", () => {
  test("asks the focused server for active title matches", async () => {
    const calls: { input: SessionListInput; options: { signal?: AbortSignal } }[] = []
    const controller = new AbortController()

    const list = (input: SessionListInput, options: { signal?: AbortSignal }) => {
      calls.push({ input, options })

      return Promise.resolve({ data: [session] })
    }

    await expect(listHomeSessionSearch(list, "auth", controller.signal)).resolves.toEqual([session])
    expect(calls).toEqual([
      {
        input: { parentID: null, search: "auth", archived: false, limit: HOME_SESSION_SEARCH_LIMIT },
        options: { signal: controller.signal },
      },
    ])
  })

  test("does not hide the caller's failure", async () => {
    const cause = new Error("offline")
    const list = () => Promise.reject(cause)

    await expect(listHomeSessionSearch(list, "auth")).rejects.toBe(cause)
  })
})
