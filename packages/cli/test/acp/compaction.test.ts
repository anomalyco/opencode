import { describe, expect, test } from "bun:test"
import type { CompactionUpdate, SessionNotification } from "@agentclientprotocol/sdk"
import type { OpenCodeEventEncoded } from "@opencode/protocol/groups/event"
import type { SessionContextUsage } from "@opencode/schema/session-context-usage"
import { Schema } from "effect"
import {
  childCreated,
  durableEvent,
  enqueued,
  ephemeralEvent,
  makeSession,
  startSession,
  stepEnded,
  tokens,
  turn,
  type InitializeOptions,
} from "./wire-fixture"

const summary = "Summary of the earlier conversation"
const estimate = 2_000
const decodeCompact = Schema.decodeUnknownSync(Schema.Struct({ id: Schema.String }))

describe("acp standard compaction updates over the wire", () => {
  test("streams a /compact turn's summary and completes it with the full summary", async () => {
    const compacted = await compactTurn(
      (sessionID, id) => [
        durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
        ephemeralEvent("session.compaction.delta", { sessionID, text: "Summary of " }),
        ephemeralEvent("session.compaction.delta", { sessionID, text: "the earlier conversation" }),
        durableEvent("session.compaction.ended", { sessionID, reason: "manual", text: summary }),
      ],
      { compaction: {} },
    )
    await using acp = compacted.acp

    expect(turnUpdates(acp.updates)).toEqual([
      compaction(acp.sessionId, { compactionId: compacted.id, status: "in_progress" }),
      summaryChunk(acp.sessionId, compacted.id, "Summary of "),
      summaryChunk(acp.sessionId, compacted.id, "the earlier conversation"),
      compaction(acp.sessionId, {
        compactionId: compacted.id,
        status: "completed",
        summary: [{ type: "text", text: summary }],
      }),
    ])
    expect(compacted.response.stopReason).toBe("end_turn")
  })

  test("treats a null compaction capability as unsupported", async () => {
    const compacted = await compactTurn(
      (sessionID, id) => [
        durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
        ephemeralEvent("session.compaction.delta", { sessionID, text: summary }),
        durableEvent("session.compaction.ended", { sessionID, reason: "manual", text: summary }),
      ],
      { compaction: null },
    )
    await using acp = compacted.acp

    expect(turnUpdates(acp.updates)).toEqual([
      marker(acp.sessionId, { status: "started", messageId: compacted.id, reason: "manual" }),
      marker(acp.sessionId, { status: "completed", messageId: compacted.id, reason: "manual" }),
    ])
  })
})

describe("acp context usage after a compaction over the wire", () => {
  test("sends the estimate after a /compact turn", async () => {
    const compacted = await compactTurn(compactionEvents, {})
    await using acp = compacted.acp

    expect(usageUpdates(acp.updates)).toEqual([usage(acp.sessionId, estimate)])
    expect(acp.server.requests.find((item) => item.path.endsWith("/context/usage"))?.query).toEqual({ topItems: "1" })
  })

  test("sends no usage after a failed compaction", async () => {
    const compacted = await compactTurn(
      (sessionID, id) => [
        durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
        durableEvent("session.compaction.failed", {
          sessionID,
          reason: "manual",
          inputID: id,
          error: { type: "compaction.unavailable", message: "Nothing to compact yet" },
        }),
      ],
      {},
    )
    await using acp = compacted.acp

    expect(usageUpdates(acp.updates)).toEqual([])
    expect(compacted.response.stopReason).toBe("end_turn")
  })

  test("answers the prompt without usage when the estimate cannot be read", async () => {
    const compacted = await compactTurn(compactionEvents, {}, 500)
    await using acp = compacted.acp

    expect(acp.server.requests.some((item) => item.path.endsWith("/context/usage"))).toBe(true)
    expect(usageUpdates(acp.updates)).toEqual([])
    expect(compacted.response.stopReason).toBe("end_turn")
    expect(acp.logs.map((log) => String(log.message))).toEqual(["ACP usage update failed"])
  })

  test.each([
    {
      name: "a step after the compaction sends its measured value, whatever a subagent compacts",
      used: 100,
      events: (sessionID: string) => [
        ...compactionEvents(sessionID),
        stepEnded(sessionID, "msg_step", { tokens: tokens(50) }),
        childCreated("ses_child", sessionID, "Child"),
        ...compactionEvents("ses_child"),
      ],
    },
    {
      name: "a compaction after the last step replaces its value with the estimate",
      used: estimate,
      events: (sessionID: string) => [
        stepEnded(sessionID, "msg_step", { tokens: tokens(50) }),
        ...compactionEvents(sessionID),
      ],
    },
  ])("$name", async ({ used, events }) => {
    await using acp = await startSession({
      fetch: (request) => contextUsage(request.path),
      onPrompt: ({ sessionID, id }) => turn(sessionID, id, ...events(sessionID)),
    })
    acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 1.5 }))
    const response = await acp.prompt(acp.sessionId, "hello")

    expect(usageUpdates(acp.updates)).toEqual([usage(acp.sessionId, used)])
    expect(response.usage?.totalTokens).toBe(100)
  })
})

