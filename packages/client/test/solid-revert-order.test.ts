import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent } from "../src/promise"

const sessionID = "ses_revert_order"

function fixture() {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      return request.method === "GET" ? Response.json({ data: [] }) : Response.json({ data: {} })
    },
  })
  let seq = 0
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
    const emit = (type: string, payload: Record<string, unknown> = {}) => {
      seq++
      const event = {
        id: `evt_${seq}`,
        type,
        created: seq,
        durable: { aggregateID: sessionID, seq, version: 1 },
        data: { sessionID, ...payload },
      } as OpenCodeEvent
      listeners.forEach((listener) => listener({ name: event.type, details: event }))
    }
    return { data, dispose, emit }
  })
}

test("a committed revert at a queued prompt keeps the replies delivered before it", async () => {
  const setup = fixture()
  const step = (id: string) =>
    setup.emit("session.step.started", {
      assistantMessageID: id,
      agent: "build",
      model: { id: "model", providerID: "provider" },
      started: 1,
    })
  try {
    await setup.data.session.prompt({ sessionID, id: "msg_1", text: "first" })
    setup.emit("session.inbox.enqueued", {
      inboxID: "msg_1",
      item: { type: "user", delivery: "steer", payload: { text: "first" } },
    })
    setup.emit("session.execution.started")
    setup.emit("session.inbox.delivered", { inboxID: "msg_1" })
    step("msg_2")
    // Queued while the turn runs: its ID sorts before the replies that come ahead of it.
    await setup.data.session.prompt({ sessionID, id: "msg_3", text: "queued", delivery: "queue" })
    setup.emit("session.inbox.enqueued", {
      inboxID: "msg_3",
      item: { type: "user", delivery: "queue", payload: { text: "queued" } },
    })
    step("msg_4")
    setup.emit("session.inbox.delivered", { inboxID: "msg_3" })
    step("msg_5")
    expect(setup.data.session.message.list(sessionID).map((item) => item.id)).toEqual([
      "msg_1",
      "msg_2",
      "msg_4",
      "msg_3",
      "msg_5",
    ])

    setup.emit("session.revert.committed", { to: "msg_3" })

    expect(setup.data.session.message.list(sessionID).map((item) => item.id)).toEqual(["msg_1", "msg_2", "msg_4"])
  } finally {
    setup.dispose()
  }
})
