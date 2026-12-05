import type { RequestPermissionRequest, SessionUpdate, ToolCallUpdate } from "@agentclientprotocol/sdk"
import { StreamEvent, ToolResultValue } from "@opencode/ai/effect"
import { isDeepStrictEqual } from "node:util"
import { parseTodos, type NormalizedTool, type ToolAdapter, type ToolPermission, type ToolResult } from "./tool.js"
import { TodoTool } from "../../tool/plugin/todo.js"

/** "unsupported" when the request maps to no OpenCode permission, so it is rejected without asking. */
type Ask = (permission: ToolPermission, tool: ToolCallUpdate, toolID: string, signal: AbortSignal) => Promise<boolean>
type Complete = (id: string, name: string, result: ToolResult) => void

export const cancelled = () => ({ outcome: { outcome: "cancelled" as const } })

const permissionTarget = (permission: ToolPermission | undefined) =>
  permission?.action === "edit" ? { action: permission.action, paths: permission.paths } : permission

const UNSUPPORTED_PERMISSION =
  "[Rejected by OpenCode: this ACP action has no matching OpenCode permission, so it is denied by default.]"

export function output(
  adapter: ToolAdapter,
  emit: (event: StreamEvent) => void,
  ask: Ask,
  progress: (id: string, update: ToolCallUpdate) => void,
  signal: AbortSignal,
  options?: { cwd?: string; complete?: Complete; fail?: Complete },
) {
  const tools = new Map<string, NormalizedTool & { id: string; settled: boolean; update: ToolCallUpdate }>()
  const unsupported = new Set<string>()
  let active: { type: "text" | "reasoning"; id: string } | undefined
  const end = () => {
    if (!active) return
    emit(active.type === "text" ? StreamEvent.textEnd({ id: active.id }) : StreamEvent.reasoningEnd({ id: active.id }))
    active = undefined
  }
  const tool = (update: ToolCallUpdate) => {
    end()
    let entry = tools.get(update.toolCallId)
    if (!entry) {
      const translated = adapter.normalize(update, options?.cwd)
      entry = {
        id: crypto.randomUUID(),
        ...translated,
        update,
        settled: false,
      }
      tools.set(update.toolCallId, entry)
      emit(
        StreamEvent.toolCall({
          id: entry.id,
          name: entry.name,
          providerExecuted: true,
          input: translated.input,
        }),
      )
    }
    if (entry.settled) return entry
    entry.update = {
      ...entry.update,
      ...update,
      ...(update.content === undefined && entry.update.content !== undefined ? { content: entry.update.content } : {}),
      ...(update.rawOutput === undefined && entry.update.rawOutput !== undefined
        ? { rawOutput: entry.update.rawOutput }
        : {}),
    }
    if (entry.update.status !== "completed" && entry.update.status !== "failed") {
      progress(entry.id, entry.update)
      return entry
    }
    entry.settled = true
    const result = adapter.format(entry.name, entry.update, entry.input, options?.cwd)
    const formatted = unsupported.has(entry.id)
      ? {
          ...result,
          text: [result.text, UNSUPPORTED_PERMISSION].filter(Boolean).join("\n"),
        }
      : result
    const finish = entry.update.status === "failed" ? options?.fail : options?.complete
    if (finish) {
      finish(entry.id, entry.name, formatted)
      return entry
    }
    emit(
      StreamEvent.toolResult({
        id: entry.id,
        name: entry.name,
        providerExecuted: true,
        result: ToolResultValue.make(formatted.text, entry.update.status === "failed" ? "error" : "text"),
      }),
    )
    return entry
  }
  return {
    update(update: SessionUpdate) {
      if (signal.aborted) return
      if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
        tool(update)
        return
      }
      if (update.sessionUpdate === "plan") {
        const todos = parseTodos(update.entries)
        if (!todos) return
        end()
        const id = crypto.randomUUID()
        emit(StreamEvent.toolCall({ id, name: TodoTool.name, providerExecuted: true, input: { todos } }))
        const summary = TodoTool.summarize(todos)
        if (options?.complete) {
          options.complete(id, TodoTool.name, { text: summary, metadata: { todos } })
          return
        }
        emit(
          StreamEvent.toolResult({
            id,
            name: TodoTool.name,
            providerExecuted: true,
            result: ToolResultValue.make(summary, "text"),
          }),
        )
        return
      }
      if (update.sessionUpdate !== "agent_message_chunk" && update.sessionUpdate !== "agent_thought_chunk") return
      if (update.content.type !== "text" || !update.content.text) return
      const type = update.sessionUpdate === "agent_message_chunk" ? "text" : "reasoning"
      if (active?.type !== type) {
        end()
        active = { type, id: crypto.randomUUID() }
        emit(type === "text" ? StreamEvent.textStart({ id: active.id }) : StreamEvent.reasoningStart({ id: active.id }))
      }
      const delta = { id: active.id, text: update.content.text }
      emit(type === "text" ? StreamEvent.textDelta(delta) : StreamEvent.reasoningDelta(delta))
    },
    async permission(request: RequestPermissionRequest) {
      if (signal.aborted) return cancelled()
      const choices = request.options
      // OpenCode owns persistent permission rules; never hand "always" decisions back to the agent.
      const allow = choices.find((option) => option.kind === "allow_once")
      const reject = choices.find((option) => option.kind === "reject_once")
      const entry = tool(request.toolCall)
      const translated = adapter.normalize(entry.update, options?.cwd)
      // A published tool call is immutable. Never approve a different operation under its ID.
      const matches =
        translated.name === entry.name &&
        isDeepStrictEqual(translated.input, entry.input) &&
        (entry.permission === undefined ||
          isDeepStrictEqual(permissionTarget(translated.permission), permissionTarget(entry.permission)))
      const answer =
        !matches || entry.settled || !translated.permission
          ? "unsupported"
          : allow && (await ask(translated.permission, entry.update, entry.id, signal))
      if (signal.aborted) return cancelled()
      if (answer === "unsupported") unsupported.add(entry.id)
      const option = answer === true ? allow : reject
      return option ? { outcome: { outcome: "selected" as const, optionId: option.optionId } } : cancelled()
    },
    end,
  }
}
