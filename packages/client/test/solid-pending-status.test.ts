import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent } from "../src/promise"

const sessionID = "ses_pending"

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
    const emit = (type: string, payload: Record<string, unknown> = {}, created?: number) => {
      seq++
      const event = {
        id: `evt_${seq}`,
        type,
        created: created ?? seq,
        durable: { aggregateID: sessionID, seq, version: 1 },
        data: { sessionID, ...payload },
      } as OpenCodeEvent
      listeners.forEach((listener) => listener({ name: event.type, details: event }))
    }
    return {
      data,
      dispose,
      enqueue: (id: string, delivery: "steer" | "queue" = "steer", created?: number) =>
        emit(
          "session.inbox.enqueued",
          { inboxID: id, item: { type: "user", delivery, payload: { text: id } } },
          created,
        ),
      deliver: (id: string) => emit("session.inbox.delivered", { inboxID: id }),
      started: () => emit("session.execution.started"),
      settled: (outcome: "succeeded" | "failed" | "interrupted", created?: number) =>
        emit(
          `session.execution.${outcome}`,
          outcome === "failed"
            ? { error: { type: "provider", message: "Provider unavailable" } }
            : outcome === "interrupted"
              ? { reason: "user" }
              : {},
          created,
        ),
      move: (id: string, delivery: "steer" | "queue", created?: number) =>
        emit("session.inbox.delivery.changed", { inboxID: id, delivery }, created),
      enqueueControl: (id: string, type: "compaction" | "move" = "compaction") =>
        emit("session.inbox.enqueued", { inboxID: id, item: { type, delivery: "steer", payload: {} } }),
      status: (id: string) => data.session.pending.status(sessionID, id),
    }
  })
}

test("an idle send is starting from optimistic admission until delivery", async () => {
  const setup = fixture()
  try {
    // The composer marks the Session running in the same task as optimistic admission.
    const sending = setup.data.session.prompt({ sessionID, id: "msg_first", text: "first" })
    expect(setup.status("msg_first")).toBe("starting")
    setup.data.session.setStatus(sessionID, "running")
    expect(setup.status("msg_first")).toBe("starting")
    await sending
    setup.enqueue("msg_first")
    expect(setup.status("msg_first")).toBe("starting")
    setup.started()
    expect(setup.status("msg_first")).toBe("starting")
    setup.deliver("msg_first")
    expect(setup.status("msg_first")).toBeUndefined()
    expect(setup.data.session.message.get(sessionID, "msg_first")?.type).toBe("user")
  } finally {
    setup.dispose()
  }
})

test("a steer sent after the execution delivered input is steering, and follows delivery changes", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.deliver("msg_first")
    setup.enqueue("msg_steer")
    expect(setup.status("msg_steer")).toBe("steering")
    setup.move("msg_steer", "queue")
    expect(setup.status("msg_steer")).toBe("queued")
    setup.move("msg_steer", "steer")
    expect(setup.status("msg_steer")).toBe("steering")
    setup.deliver("msg_steer")
    expect(setup.status("msg_steer")).toBeUndefined()
  } finally {
    setup.dispose()
  }
})

test("rapid follow-ups join the starting execution until it delivers without them", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.enqueue("msg_second")
    // The idle boundary promotes every pending steer, so both are starting.
    expect(setup.status("msg_first")).toBe("starting")
    expect(setup.status("msg_second")).toBe("starting")
    // Promotion happened before the second admission landed; it now steers the running execution.
    setup.deliver("msg_first")
    expect(setup.status("msg_second")).toBe("steering")
  } finally {
    setup.dispose()
  }
})

test.each(["failed", "interrupted"] as const)("an undelivered steer is stranded after execution %s", (outcome) => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    expect(setup.status("msg_first")).toBe("starting")
    setup.settled(outcome)
    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.status("msg_first")).toBe("stranded")
    // A new idle send starts fresh, and its execution promotes the stranded steer with it.
    setup.enqueue("msg_retry")
    expect(setup.status("msg_retry")).toBe("starting")
    expect(setup.status("msg_first")).toBe("stranded")
    setup.started()
    expect(setup.status("msg_first")).toBe("starting")
    expect(setup.status("msg_retry")).toBe("starting")
  } finally {
    setup.dispose()
  }
})

