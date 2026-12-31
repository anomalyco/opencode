import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type FormInfo, type OpenCodeEvent, type SessionInfo } from "../src/promise"

test("evicts a whole family while preserving metadata and attention", async () => {
  const setup = fixture()
  try {
    for (const id of ["ses_parent", "ses_child", "ses_grandchild", "ses_other"]) {
      await setup.data.session.message.sync(id)
      await setup.data.session.pending.sync(id)
    }
    setup.data.session.setStatus("ses_child", "running")
    setup.emit({
      id: "evt_permission",
      created: 1,
      type: "permission.asked",
      data: { id: "per_test", sessionID: "ses_child", action: "bash", resources: ["bun test"] },
    })

    setup.data.session.evict("ses_parent")

    for (const id of ["ses_parent", "ses_child", "ses_grandchild"]) {
      expect(setup.data.session.message.list(id)).toEqual([])
      expect(setup.data.session.message.get(id, "msg_page")).toBeUndefined()
      expect(setup.data.session.message.more(id)).toBe(false)
      expect(setup.data.session.message.loading(id)).toBe(false)
      expect(setup.data.session.pending.list(id)).toEqual([])
      expect(setup.data.session.input.list(id)).toEqual([])
      expect(setup.data.session.get(id)?.id).toBe(id)
    }
    expect(setup.data.session.family("ses_parent")).toEqual(["ses_parent", "ses_child", "ses_grandchild"])
    expect(setup.data.session.status("ses_child")).toBe("running")
    expect(setup.data.session.permission.list("ses_child")?.[0]?.id).toBe("per_test")
    expect(setup.data.session.message.list("ses_other")).toHaveLength(2)

    setup.emit({
      id: "evt_agent",
      created: 1,
      type: "session.agent.selected",
      durable: { aggregateID: "ses_parent", seq: 1, version: 1 },
      data: { sessionID: "ses_parent", agent: "build" },
    })
    expect(setup.data.session.message.list("ses_parent")).toMatchObject([{ type: "agent-switched" }])
    await setup.data.session.message.sync("ses_parent")
    expect(setup.data.session.message.list("ses_parent").map((item) => item.id)).toEqual(["msg_page"])
    await setup.data.session.message.sync("ses_grandchild")
    await setup.data.session.pending.sync("ses_grandchild")
    expect(setup.data.session.message.list("ses_grandchild")).toHaveLength(2)
    expect(setup.data.session.message.list("ses_child")).toEqual([])
  } finally {
    setup.dispose()
  }
})

test("storing the agent a session already ran as updates it without a notice", () => {
  const setup = fixture()
  try {
    setup.emit({
      id: "evt_agent",
      created: 1,
      type: "session.agent.selected",
      durable: { aggregateID: "ses_parent", seq: 1, version: 1 },
      data: { sessionID: "ses_parent", agent: "plan", previous: "plan" },
    })
    expect(setup.data.session.get("ses_parent")?.agent).toBe("plan")
    expect(setup.data.session.message.list("ses_parent")).toEqual([])
  } finally {
    setup.dispose()
  }
})

test("switching from the agent a session ran as without a stored one names it in the live notice", () => {
  const setup = fixture()
  try {
    expect(setup.data.session.get("ses_parent")?.agent).toBeUndefined()
    setup.emit({
      id: "evt_agent",
      created: 1,
      type: "session.agent.selected",
      durable: { aggregateID: "ses_parent", seq: 1, version: 1 },
      data: { sessionID: "ses_parent", agent: "plan", previous: "build" },
    })
    expect(setup.data.session.message.list("ses_parent")).toMatchObject([
      { type: "agent-switched", agent: "plan", previous: "build" },
    ])
  } finally {
    setup.dispose()
  }
})

test("evicting a session retires both the active transcript read and its queued replacement", async () => {
  const requested = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  let requests = 0
  const setup = fixture(async () => {
    if (++requests !== 1) return
    requested.resolve()
    await release.promise
  })
  try {
    const initial = setup.data.session.message.sync("ses_child")
    await requested.promise
    setup.data.session.message.invalidate("ses_child")
    const queued = setup.data.session.message.sync("ses_child")
    setup.data.session.evict("ses_parent")
    release.resolve()
    await Promise.all([initial, queued])
    expect(requests).toBe(1)
    expect(setup.data.session.message.list("ses_child")).toEqual([])
    await setup.data.session.message.sync("ses_child")
    expect(requests).toBe(2)
    expect(setup.data.session.message.list("ses_child")).toHaveLength(1)
  } finally {
    release.resolve()
    setup.dispose()
  }
})

