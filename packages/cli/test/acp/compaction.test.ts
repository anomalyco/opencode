import { describe, expect, test } from "bun:test"
import type { CompactionUpdate, SessionNotification } from "@agentclientprotocol/sdk"
import type { OpenCodeEventEncoded } from "@opencode/protocol/groups/event"
import { Schema } from "effect"
import {
  durableEvent,
  enqueued,
  ephemeralEvent,
  startSession,
  stepEnded,
  tokens,
  turn,
  type InitializeOptions,
} from "./wire-fixture"

const summary = "Summary of the earlier conversation"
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

  test("reports the server's context estimate after /compact", async () => {
    const compacted = await compactTurn(
      (sessionID, id) => [
        durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
        durableEvent("session.compaction.ended", { sessionID, reason: "manual", text: summary }),
      ],
      {},
    )
    await using acp = compacted.acp

    expect(acp.updates.filter((item) => item.update.sessionUpdate === "usage_update")).toEqual([
      {
        sessionId: acp.sessionId,
        update: { sessionUpdate: "usage_update", used: 5_061, size: 100_000, cost: { amount: 0, currency: "USD" } },
      },
    ])
  })

  test("reports a model call's measured usage when it follows a compaction", async () => {
    const compacted = await compactTurn(
      (sessionID, id) => [
        durableEvent("session.compaction.started", { sessionID, reason: "auto", inputID: id }),
        durableEvent("session.compaction.ended", { sessionID, reason: "auto", text: summary }),
        stepEnded(sessionID, "msg_after", { tokens: tokens(40) }),
      ],
      {},
    )
    await using acp = compacted.acp

    expect(
      acp.updates.flatMap((item) => (item.update.sessionUpdate === "usage_update" ? [item.update.used] : [])),
    ).toEqual([80])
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

// Holds the compact response so the test can publish the turn's events while the request is in flight.
async function compactTurn(
  events: (sessionID: string, id: string) => OpenCodeEventEncoded[],
  capabilities: InitializeOptions,
) {
  const held = Promise.withResolvers<Response>()
  const acp = await startSession({
    capabilities,
    fetch: (request) => {
      if (request.path.endsWith("/compact")) return held.promise
      return request.path.endsWith("/context/usage") ? contextUsage(5_061) : undefined
    },
  })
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

function contextUsage(estimatedTotal: number) {
  const cache = { input: 0, cacheRead: 0, cacheWrite: 0 }
  return Response.json({
    data: {
      sessionID: "ses_1",
      throughSeq: 1,
      compacted: true,
      compactionCount: 1,
      estimatedTotal,
      window: { measured: 0, limit: 100_000, lastOutput: 0, lastReasoning: 0 },
      cache: { last: cache, session: cache, misses: 0 },
      media: { count: 0, bytes: 0 },
      prompt: { source: "live", system: [], tools: [] },
      buckets: [],
      steps: [],
    },
  })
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
