import type { SessionUpdate } from "@agentclientprotocol/sdk"
import type { OpenCodeClient } from "@opencode/client/effect"
import type { SessionMessage } from "@opencode/schema/session-message"
import { Effect, Option, Stream } from "effect"
import type { Capabilities } from "./capabilities"
import { ACPClient } from "./client"
import { ACPCompaction } from "./compaction"
import type { ACPConnection } from "./connection"
import { partsToContentChunks } from "./content"
import { ACPPermission } from "./permission"
import type { Attached } from "./sessions"
import { ACPShell } from "./shell"
import { ACPTranslate } from "./translate"
import { completedToolUpdate, errorToolUpdate, pendingToolCall, runningToolUpdate } from "./tool"

export const history = Effect.fnUntraced(function* (
  client: OpenCodeClient,
  connection: ACPConnection.Interface,
  attached: Attached,
  capabilities: Capabilities,
) {
  // Read the inbox first so a notice delivered during replay is visible in at least one of the two reads.
  const inbox = yield* client.session.inbox.list({ sessionID: attached.id }).pipe(Effect.catch(ACPClient.classify))
  const pending = new Map<SessionMessage.ID, SessionUpdate>()
  inbox.forEach((item) => {
    if (item.type !== "synthetic") return
    const notice = ACPShell.completion(item.id, item.payload.metadata)
    if (notice) pending.set(item.id, notice.update)
  })

  const send = (update: SessionUpdate) => connection.sessionUpdate({ sessionId: attached.id, update })
  yield* Stream.paginate(undefined, (cursor: string | undefined) =>
    (cursor
      ? client.message.list({ sessionID: attached.id, limit: 200, cursor })
      : client.message.list({ sessionID: attached.id, limit: 200, order: "asc" })
    ).pipe(
      Effect.catch(ACPClient.classify),
      Effect.map((page) => [page.data, Option.fromNullishOr(page.cursor.next)] as const),
    ),
  ).pipe(
    Stream.runForEach((message) => {
      pending.delete(message.id)
      return Effect.forEach(
        updates(message, attached.cwd, capabilities),
        (update) =>
          ACPPermission.withCompletedDiffs(update, completedSource(message, update), attached.cwd).pipe(
            Effect.flatMap(send),
          ),
        { discard: true },
      )
    }),
  )
  yield* Effect.forEach(pending.values(), send, { discard: true })
})

export function updates(message: SessionMessage.Info, cwd: string, capabilities: Capabilities): SessionUpdate[] {
  if (message.type === "user")
    return [
      { sessionUpdate: "user_message_chunk", messageId: message.id, content: { type: "text", text: message.text } },
      ...partsToContentChunks(
        (message.files ?? []).map((file) => ({
          type: "file",
          url: file.source.type === "uri" ? file.source.uri : `data:${file.mime};base64,${file.data}`,
          filename: file.name,
          mime: file.mime,
        })),
      ).map((chunk) => ({ sessionUpdate: "user_message_chunk" as const, messageId: message.id, ...chunk })),
    ]
  if (message.type === "compaction") {
    const update = ACPCompaction.replay(message, capabilities.compaction)
    return update ? [update] : []
  }
  if (message.type === "synthetic") {
    const notice = ACPShell.completion(message.id, message.metadata)
    return notice ? [notice.update] : []
  }
  if (message.type !== "assistant") return []
  // Live text and reasoning ordinals count only parts of their own type, not the mixed content array.
  const text = message.content.filter((part) => part.type === "text")
  const reasoning = message.content.filter((part) => part.type === "reasoning")
  return message.content.flatMap((part): SessionUpdate[] => {
    if (part.type === "text")
      return [
        {
          sessionUpdate: "agent_message_chunk",
          messageId: ACPTranslate.textMessageID(message.id, text.indexOf(part)),
          content: { type: "text", text: part.text },
        },
      ]
    if (part.type === "reasoning")
      return [
        {
          sessionUpdate: "agent_thought_chunk",
          messageId: ACPTranslate.reasoningMessageID(message.id, reasoning.indexOf(part)),
          content: { type: "text", text: part.text },
        },
      ]
    const call: SessionUpdate = {
      sessionUpdate: "tool_call",
      ...pendingToolCall({
        toolCallId: part.id,
        toolName: part.name,
        state: { input: part.state.status === "streaming" ? {} : part.state.input },
        cwd,
      }),
    }
    switch (part.state.status) {
      case "completed":
        return [
          call,
          {
            sessionUpdate: "tool_call_update",
            ...completedToolUpdate({
              toolCallId: part.id,
              toolName: part.name,
              input: part.state.input,
              metadata: part.state.metadata,
              content: part.state.content,
              cwd,
            }),
          },
        ]
      case "running":
        return [
          call,
          {
            sessionUpdate: "tool_call_update",
            ...runningToolUpdate({ toolCallId: part.id, toolName: part.name, state: { input: part.state.input }, cwd }),
          },
        ]
      case "error":
        return [
          call,
          {
            sessionUpdate: "tool_call_update",
            ...errorToolUpdate({
              toolCallId: part.id,
              toolName: part.name,
              input: part.state.input,
              metadata: part.state.metadata,
              content: part.state.content,
              error: part.state.error.message,
              cwd,
            }),
          },
        ]
      case "streaming":
        return [call]
    }
  })
}

function completedSource(message: SessionMessage.Info, update: SessionUpdate) {
  if (message.type !== "assistant" || update.sessionUpdate !== "tool_call_update") return undefined
  const part = message.content.find((item) => item.type === "tool" && item.id === update.toolCallId)
  if (part?.type !== "tool" || part.state.status !== "completed") return undefined
  return { toolName: part.name, input: part.state.input, metadata: part.state.metadata }
}

export * as ACPReplay from "./replay"
