import type {
  RequestPermissionRequest,
  RequestPermissionResponse,
  SessionUpdate,
  ToolCallUpdate,
} from "@agentclientprotocol/sdk"
import { StreamEvent, ToolResultValue } from "@opencode/ai/effect"
import { isDeepStrictEqual } from "node:util"
import {
  isRecord,
  parseTodos,
  type NormalizedTool,
  type ToolAdapter,
  type ToolPermission,
  type ToolResult,
} from "./tool.js"
import { TodoTool } from "../../tool/plugin/todo.js"

/** Called only for an operation that maps to a concrete OpenCode permission. */
type Ask = (permission: ToolPermission, tool: ToolCallUpdate, toolID: string, signal: AbortSignal) => Promise<boolean>
type Complete = (id: string, name: string, result: ToolResult) => void

export const cancelled = () => ({ outcome: { outcome: "cancelled" as const } })

function mergeUpdate(current: ToolCallUpdate, next: ToolCallUpdate): ToolCallUpdate {
  const merged: Record<string, unknown> = { ...current }
  for (const [key, value] of Object.entries(next)) {
    if (value !== undefined && value !== null) merged[key] = value
  }
  return merged as ToolCallUpdate
}

function fillsMissingTarget(current: ToolCallUpdate, next: ToolCallUpdate) {
  const unchanged = (before: unknown, after: unknown) =>
    before == null || after == null || isDeepStrictEqual(before, after)
  const incoming = next.rawInput
  const inputMatches =
    isRecord(current.rawInput) && isRecord(incoming)
      ? Object.entries(current.rawInput).every(
          ([key, value]) => key in incoming && isDeepStrictEqual(value, incoming[key]),
        )
      : unchanged(current.rawInput, incoming)
  const previousDiffs = current.content?.filter((item) => item.type === "diff")
  const diffs = next.content?.filter((item) => item.type === "diff")
  return (
    unchanged(current.kind, next.kind) &&
    unchanged(current.name, next.name) &&
    unchanged(current.locations, next.locations) &&
    inputMatches &&
    (!previousDiffs?.length || unchanged(previousDiffs, diffs))
  )
}

const permissionKinds = new Set(["read", "edit", "execute", "fetch"])
const permissionNames = new Set(["read", "edit", "write", "shell", "webfetch"])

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
  type Entry = NormalizedTool & {
    id: string
    settled: boolean
    published: boolean
    conflicting: boolean
    update: ToolCallUpdate
  }
  const tools = new Map<string, Entry>()
  const unsupported = new Set<string>()
  let active: { type: "text" | "reasoning"; id: string } | undefined
  const end = () => {
    if (!active) return
    emit(active.type === "text" ? StreamEvent.textEnd({ id: active.id }) : StreamEvent.reasoningEnd({ id: active.id }))
    active = undefined
  }
  const tool = (update: ToolCallUpdate, request = false) => {
    end()
    let entry = tools.get(update.toolCallId)
    if (!entry) {
      entry = {
        id: crypto.randomUUID(),
        ...adapter.normalize(update, options?.cwd),
        update,
        settled: false,
        published: false,
        conflicting: false,
      }
      tools.set(update.toolCallId, entry)
    }
    if (entry.settled) return entry
    if (!entry.published && !fillsMissingTarget(entry.update, update)) entry.conflicting = true
    entry.update = mergeUpdate(entry.update, update)
    const terminal = entry.update.status === "completed" || entry.update.status === "failed"
    if (!entry.published) {
      const translated = adapter.normalize(entry.update, options?.cwd)
      const incomplete =
        !translated.permission &&
        (permissionKinds.has(entry.update.kind ?? "") ||
          permissionNames.has(translated.name) ||
          (entry.update.kind == null && entry.update.name == null && entry.update.rawInput == null))
      if (!terminal && !request && incomplete) return entry
      Object.assign(entry, translated, { published: true })
      emit(StreamEvent.toolCall({ id: entry.id, name: entry.name, providerExecuted: true, input: entry.input }))
    }
    if (!terminal) {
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
    async permission(request: RequestPermissionRequest): Promise<RequestPermissionResponse> {
      if (signal.aborted) return cancelled()
      const choices = request.options
      // OpenCode owns persistent permission rules; never hand "always" decisions back to the agent.
      const allow = choices.find((option) => option.kind === "allow_once")
      const reject = choices.find((option) => option.kind === "reject_once")
      const existing = tools.get(request.toolCall.toolCallId)
      if (existing?.settled) return cancelled()
      const candidate = existing ? mergeUpdate(existing.update, request.toolCall) : request.toolCall
      const translated = adapter.normalize(candidate, options?.cwd)
      const matches =
        !existing ||
        (existing.published
          ? !existing.conflicting &&
            translated.name === existing.name &&
            isDeepStrictEqual(translated.input, existing.input) &&
            (existing.permission
              ? samePermissionTarget(existing.permission, translated.permission)
              : fillsMissingTarget(existing.update, request.toolCall))
          : !existing.conflicting && fillsMissingTarget(existing.update, request.toolCall))
      if (!matches || !translated.permission) {
        const entry = existing ?? tool(request.toolCall, true)
        unsupported.add(entry.id)
        return reject ? { outcome: { outcome: "selected", optionId: reject.optionId } } : cancelled()
      }
      const entry = tool(request.toolCall, true)
      if (entry.settled) return cancelled()
      entry.permission = translated.permission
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
