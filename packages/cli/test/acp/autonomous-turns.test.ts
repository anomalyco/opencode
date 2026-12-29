import { describe, expect, test } from "bun:test"
import { Option, Schema } from "effect"
import {
  childCreated,
  delivered,
  durableEvent,
  failed,
  interrupted,
  permissionAsked,
  startSession,
  succeeded,
  textDelta,
  toolStarted,
  turn,
  type Wire,
  type WireOptions,
} from "./wire-fixture"

const started = (sessionID: string) => durableEvent("session.execution.started", { sessionID })
const text = (sessionID: string, value: string) => textDelta(sessionID, `msg_${value}`, value)
const wake = (sessionID: string, value: string) => [
  started(sessionID),
  ...turn(sessionID, `msg_wake_${value}`, text(sessionID, value)),
]
const start = (options: WireOptions = {}) => startSession({ ...options, capabilities: { autonomousTurns: true } })
const onCommand =
  (handle: () => unknown): WireOptions["fetch"] =>
  async (request) => {
    if (request.method !== "POST" || !request.path.endsWith("/command")) return undefined
    await handle()
    return new Response(null, { status: 204 })
  }

describe("acp turns without an open prompt", () => {
  test("reports every wake, but not prompts", async () => {
    await using acp = await start({
      onPrompt: ({ sessionID, id }) => [started(sessionID), ...turn(sessionID, id, text(sessionID, "prompt"))],
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(...wake(sessionID, "one"), ...wake(sessionID, "two"))
    await acp.until(() => acp.turnUpdates.length >= 4)
    await acp.prompt(sessionID, "next")
    expect(timeline(acp)).toEqual([
      ...["prompt", "response"],
      ...["running", "one", "completed"],
      ...["running", "two", "completed"],
      ...["prompt", "response"],
    ])
    expect(acp.turnUpdates[0]).toEqual({ sessionId: sessionID, status: "running" })
  })

  test("reports a wake that starts before the response right after it", async () => {
    await using acp = await start({
      onPrompt: ({ sessionID, id }) => [...turn(sessionID, id), ...wake(sessionID, "wake")],
    })
    await acp.prompt(acp.sessionId, "launch")
    await acp.until(() => acp.turnUpdates.length === 2)
    expect(timeline(acp)).toEqual(["response", "running", "wake", "completed"])
  })

  test("reports interrupted turns, and failed ones even before anything is delivered", async () => {
    await using acp = await start()
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(
      started(sessionID),
      interrupted(sessionID),
      started(sessionID),
      failed(sessionID, { type: "provider.error", message: "down", status: 500 }),
    )
    await acp.until(() => acp.turnUpdates.length === 4)
    expect(acp.turnUpdates).toEqual([
      { sessionId: sessionID, status: "running" },
      { sessionId: sessionID, status: "interrupted" },
      { sessionId: sessionID, status: "running" },
      { sessionId: sessionID, status: "failed", error: { type: "provider.error", message: "down" } },
    ])
  })

  test("a prompt takes over a running turn at once", async () => {
    await using acp = await start({
      onPrompt: ({ sessionID, id, text: value }) =>
        value === "launch" ? turn(sessionID, id) : [text(sessionID, "after"), ...turn(sessionID, id)],
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(started(sessionID), delivered(sessionID, "msg_wake"), text(sessionID, "before"))
    await acp.until(() => timeline(acp).includes("before"))
    await acp.prompt(sessionID, "next")
    expect(timeline(acp)).toEqual(["response", "running", "before", "completed", "after", "response"])
  })

  test("reports the work of a first slash command after its response", async () => {
    await using acp = await start({ fetch: onCommand(() => acp.server.send(started(acp.sessionId))) })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "/review")
    await acp.until(() => acp.turnUpdates.length === 1)
    acp.server.send(...turn(sessionID, "msg_command", text(sessionID, "review")))
    await acp.until(() => acp.turnUpdates.length === 2)
    expect(timeline(acp)).toEqual(["response", "running", "review", "completed"])
  })

  test.each([
    { ended: false, reports: ["running", "completed"] },
    { ended: true, reports: [] },
  ])("reports a later slash command's work only if its response does not end it (ended: $ended)", async (row) => {
    await using acp = await start({
      fetch: onCommand(() => {
        const sessionID = acp.sessionId
        acp.server.send(started(sessionID), delivered(sessionID, "msg_command"), text(sessionID, "review"))
        if (row.ended) acp.server.send(succeeded(sessionID), ...turn(sessionID, "msg_seen", text(sessionID, "seen")))
        return acp.until(() => timeline(acp).includes(row.ended ? "seen" : "review"))
      }),
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    await acp.prompt(sessionID, "/review")
    if (!row.ended) acp.server.send(succeeded(sessionID))
    await acp.until(() => acp.turnUpdates.length === row.reports.length)
    await acp.prompt(sessionID, "next")
    expect(timeline(acp)).toEqual([
      ...["response", "review", ...(row.ended ? ["seen"] : []), "response"],
      ...row.reports,
      "response",
    ])
  })

  test("cancel interrupts a running turn once, and the next prompt waits for that", async () => {
    const accepted = Promise.withResolvers<void>()
    await using acp = await start({
      onInterrupt: ({ sessionID }) => accepted.promise.then(() => [interrupted(sessionID)]),
    })
    const sessionID = acp.sessionId
    const cancel = async () => {
      await acp.notify("session/cancel", { sessionId: sessionID })
      // Answered after the cancel has been handled.
      await acp.request("session/list", {})
    }
    await cancel()
    await acp.prompt(sessionID, "launch")
    await cancel()
    expect(acp.server.interrupts).toEqual([])

    acp.server.send(started(sessionID))
    await acp.until(() => acp.turnUpdates.length === 1)
    await cancel()
    await cancel()
    const next = acp.prompt(sessionID, "next")
    await staysWaiting(acp)
    expect(acp.server.interrupts).toEqual([sessionID])
    accepted.resolve()
    expect((await next).stopReason).toBe("end_turn")
    await cancel()
    expect(acp.server.interrupts).toEqual([sessionID])
  })

  test.each(["session/load", "session/resume"] as const)(
    "a prompt after %s waits for an earlier cancel",
    async (method) => {
      const accepted = Promise.withResolvers<void>()
      await using acp = await start({ onInterrupt: () => accepted.promise.then(() => []) })
      const sessionID = acp.sessionId
      await acp.prompt(sessionID, "launch")
      acp.server.send(started(sessionID))
      await acp.until(() => acp.turnUpdates.length === 1)
      await acp.notify("session/cancel", { sessionId: sessionID })
      await acp.until(() => acp.server.interrupts.length === 1)
      acp.server.send(interrupted(sessionID))
      await acp.until(() => acp.turnUpdates.length === 2)
      await acp.request(method, { sessionId: sessionID, cwd: "/workspace", mcpServers: [] })
      const next = acp.prompt(sessionID, "next")
      await staysWaiting(acp)
      accepted.resolve()
      expect((await next).stopReason).toBe("end_turn")
      expect(acp.server.prompts).toHaveLength(2)
    },
  )

  test.each(["next", "/review"])("cancels %s while it waits for a stalled interrupt", async (prompt) => {
    const accepted = Promise.withResolvers<void>()
    await using acp = await start({
      onInterrupt: ({ sessionID }) => accepted.promise.then(() => [interrupted(sessionID)]),
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(started(sessionID))
    await acp.until(() => acp.turnUpdates.length === 1)
    await acp.notify("session/cancel", { sessionId: sessionID })
    await acp.until(() => acp.server.interrupts.length === 1)

    const waiting = acp.prompt(sessionID, prompt)
    await staysWaiting(acp)
    await acp.notify("session/cancel", { sessionId: sessionID })
    expect((await waiting).stopReason).toBe("cancelled")
    const later = acp.prompt(sessionID, "later")
    await staysWaiting(acp)
    expect(acp.server.interrupts).toEqual([sessionID])
    accepted.resolve()
    expect((await later).stopReason).toBe("end_turn")
  })

  test("cancel without a next prompt ends the turn as interrupted", async () => {
    await using acp = await start({ onInterrupt: ({ sessionID }) => [interrupted(sessionID)] })
    await acp.prompt(acp.sessionId, "launch")
    acp.server.send(started(acp.sessionId))
    await acp.until(() => acp.turnUpdates.length === 1)
    await acp.notify("session/cancel", { sessionId: acp.sessionId })
    await acp.until(() => acp.turnUpdates.length === 2)
    expect(timeline(acp)).toEqual(["response", "running", "interrupted"])
  })

  test("an interrupted child withdraws its permission, so the prompt behind it finishes", async () => {
    await using acp = await start({
      onPrompt: ({ sessionID, id, text: value }) =>
        value === "launch"
          ? turn(sessionID, id, childCreated("ses_child", sessionID, "Child"))
          : turn(sessionID, id, permissionAsked(sessionID, "perm_root"), text(sessionID, "asked")),
      permission: (request, signal) =>
        request.toolCall.toolCallId.includes("call_child")
          ? new Promise((resolve) =>
              signal.addEventListener("abort", () => resolve({ outcome: { outcome: "cancelled" } }), { once: true }),
            )
          : { outcome: { outcome: "selected", optionId: "once" } },
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(
      toolStarted("ses_child", "call_child", "shell"),
      permissionAsked("ses_child", "perm_child", {
        source: { type: "tool", messageID: "msg_child", id: "call_child" },
      }),
    )
    await acp.until(() => acp.permissions.length === 1)
    const next = acp.prompt(sessionID, "next")
    await acp.until(() => timeline(acp).includes("asked"))
    acp.server.send(interrupted("ses_child"))
    expect((await next).stopReason).toBe("end_turn")
    expect(acp.server.replies).toMatchObject([{ requestID: "perm_root", decision: "once" }])
  })

  test.each([
    { name: "closes", stop: (acp: Session) => acp.request("session/close", { sessionId: acp.sessionId }) },
    {
      name: "is loaded again",
      stop: (acp: Session) =>
        acp.request("session/load", { sessionId: acp.sessionId, cwd: "/workspace", mcpServers: [] }),
    },
    { name: "loses its event stream", stop: async (acp: Session) => acp.server.dropEvents() },
  ])("ends the turn when the session $name", async (row) => {
    await using acp = await start()
    await acp.prompt(acp.sessionId, "launch")
    acp.server.send(started(acp.sessionId))
    await acp.until(() => acp.turnUpdates.length === 1)
    await row.stop(acp)
    await acp.until(() => acp.turnUpdates.length === 2)
    expect(timeline(acp)).toEqual(["response", "running", "interrupted"])
  })

  test("changes nothing for a client without the capability", async () => {
    await using acp = await startSession()
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(started(sessionID), delivered(sessionID, "msg_wake"), text(sessionID, "wake"))
    await acp.until(() => timeline(acp).includes("wake"))
    await acp.notify("session/cancel", { sessionId: sessionID })
    acp.server.send(succeeded(sessionID))
    await acp.prompt(sessionID, "next")
    expect(timeline(acp)).toEqual(["response", "wake", "response"])
    expect(acp.server.interrupts).toEqual([])
  })
})

/** Gives a prompt after the first one time to reach the server, which it must not do yet. */
async function staysWaiting(acp: Wire) {
  await Promise.race([acp.until(() => acp.server.submissions.length > 1), Bun.sleep(50)])
  expect(acp.server.submissions).toHaveLength(1)
}

type Session = Wire & { readonly sessionId: string }

const Entry = Schema.Union([
  Schema.Struct({
    method: Schema.Literal("opencode/session/turn_update"),
    params: Schema.Struct({ status: Schema.String }),
  }),
  Schema.Struct({
    method: Schema.Literal("session/update"),
    params: Schema.Struct({
      update: Schema.Struct({
        sessionUpdate: Schema.Literal("agent_message_chunk"),
        content: Schema.Struct({ text: Schema.String }),
      }),
    }),
  }),
  Schema.Struct({ result: Schema.Struct({ stopReason: Schema.String }) }),
])
const decodeEntry = Schema.decodeUnknownOption(Entry)

/** Turn reports, text and prompt responses in the order the agent wrote them. */
function timeline(acp: Wire) {
  return acp.received.flatMap((message) => {
    const entry = Option.getOrUndefined(decodeEntry(message))
    if (!entry) return []
    if ("result" in entry) return ["response"]
    return [entry.method === "session/update" ? entry.params.update.content.text : entry.params.status]
  })
}
