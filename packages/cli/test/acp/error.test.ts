import { describe, expect, test } from "bun:test"
import { ACPError } from "../../src/acp/error"
import { delivered, rpcError, startSession, textDelta, turn, type Wire } from "./wire-fixture"

describe("acp errors", () => {
  test("wraps unknown defects without leaking raw details", () => {
    const requestError = ACPError.toRequestError(
      ACPError.fromUnknown(new Error("stack has sk-ant-secret and oauth refresh token")),
    )
    const serialized = JSON.stringify(requestError.toErrorResponse())

    expect(requestError.code).toBe(-32603)
    expect(requestError.message).toBe("Internal error: Internal service failure")
    expect(serialized).not.toContain("sk-ant-secret")
    expect(serialized).not.toContain("oauth refresh token")
    expect(serialized).not.toContain("stack")
  })
})

describe("acp error boundary over the wire", () => {
  test.each<[string, (acp: Wire) => void, string[]]>([
    ["ends", (acp) => acp.server.closeEvents(), []],
    [
      "drops its connection",
      (acp) => acp.server.dropEvents(),
      ["ACP catalog event stream failed", "ACP goal event stream failed", "ACP selection event stream failed"],
    ],
  ])(
    "reports an unavailable server when the event stream %s mid-turn and once the server stops",
    async (_, lose, logs) => {
      await using acp = await startSession({
        onPrompt: ({ sessionID, id }) => [delivered(sessionID, id), textDelta(sessionID, "msg_held", "working")],
      })
      const unavailable = {
        code: -32603,
        message: "Internal error: OpenCode server is unavailable",
        data: { errorName: "ServerUnavailable" },
      }

      const prompt = acp.prompt(acp.sessionId, "hold")
      await acp.waitForUpdate((item) => item.update.sessionUpdate === "agent_message_chunk")
      await acp.request("session/set_mode", { sessionId: acp.sessionId, modeId: "build" })
      lose(acp)

      expect(await rpcError(prompt)).toEqual(unavailable)
      await acp.server.stop()
      expect(await rpcError(acp.request("session/list", {}))).toEqual(unavailable)
      expect(acp.logs.map((log) => String(log.message)).toSorted()).toEqual(logs)
    },
  )

  test("handles SSE events over 10 MiB and surfaces SseEventTooLarge with its size limit when exceeded", async () => {
    await using large = await startSession({
      onPrompt: ({ sessionID, id }) => turn(sessionID, id, textDelta(sessionID, "msg_big", "x".repeat(11 * 1024 * 1024))),
    })
    expect((await large.prompt(large.sessionId, "big")).stopReason).toBe("end_turn")

    const state: {
      consumed: boolean
      controller?: ReadableStreamDefaultController<Uint8Array>
    } = { consumed: false }
    const encoder = new TextEncoder()
    await using bounded = await startSession({
      sseOptions: { maxEventSize: 512 },
      fetch(request) {
        if (request.path !== "/api/event" || state.consumed) return undefined
        return new Response(
          new ReadableStream({
            start(controller) {
              state.controller = controller
              controller.enqueue(
                encoder.encode(
                  `data: ${JSON.stringify({ id: "evt_connected", created: 0, type: "server.connected", data: {} })}\n\n`,
                ),
              )
            },
            cancel() {
              state.controller = undefined
            },
          }),
          { headers: { "content-type": "text/event-stream" } },
        )
      },
      onPrompt: ({ sessionID, id, text }) => {
        if (text === "oversized") {
          const controller = state.controller
          if (!controller) throw new Error("expected an open SSE stream")
          state.consumed = true
          const oversized = `data: ${JSON.stringify({ id: "evt_big", created: 0, type: "session.text.delta", data: { sessionID, assistantMessageID: "msg_1", ordinal: 0, delta: "x".repeat(600) } })}\n\n`
          controller.enqueue(encoder.encode(oversized.slice(0, 600)))
          return undefined
        }
        return turn(sessionID, id, textDelta(sessionID, "msg_ok", "ok"))
      },
    })
    expect(await rpcError(bounded.prompt(bounded.sessionId, "oversized"))).toEqual({
      code: -32603,
      message: "Internal error: Pending SSE event exceeded the maximum size of 512",
      data: { service: "event", errorName: "SseEventTooLarge" },
    })
    expect((await bounded.prompt(bounded.sessionId, "small")).stopReason).toBe("end_turn")
  })
})