// Holds the compact response so the test can publish the turn's events while the request is in flight.
async function compactTurn(
  events: (sessionID: string, id: string) => OpenCodeEventEncoded[],
  capabilities: InitializeOptions,
  contextStatus = 200,
) {
  const held = Promise.withResolvers<Response>()
  const acp = await startSession({
    capabilities,
    fetch: (request) => (request.path.endsWith("/compact") ? held.promise : contextUsage(request.path, contextStatus)),
  })
  acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 1.5 }))
  const response = acp.prompt(acp.sessionId, "/compact")
  const request = await acp.until(
    () => acp.server.requests.find((item) => item.path.endsWith("/compact")),
    "compact request",
  )
  const id = decodeCompact(request.body).id
  acp.server.send(...turn(acp.sessionId, id, ...events(acp.sessionId, id)))
  held.resolve(enqueued(acp.sessionId, id, "compaction", {}))
  return { acp, id, response: await response }
}

function compactionEvents(sessionID: string) {
  return [
    durableEvent("session.compaction.started", { sessionID, reason: "manual" }),
    durableEvent("session.compaction.ended", { sessionID, reason: "manual", text: summary }),
  ]
}

function contextUsage(path: string, status = 200) {
  if (!path.endsWith("/context/usage")) return undefined
  const cache = { input: 0, cacheRead: 0, cacheWrite: 0 }
  return Response.json(
    {
      data: {
        sessionID: "ses_1",
        throughSeq: 1,
        compacted: true,
        compactionCount: 1,
        estimatedTotal: estimate,
        window: { measured: 0, limit: 100_000, lastOutput: 0, lastReasoning: 0 },
        cache: { last: cache, session: cache, misses: 0 },
        media: { count: 0, bytes: 0 },
        prompt: { source: "estimated", system: [], tools: [] },
        buckets: [],
        steps: [],
      } satisfies typeof SessionContextUsage.Info.Encoded,
    },
    { status },
  )
}

function usage(sessionId: string, used: number): SessionNotification {
  return {
    sessionId,
    update: { sessionUpdate: "usage_update", used, size: 100_000, cost: { amount: 1.5, currency: "USD" } },
  }
}

function usageUpdates(updates: readonly SessionNotification[]) {
  return updates.filter((item) => item.update.sessionUpdate === "usage_update")
}

function marker(sessionId: string, value: Record<string, unknown>): SessionNotification {
  return { sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/compaction": value } } }
}

function compaction(sessionId: string, update: CompactionUpdate): SessionNotification {
  return { sessionId, update: { sessionUpdate: "compaction_update", ...update } }
}

function summaryChunk(sessionId: string, compactionId: string, text: string): SessionNotification {
  return {
    sessionId,
    update: { sessionUpdate: "compaction_summary_chunk", compactionId, content: { type: "text", text } },
  }
}

function turnUpdates(updates: readonly SessionNotification[]) {
  return updates.filter(
    (item) => item.update.sessionUpdate !== "available_commands_update" && item.update.sessionUpdate !== "usage_update",
  )
}
