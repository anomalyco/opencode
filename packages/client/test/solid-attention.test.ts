import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { OpenCode, type OpenCodeEvent } from "../src/promise"
import { createData, type CreateDataInput } from "../src/solid"

test("an attention snapshot preserves live updates and clears only its location", async () => {
  const location = { directory: "/project", project: { id: "proj_test", directory: "/project" } }
  const other = { directory: "/elsewhere" }
  const permission = (sessionID: string, id: string) => ({ sessionID, id, action: "shell", resources: ["echo test"] })
  const form = (sessionID: string, id: string) => ({ sessionID, id, title: "Choose", fields: [] })
  const sessionID = "ses_child"
  const reply = Promise.withResolvers<void>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input) => {
      const pathname = new URL(input instanceof Request ? input.url : input).pathname
      if (pathname === "/api/permission/request") {
        await reply.promise
        return Response.json({ location, data: [permission(sessionID, "per_replied")] })
      }
      if (pathname === "/api/form") {
        await reply.promise
        return Response.json({ location, data: [form(sessionID, "frm_snapshot")] })
      }
      return new Response(null, { status: 404 })
    },
  })
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const setup = createRoot((dispose) => {
    const data = createData({
      api: () => api,
      directory: location.directory,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    })
    return { data, dispose }
  })
  const emit = (event: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: event.type, details: event }))

  try {
    setup.data.session.remember({
      id: sessionID,
      location,
      projectID: location.project.id,
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      time: { created: 1, updated: 1 },
    })
    emit({ id: "evt_old", created: 1, type: "permission.asked", location, data: permission("ses_old", "per_old") })
    emit({ id: "evt_other", created: 1, type: "permission.asked", location: other, data: permission("ses_other", "per_other") })
    const reading = setup.data.session.syncAttention(location)
    emit({
      id: "evt_replied",
      created: 2,
      type: "permission.replied",
      data: { sessionID, requestID: "per_replied", reply: "once" },
    })
    emit({ id: "evt_live", created: 3, type: "permission.asked", location, data: permission(sessionID, "per_live") })
    reply.resolve()
    await reading
    expect(setup.data.session.permission.list(sessionID)?.map((item) => item.id)).toEqual(["per_live"])
    expect(setup.data.session.permission.list("ses_old")).toEqual([])
    expect(setup.data.session.form.list(sessionID)?.map((item) => item.id)).toEqual(["frm_snapshot"])
    expect(setup.data.session.permission.sessions()).toEqual(["ses_other", sessionID])
  } finally {
    reply.resolve()
    setup.dispose()
  }
})
