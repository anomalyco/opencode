import { describe, expect, test } from "bun:test"
import type { SessionInfo, SessionListInput } from "@opencode/client/promise"
import { HOME_SESSION_SEARCH_LIMIT, searchHomeSessions } from "./queries"

const session = (id: string, directory = "/repo") =>
  // SAFETY: searchHomeSessions only returns the rows the server listed.
  ({ id, projectID: "global", title: id, location: { directory }, time: { created: 1, updated: 1 } }) as SessionInfo

function server(respond: (input: SessionListInput) => SessionInfo[] | Error) {
  const calls: SessionListInput[] = []

  const list = (input: SessionListInput) => {
    calls.push(input)
    const result = respond(input)

    return result instanceof Error ? Promise.reject(result) : Promise.resolve({ data: result })
  }

  return { calls, list }
}

describe("searchHomeSessions", () => {
  test("searches the whole server's active top-level titles", async () => {
    const api = server(() => [session("a")])

    expect(await searchHomeSessions(api.list, { search: "auth", directories: undefined, archived: false })).toEqual([
      session("a"),
    ])
    expect(api.calls).toEqual([{ parentID: null, search: "auth", archived: false, limit: HOME_SESSION_SEARCH_LIMIT }])
  })

  test("searches each of the selected project's directories", async () => {
    const api = server((input) => [session(`in ${input.directory}`, input.directory)])

    const found = await searchHomeSessions(api.list, {
      search: "auth",
      directories: ["/repo", "/repo-wt"],
      archived: false,
    })

    expect(found.map((item) => item.id)).toEqual(["in /repo", "in /repo-wt"])
    expect(api.calls.map((input) => input.directory)).toEqual(["/repo", "/repo-wt"])
  })

  test("archived matches are their own page, and a failed page drops only its matches", async () => {
    const api = server((input) => (input.archived ? new Error("archived page failed") : [session("active")]))

    const found = await searchHomeSessions(api.list, { search: "auth", directories: undefined, archived: true })

    expect(found.map((item) => item.id)).toEqual(["active"])
    expect(api.calls.map((input) => input.archived)).toEqual([false, true])
  })

  test("fails when every page fails", async () => {
    const cause = new Error("offline")
    const api = server(() => cause)

    await expect(
      searchHomeSessions(api.list, { search: "auth", directories: ["/a", "/b"], archived: false }),
    ).rejects.toBe(cause)
  })
})