test("a deleted session's active and queued reads cannot clear a new read", async () => {
  const first = Promise.withResolvers<void>()
  const second = Promise.withResolvers<void>()
  const started = Promise.withResolvers<void>()
  const restarted = Promise.withResolvers<void>()
  let requests = 0
  const setup = fixture(async () => {
    if (++requests === 1) {
      started.resolve()
      return first.promise
    }
    restarted.resolve()
    return second.promise
  })
  const id = "ses_child"
  const message = setup.data.session.message
  try {
    const active = message.sync(id)
    await started.promise
    message.invalidate(id)
    const queued = message.sync(id)
    setup.emit({
      id: "evt_delete",
      created: 1,
      type: "session.deleted",
      durable: { aggregateID: id, seq: 1, version: 2 },
      data: { sessionID: id },
    })
    setup.data.session.remember(info(id))
    const replacement = message.sync(id)
    await restarted.promise
    first.resolve()
    await Promise.all([active, queued])
    expect(message.list(id)).toEqual([])
    second.resolve()
    await replacement
    expect(requests).toBe(2)
    expect(message.list(id).map((item) => item.id)).toEqual(["msg_page"])
  } finally {
    first.resolve()
    second.resolve()
    setup.dispose()
  }
})

test.each(["echo", "reject"] as const)("eviction preserves optimistic submissions until %s", async (mode) => {
  const release = Promise.withResolvers<void>()
  const setup = fixture(async (url) => {
    if (!url.pathname.endsWith("/prompt")) return undefined
    await release.promise
    return mode === "reject"
      ? Response.json({ message: "rejected" }, { status: 400 })
      : Response.json({ id: "msg_local" })
  })
  try {
    const request = setup.data.session.prompt({ sessionID: "ses_child", id: "msg_local", text: "local" })
    const settled = Promise.allSettled([request])
    setup.data.session.evict("ses_parent")
    expect(setup.data.session.message.list("ses_child")).toMatchObject([{ id: "msg_local", text: "local" }])
    if (mode === "echo") setup.emit(enqueued("ses_child", "msg_local"))
    release.resolve()
    await settled
    expect(setup.data.session.message.list("ses_child")).toHaveLength(mode === "echo" ? 1 : 0)
    expect(setup.data.session.pending.list("ses_child")).toHaveLength(mode === "echo" ? 1 : 0)
  } finally {
    release.resolve()
    setup.dispose()
  }
})

test.each(["evict", "delete"])("a late page cannot publish or clear its replacement after %s", async (action) => {
  const requested = Promise.withResolvers<void>()
  const first = Promise.withResolvers<Response>()
  const second = Promise.withResolvers<Response>()
  let pages = 0
  const setup = fixture(async (url) => {
    if (!url.searchParams.has("cursor")) return
    requested.resolve()
    return ++pages === 1 ? first.promise : second.promise
  })
  const session = setup.data.session
  const id = "ses_child"
  try {
    await session.message.sync(id)
    let published = false
    const stale = session.message.loadMore(id, { beforePublish: () => (published = true) })
    await requested.promise
    if (action === "evict") session.evict(id)
    else
      setup.emit({
        id: "evt_delete",
        created: 1,
        type: "session.deleted",
        durable: { aggregateID: id, seq: 1, version: 2 },
        data: { sessionID: id },
      })
    expect(session.message.list(id)).toEqual([])
    expect(session.missing(id)).toBe(action === "delete")
    session.remember(info(id))
    await session.message.sync(id)
    const replacement = session.message.loadMore(id)
    const page = (id: string) =>
      Response.json({ data: [{ id, type: "user", text: id, time: { created: 0 } }], cursor: {} })
    first.resolve(page("msg_stale"))
    await stale
    expect(published).toBe(false)
    expect(session.message.list(id).map((item) => item.id)).toEqual(["msg_page"])
    expect(session.message.loading(id)).toBe(true)
    expect(session.message.more(id)).toBe(true)
    second.resolve(page("msg_older"))
    await replacement
    expect(session.message.list(id).map((item) => item.id)).toEqual(["msg_older", "msg_page"])
    expect(session.message.loading(id)).toBe(false)
  } finally {
    second.resolve(Response.json({ data: [], cursor: {} }))
    setup.dispose()
  }
})