test("a later execution starts fresh after an earlier turn delivered input", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.deliver("msg_first")
    setup.settled("succeeded")
    setup.enqueue("msg_next")
    expect(setup.status("msg_next")).toBe("starting")
    setup.started()
    expect(setup.status("msg_next")).toBe("starting")
  } finally {
    setup.dispose()
  }
})

test("a remote idle prompt is starting", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_remote")
    expect(setup.status("msg_remote")).toBe("starting")
    setup.started()
    expect(setup.status("msg_remote")).toBe("starting")
  } finally {
    setup.dispose()
  }
})

test("an idle compaction or control row created at or before the last idle marker is stranded", () => {
  const setup = fixture()
  try {
    setup.enqueueControl("msg_compaction")
    setup.started()
    setup.settled("failed")
    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.status("msg_compaction")).toBe("stranded")

    setup.enqueueControl("msg_compaction_next")
    expect(setup.status("msg_compaction_next")).toBe("starting")

    setup.enqueueControl("msg_move", "move")
    setup.started()
    expect(setup.status("msg_move")).toBe("starting")
    setup.settled("succeeded")
    expect(setup.status("msg_move")).toBe("stranded")
  } finally {
    setup.dispose()
  }
})

test("an idle row created at the last idle millisecond is stranded, one millisecond later is starting", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.settled("failed", 100)
    expect(setup.data.session.status(sessionID)).toBe("idle")

    setup.enqueue("msg_at_boundary", "steer", 100)
    expect(setup.status("msg_at_boundary")).toBe("stranded")

    setup.enqueue("msg_after_boundary", "steer", 101)
    expect(setup.status("msg_after_boundary")).toBe("starting")
  } finally {
    setup.dispose()
  }
})

test("an idle row with unknown admission time is starting, not stranded", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.settled("failed", 100)
    setup.enqueue("msg_unknown", "steer", 0)
    expect(setup.status("msg_unknown")).toBe("starting")
  } finally {
    setup.dispose()
  }
})

test("promoting a parked queue prompt to steer on an idle session refreshes its admission time", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_first")
    setup.started()
    setup.settled("failed", 100)

    setup.enqueue("msg_parked", "queue", 50)
    expect(setup.status("msg_parked")).toBe("queued")

    setup.move("msg_parked", "steer", 101)
    expect(setup.status("msg_parked")).toBe("starting")

    setup.move("msg_parked", "queue", 102)
    expect(setup.status("msg_parked")).toBe("queued")

    setup.move("msg_parked", "steer", 100)
    expect(setup.status("msg_parked")).toBe("stranded")
  } finally {
    setup.dispose()
  }
})

test("a queued prompt is queued regardless of execution state", () => {
  const setup = fixture()
  try {
    setup.enqueue("msg_queued", "queue")
    expect(setup.status("msg_queued")).toBe("queued")
    setup.started()
    expect(setup.status("msg_queued")).toBe("queued")
  } finally {
    setup.dispose()
  }
})

test("optimistic prompt admission preserves inline data attachments before the server echo", async () => {
  const gate = Promise.withResolvers<void>()
  const setup = fixture()
  try {
    const sending = setup.data.session.prompt({
      sessionID,
      id: "msg_with_image",
      text: "Inspect this screenshot",
      files: [
        { uri: "data:image/png;base64,YQ==", name: "shot.png" },
        { uri: "file:///project/README.md", name: "README.md" },
      ],
      gate: gate.promise,
    })

    const expected = [
      {
        data: "YQ==",
        mime: "image/png",
        source: { type: "inline" as const },
        name: "shot.png",
      },
    ]

    expect(setup.data.session.pending.list(sessionID)).toMatchObject([
      {
        id: "msg_with_image",
        type: "user",
        payload: {
          text: "Inspect this screenshot",
          files: expected,
        },
      },
    ])
    expect(setup.data.session.message.get(sessionID, "msg_with_image")).toMatchObject({
      id: "msg_with_image",
      type: "user",
      text: "Inspect this screenshot",
      files: expected,
    })

    gate.resolve()
    await sending
  } finally {
    gate.resolve()
    setup.dispose()
  }
})
