export * as AcpSubagent from "./subagent.js"

import { Cause, Effect } from "effect"
import { SessionMessage } from "@opencode/schema/session-message"
import { Agent } from "../../../agent.js"
import { Permission } from "../../../permission.js"
import { Session } from "../../../session.js"
import { Tool } from "../../../tool.js"
import { AcpMcp } from "./mcp.js"

/**
 * Runs opencode's own `subagent` tool for an ACP orchestrator's session, as the session's agent: the same input
 * checks, hooks and permission rules as a call the model makes, so a hive orchestrator can only dispatch its swarm.
 */
/** Returns `dispatchSubagent(sessionID, input)`, for the MCP bridge. */
export const make = Effect.fn("AcpSubagent.make")(function* () {
  const sessions = yield* Session.Service
  const agents = yield* Agent.Service
  const tools = yield* Tool.Service
  const context = yield* Effect.context<never>()

  const dispatchSubagent = Effect.fn("AcpSubagent.dispatchSubagent")(function* (sessionID: string, input: unknown) {
    const session = yield* sessions.get(sessionID as Parameters<typeof sessions.get>[0])
    const agent = yield* agents.select(session.agent)
    const policy = Permission.Policy.fromRules(agent.info?.permissions ?? [], session.permissions ?? [])
    const snapshot = yield* tools.snapshot(policy)
    const result = yield* snapshot.execute({
      sessionID: session.id,
      agent: agent.id,
      // The harness's call has no assistant message of its own.
      messageID: SessionMessage.ID.create(),
      call: { type: "tool-call", id: `acp_${crypto.randomUUID()}`, name: AcpMcp.TOOL, input },
    })
    return result.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
  })

  return (sessionID: string, input: unknown): Promise<AcpMcp.ToolOutput> =>
    Effect.runPromiseWith(context)(
      dispatchSubagent(sessionID, input).pipe(
        Effect.map((text): AcpMcp.ToolOutput => ({ text, failed: false })),
        Effect.catchCause((cause) => Effect.succeed<AcpMcp.ToolOutput>({ text: Cause.pretty(cause), failed: true })),
      ),
    )
})
