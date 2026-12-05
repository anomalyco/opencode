import type { RequestPermissionRequest, SessionUpdate, ToolCallUpdate } from "@agentclientprotocol/sdk"
import { StreamEvent, ToolResultValue } from "@opencode/ai/effect"
import { isDeepStrictEqual } from "node:util"
import { parseTodos, type NormalizedTool, type ToolAdapter, type ToolPermission, type ToolResult } from "./tool.js"
import { TodoTool } from "../../tool/plugin/todo.js"

/** Called only for an operation that maps to a concrete OpenCode permission. */
type Ask = (permission: ToolPermission, tool: ToolCallUpdate, toolID: string, signal: AbortSignal) => Promise<boolean>
type Complete = (id: string, name: string, result: ToolResult) => void

export const cancelled = () => ({ outcome: { outcome: "cancelled" as const } })

function mergeUpdate(current: ToolCallUpdate, next: ToolCallUpdate): ToolCallUpdate {
  return {
    ...current,
    ...next,
    ...(next.content === undefined && current.content !== undefined ? { content: current.content } : {}),
    ...(next.rawOutput === undefined && current.rawOutput !== undefined ? { rawOutput: current.rawOutput } : {}),
  }
}

function samePermissionTarget(expected: ToolPermission, actual: ToolPermission | undefined) {
  if (!actual || expected.action !== actual.action) return false
  if (expected.action === "edit" && actual.action === "edit") {
    if (!isDeepStrictEqual(expected.paths, actual.paths)) return false
    return expected.files.length === 0 || isDeepStrictEqual(expected.files, actual.files)
  }
  return isDeepStrictEqual(expected, actual)
}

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
    entry.update = mergeUpdate(entry.update, update)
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
      const existing = tools.get(request.toolCall.toolCallId)
      const entry = existing ?? tool(request.toolCall)
      if (entry.settled) return cancelled()
      const candidate = existing ? mergeUpdate(entry.update, request.toolCall) : entry.update
      const translated = adapter.normalize(candidate, options?.cwd)
      const sameKind =
        entry.update.kind === undefined ||
        request.toolCall.kind === undefined ||
        request.toolCall.kind === entry.update.kind
      // A published tool call is immutable. Never approve a different operation, target, or diff under its ID.
      const matches =
        translated.name === entry.name &&
        isDeepStrictEqual(translated.input, entry.input) &&
        (entry.permission === undefined ? sameKind : samePermissionTarget(entry.permission, translated.permission))
      if (!matches || !translated.permission) {
        unsupported.add(entry.id)
        return reject ? { outcome: { outcome: "selected" as const, optionId: reject.optionId } } : cancelled()
      }
      if (existing) tool(request.toolCall)
      if (entry.settled) return cancelled()
      if (!allow) return cancelled()
      const approved = {
        name: translated.name,
        input: translated.input,
        permission: translated.permission,
      }
      const allowed = await ask(translated.permission, entry.update, entry.id, signal)
      if (signal.aborted) return cancelled()
      if (!allowed) {
        return reject ? { outcome: { outcome: "selected" as const, optionId: reject.optionId } } : cancelled()
      }
      if (entry.settled) return cancelled()
      const current = adapter.normalize(entry.update, options?.cwd)
      const unchanged =
        current.name === approved.name &&
        isDeepStrictEqual(current.input, approved.input) &&
        isDeepStrictEqual(current.permission, approved.permission)
      if (!unchanged) {
        unsupported.add(entry.id)
        return cancelled()
      }
      return { outcome: { outcome: "selected" as const, optionId: allow.optionId } }
    },
    end,
  }
}