test.each(["direct", "family"])("a move replaces the whole location and survives an older %s read", async (kind) => {
  const id = "ses_child"
  const child = { ...info(id, "ses_parent"), location: { directory: "/old", workspaceID: "wrk_old" }, subpath: "old" }
  const requested = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const setup = fixture(async (url) => {
    if (url.pathname.endsWith("/ses_parent")) return Response.json({ data: info("ses_parent") })
    const list = url.pathname === "/api/session"
    requested.resolve()
    await release.promise
    return Response.json(list ? { data: [child], cursor: {} } : { data: child })
  })
  const session = setup.data.session
  try {
    session.remember(structuredClone(child))
    session.invalidate(id)
    const reading = kind === "direct" ? session.sync(id) : session.sync("ses_parent", { children: true })
    await requested.promise
    setup.emit({
      id: "evt_move",
      created: 2,
      type: "session.moved",
      durable: { aggregateID: id, seq: 2, version: 1 },
      data: { sessionID: id, location: { directory: "/new" }, projectID: "new" },
    })
    expect(session.get(id)?.location).toEqual({ directory: "/new" })
    release.resolve()
    await reading
    expect(session.get(id)?.location).toEqual({ directory: "/new" })
    expect(session.get(id)?.projectID).toBe("new")
    expect(session.get(id)?.subpath).toBeUndefined()
    session.invalidate(id)
    await session.sync(id)
    expect(session.get(id)?.location).toEqual(child.location)
  } finally {
    release.resolve()
    setup.dispose()
  }
})

test("form hydration merges creations and cancellations that overtake the list", async () => {
  const sessionID = "ses_child"
  const requested = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const form = (id: string): FormInfo => ({
    id,
    sessionID,
    title: "Question",
    fields: [{ type: "string", key: "answer" }],
  })
  const setup = fixture(async () => {
    requested.resolve()
    await release.promise
    return Response.json({ data: [form("frm_keep"), form("frm_cancelled")] })
  })
  const forms = setup.data.session.form
  try {
    const reading = forms.sync(sessionID)
    await requested.promise
    setup.emit({
      id: "evt_create",
      created: 1,
      location: { directory: "/project" },
      type: "form.created",
      data: { form: form("frm_live") },
    })
    setup.emit({ id: "evt_cancel", created: 2, type: "form.cancelled", data: { sessionID, id: "frm_cancelled" } })
    expect(forms.list(sessionID)).toEqual([form("frm_live")])
    release.resolve()
    await reading
    expect(forms.list(sessionID)).toEqual([form("frm_keep"), form("frm_live")])
    forms.invalidate(sessionID)
    await forms.sync(sessionID)
    expect(forms.list(sessionID)).toEqual([form("frm_keep"), form("frm_cancelled")])
  } finally {
    release.resolve()
    setup.dispose()
  }
})

function info(id: string, parentID?: string): SessionInfo {
  return {
    id,
    parentID,
    projectID: "project",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
    location: { directory: "/project" },
  }
}

function enqueued(sessionID: string, inboxID = "msg_pending"): OpenCodeEvent {
  return {
    id: `evt_${inboxID}`,
    created: 1,
    type: "session.inbox.enqueued",
    durable: { aggregateID: sessionID, seq: 1, version: 1 },
    data: { sessionID, inboxID, item: { type: "user", delivery: "steer", payload: { text: "pending" } } },
  }
}

function fixture(read?: (url: URL) => Promise<Response | void>) {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input) => {
      const url = new URL(input instanceof Request ? input.url : String(input))
      const response = await read?.(url)
      if (response) return response
      const sessionID = url.pathname.split("/")[3]
      if (url.pathname.endsWith("/inbox"))
        return Response.json({
          data: [
            {
              id: "msg_pending",
              sessionID,
              type: "user",
              delivery: "steer",
              payload: { text: "pending" },
              time: { created: 1 },
            },
          ],
        })
      return Response.json({
        data: [{ id: "msg_page", type: "user", text: "page", time: { created: 0 } }],
        cursor: url.searchParams.has("cursor") ? {} : { next: "older" },
      })
    },
  })
  return createRoot((dispose) => {
    const data = createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    })
    data.session.remember(info("ses_parent"))
    data.session.remember(info("ses_child", "ses_parent"))
    data.session.remember(info("ses_grandchild", "ses_child"))
    data.session.remember(info("ses_other"))
    return {
      data,
      dispose,
      emit: (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details })),
    }
  })
}
