import type { ToolCallUpdate } from "@agentclientprotocol/sdk"
import type { FileDiff } from "@opencode/schema/file-diff"
import path from "node:path"
import { fileDiff } from "../../../tool/plugin/file-diff.js"
import { TodoTool } from "../../../tool/plugin/todo.js"
import {
  extractText,
  firstDefinedString,
  firstString,
  isRecord,
  parseTodos,
  unmappedTool,
  unmappedTools,
  type NormalizedTool,
  type ToolAdapter,
  type ToolPermission,
} from "../../../session/acp/tool.js"

function firstNumber(record: Record<string, unknown> | undefined, ...keys: string[]) {
  if (!record) return undefined
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value)) return value
  }
  return undefined
}

const passthroughTools = new Set(["invoke_subagent", "manage_subagents", "manage_task"])

const passthroughAliases: Record<string, Record<string, string>> = {
  invoke_subagent: {
    Role: "role",
    TypeName: "type",
    typeName: "type",
    type_name: "type",
    Prompt: "prompt",
    Model: "model",
    Workspace: "workspace",
  },
  manage_subagents: {
    Action: "action",
    ConversationIds: "conversationIds",
    conversation_ids: "conversationIds",
  },
  manage_task: {
    Action: "action",
    TaskId: "taskId",
    task_id: "taskId",
    Input: "input",
  },
}

function matchPassthroughTool(nameLower: string, titleLower: string | undefined) {
  if (nameLower) return passthroughTools.has(nameLower) ? nameLower : undefined
  if (!titleLower) return undefined
  const normalized = titleLower.startsWith("run ") ? titleLower.slice(4) : titleLower
  return passthroughTools.has(normalized) ? normalized : undefined
}

function normalizePassthroughInput(name: string, update: ToolCallUpdate, raw: Record<string, unknown> | undefined) {
  const aliases = passthroughAliases[name] ?? {}
  const input: Record<string, unknown> = {}
  if (raw) {
    for (const [key, value] of Object.entries(raw)) {
      if (value === undefined) continue
      const target = aliases[key] ?? key
      if (!(target in input)) input[target] = value
    }
  }
  const title = update.title?.trim()
  const titleLower = title?.toLowerCase()
  const genericTitle = titleLower === name || titleLower === `run ${name}`
  if (title && !genericTitle && !("title" in input)) input.title = title
  const description = passthroughDescription(name, input)
  if (description && !("description" in input)) input.description = description
  if (update.locations?.length && !("locations" in input)) input.locations = update.locations
  if (raw === undefined && update.rawInput !== undefined) input.input = update.rawInput
  return input
}

function passthroughDescription(name: string, input: Record<string, unknown>) {
  if (name === "invoke_subagent") {
    const role = firstString(input, "role")
    const type = firstString(input, "type")
    if (role && type) return `${role} (${type})`
    return role ?? type
  }
  if (name === "manage_subagents") {
    const action = firstString(input, "action")
    const count = Array.isArray(input.conversationIds) ? input.conversationIds.length : 0
    if (action && count > 0) return `${action} · ${count}`
    return action
  }
  if (name === "manage_task") {
    const action = firstString(input, "action")
    const taskId = firstString(input, "taskId")
    if (action && taskId) return `${action} · ${taskId}`
    return action ?? taskId
  }
  return undefined
}

function passthroughTitle(name: string, input: Record<string, unknown>) {
  const detail = passthroughDescription(name, input)
  if (name === "invoke_subagent") return detail ? `Launch subagent · ${detail}` : "Launch subagent"
  if (name === "manage_subagents") return detail ? `Manage subagents (${detail})` : "Manage subagents"
  if (name === "manage_task") return detail ? `Manage task (${detail})` : "Manage task"
  return undefined
}

function hasNonEmptyOutput(update: ToolCallUpdate) {
  if (Array.isArray(update.content)) {
    const hasContent = update.content.some((item) => {
      if (!isRecord(item)) return true
      if (item.type === "content" && isRecord(item.content) && item.content.type === "text") {
        return typeof item.content.text === "string" && item.content.text.trim().length > 0
      }
      return true
    })
    if (hasContent) return true
  }
  const raw = update.rawOutput
  if (raw === undefined || raw === null) return false
  if (typeof raw === "string") return raw.trim().length > 0
  if (Array.isArray(raw)) return raw.length > 0
  if (isRecord(raw)) return Object.keys(raw).length > 0
  return true
}

const namedTools: Readonly<Record<string, string>> = {
  run_command: "shell",
  shell: "shell",
  bash: "shell",
  execute_command: "shell",
  read_file: "read",
  read: "read",
  view_file: "read",
  write_file: "write",
  write_to_file: "write",
  write: "write",
  create_file: "write",
  edit_file: "edit",
  edit: "edit",
  replace_file_content: "edit",
  multi_replace_file_content: "edit",
  grep_search: "grep",
  grep: "grep",
  search_files: "grep",
  find_by_name: "glob",
  glob: "glob",
  list_dir: "glob",
  read_url_content: "webfetch",
  webfetch: "webfetch",
  fetch_url: "webfetch",
  search_web: "websearch",
  websearch: "websearch",
  update_steps: TodoTool.name,
  [TodoTool.name]: TodoTool.name,
}
const toolsByKind: Readonly<Record<string, string>> = {
  execute: "shell",
  read: "read",
  edit: "edit",
  search: "grep",
  fetch: "webfetch",
}

// Mapped tools keep only the fields of OpenCode's own tool, so stored inputs and renderers match native calls.
function translateTool(update: ToolCallUpdate): { name: string; input: Record<string, unknown> } {
  const raw = isRecord(update.rawInput) ? update.rawInput : undefined
  const nameLower = (update.name ?? "").toLowerCase()
  const name = Object.hasOwn(namedTools, nameLower) ? namedTools[nameLower] : undefined
  const kind = update.kind && Object.hasOwn(toolsByKind, update.kind) ? toolsByKind[update.kind] : undefined
  const mapped = name ?? (passthroughTools.has(nameLower) ? undefined : kind)
  const locationPath = update.locations?.[0]?.path

  if (mapped === "shell") {
    const command = firstString(raw, "CommandLine", "command", "cmd") ?? (update.title?.trim() || undefined)
    const description = firstString(raw, "toolSummary", "description")
    const workdir = firstString(raw, "Cwd", "cwd", "workdir")
    if (command) {
      return {
        name: "shell",
        input: { command, ...(description ? { description } : {}), ...(workdir ? { workdir } : {}) },
      }
    }
  }

  if (mapped === "read") {
    const path = firstString(raw, "Path", "path", "filePath", "file_path", "AbsolutePath") ?? locationPath
    if (path) {
      const offset = firstNumber(raw, "StartLine", "offset", "start_line")
      const endLine = firstNumber(raw, "EndLine", "end_line")
      const limit =
        firstNumber(raw, "limit") ??
        (offset !== undefined && endLine !== undefined && endLine >= offset ? endLine - offset + 1 : undefined)
      return {
        name: "read",
        input: {
          path,
          ...(offset !== undefined ? { offset } : {}),
          ...(limit !== undefined ? { limit } : {}),
        },
      }
    }
  }

  if (mapped === "write") {
    const path = firstString(raw, "Path", "TargetFile", "path", "filePath", "file_path") ?? locationPath
    if (path) {
      const content = firstDefinedString(raw, "Content", "CodeContent", "content")
      return {
        name: "write",
        input: { path, ...(content !== undefined ? { content } : {}) },
      }
    }
  }

  if (mapped === "edit") {
    const path = firstString(raw, "Path", "TargetFile", "path", "filePath", "file_path") ?? locationPath
    if (path) {
      const oldString = firstDefinedString(raw, "Target", "TargetContent", "oldString", "old_string")
      const newString = firstDefinedString(raw, "Replacement", "ReplacementContent", "newString", "new_string")
      return {
        name: "edit",
        input: {
          path,
          ...(oldString !== undefined ? { oldString } : {}),
          ...(newString !== undefined ? { newString } : {}),
        },
      }
    }
  }

  if (mapped === "grep") {
    const pattern = firstString(raw, "Query", "pattern", "query")
    const path = firstString(raw, "SearchPath", "path") ?? locationPath
    if (pattern) {
      return {
        name: "grep",
        input: { pattern, ...(path ? { path } : {}) },
      }
    }
  }

  if (mapped === "glob") {
    const pattern = firstString(raw, "Pattern", "pattern")
    const path = firstString(raw, "SearchDirectory", "DirectoryPath", "path") ?? locationPath
    if (nameLower === "list_dir" && !pattern && path) {
      return {
        name: "list",
        input: { path },
      }
    }
    if (pattern || path) {
      return {
        name: "glob",
        input: { ...(pattern ? { pattern } : {}), ...(path ? { path } : {}) },
      }
    }
  }

  if (mapped === "webfetch") {
    const url = firstString(raw, "Url", "url")
    if (url) return { name: "webfetch", input: { url } }
  }

  if (mapped === "websearch") {
    const query = firstString(raw, "query", "Query")
    if (query) return { name: "websearch", input: { query } }
  }

  const titleLower = update.title?.trim().toLowerCase()
  if (mapped === TodoTool.name || (!mapped && titleLower === "update steps")) {
    const todos = parseTodos(raw?.steps ?? raw?.todos)
    if (todos) return { name: TodoTool.name, input: { todos } }
  }

  const passthrough = matchPassthroughTool(nameLower, titleLower)
  if (passthrough) {
    return { name: passthrough, input: normalizePassthroughInput(passthrough, update, raw) }
  }

  return unmappedTool(update)
}

/** What OpenCode's own tool would ask permission for to do the same work; undefined when nothing maps. */
function permissionRequest(tool: ToolCallUpdate, translated: NormalizedTool, cwd?: string): ToolPermission | undefined {
  if (tool.kind === "execute") {
    // A title is display text, never a command to check rules against.
    const command = translated.input.command
    const workdir = translated.input.workdir
    const raw = isRecord(tool.rawInput) ? tool.rawInput : undefined
    if (
      translated.name !== "shell" ||
      typeof command !== "string" ||
      !command.trim() ||
      command !== firstString(raw, "CommandLine", "command", "cmd")
    )
      return
    return { action: "shell", command, cwd: typeof workdir === "string" ? workdir : undefined }
  }
  if (tool.kind === "fetch") {
    const url = translated.input.url
    return typeof url === "string" && translated.name === "webfetch" ? { action: "webfetch" as const, url } : undefined
  }
  if (tool.kind !== "read" && tool.kind !== "edit") return
  if (tool.kind === "read" ? translated.name !== "read" : !["write", "edit"].includes(translated.name)) return
  const paths = tool.locations?.length
    ? tool.locations.map((location) => location.path)
    : typeof translated.input.path === "string"
      ? [translated.input.path]
      : []
  if (!paths.length) return
  const targets = new Set(paths.map((file) => path.resolve(cwd ?? ".", file)))
  const targetPath = translated.input.path
  if (typeof targetPath !== "string" || !targets.has(path.resolve(cwd ?? ".", targetPath))) return
  if (tool.content?.some((item) => item.type === "diff" && !targets.has(path.resolve(cwd ?? ".", item.path)))) return
  if (tool.kind === "read") return { action: "read" as const, paths }
  const files = extractDiffs(tool.content, cwd)
  const input = translated.input
  return {
    action: "edit" as const,
    paths,
    files:
      files.length > 0 || typeof input.oldString !== "string" || typeof input.newString !== "string"
        ? files
        : [fileDiff(relativeFile(targetPath, cwd), input.oldString, input.newString, "modified")],
  }
}

function relativeFile(file: string, cwd?: string) {
  if (!cwd || !path.isAbsolute(file)) return file
  const relative = path.relative(cwd, file)
  return relative && !relative.startsWith("..") && !path.isAbsolute(relative) ? relative : file
}

function extractDiffs(content: ToolCallUpdate["content"], cwd?: string) {
  if (!Array.isArray(content)) return []
  const files: (typeof FileDiff.Info.Type)[] = []
  for (const item of content) {
    if (!isRecord(item) || item.type !== "diff") continue
    if (typeof item.path !== "string" || typeof item.newText !== "string") continue
    const oldText = typeof item.oldText === "string" ? item.oldText : undefined
    files.push(
      fileDiff(relativeFile(item.path, cwd), oldText ?? "", item.newText, oldText === undefined ? "added" : "modified"),
    )
  }
  return files
}

function extractRawText(raw: unknown) {
  if (typeof raw === "string") return raw
  if (!isRecord(raw)) return undefined
  return firstString(raw, "output", "stdout", "text", "content", "result", "message", "error")
}

function formatResult(
  name: string,
  update: ToolCallUpdate,
  input: Record<string, unknown>,
  cwd?: string,
): { text: string; metadata?: Record<string, unknown> } {
  const result = formatResultBody(name, update, input, cwd)
  const title = passthroughTools.has(name) ? passthroughTitle(name, input) : undefined
  if (!title) return result
  return { ...result, metadata: { ...result.metadata, title } }
}

function formatResultBody(
  name: string,
  update: ToolCallUpdate,
  input: Record<string, unknown>,
  cwd?: string,
): { text: string; metadata?: Record<string, unknown> } {
  if (name === TodoTool.name && update.status !== "failed") {
    const todos = parseTodos(input.todos)
    if (todos) return { text: TodoTool.summarize(todos), metadata: { todos } }
  }
  const files = update.status === "failed" ? [] : extractDiffs(update.content, cwd)
  if (files.length > 0) {
    const names = files.map((file) => file.file).join(", ")
    const text =
      name === "write"
        ? files[0].status === "added"
          ? `Created file successfully: ${names}`
          : `Wrote file successfully: ${names}`
        : `Edited ${names}`
    return { text, metadata: { files } }
  }
  if (name === "shell") {
    const raw = isRecord(update.rawOutput) ? update.rawOutput : undefined
    const exitCode = firstNumber(raw, "exit_code", "exitCode", "code")
    const rawText = extractRawText(update.rawOutput)
    const outputText = (rawText?.trim() ? rawText : extractText(update.content)) ?? ""
    const text =
      exitCode !== undefined && exitCode !== 0
        ? outputText
          ? `${outputText}\n[exit code: ${exitCode}]`
          : `[exit code: ${exitCode}]`
        : outputText
    return {
      text,
      metadata: {
        status: update.status === "failed" ? "failed" : "completed",
        ...(exitCode !== undefined ? { exit: exitCode } : {}),
      },
    }
  }
  if (
    update.status !== "failed" &&
    name === "edit" &&
    typeof input.path === "string" &&
    typeof input.oldString === "string" &&
    typeof input.newString === "string"
  ) {
    const file = relativeFile(input.path, cwd)
    return {
      text: `Edited ${file}`,
      metadata: { files: [fileDiff(file, input.oldString, input.newString, "modified")] },
    }
  }
  const passthrough = passthroughTools.has(name)
  const contentText = extractText(update.content)
  const blankContent = contentText !== undefined && !contentText.trim()
  const readable = (blankContent ? undefined : contentText) ?? extractRawText(update.rawOutput)
  if (readable !== undefined && readable.trim()) {
    return { text: readable }
  }
  if (update.status !== "failed" && (name === "edit" || name === "write") && typeof input.path === "string") {
    const file = relativeFile(input.path, cwd)
    return { text: name === "write" ? `Wrote file successfully: ${file}` : `Edited ${file}` }
  }
  if (passthrough && !hasNonEmptyOutput(update)) {
    if (name === "invoke_subagent") {
      const role = typeof input.role === "string" && input.role.length > 0 ? input.role : undefined
      if (update.status === "failed") {
        return {
          text: role
            ? `Subagent "${role}" launch failed inside Antigravity without returning output.`
            : "Subagent launch failed inside Antigravity without returning output.",
        }
      }
      return {
        text: role
          ? `Subagent "${role}" started inside Antigravity. ACP v1 does not stream subagent activity.`
          : "Subagent started inside Antigravity. ACP v1 does not stream subagent activity.",
      }
    }
    const action = typeof input.action === "string" && input.action.length > 0 ? input.action : undefined
    if (update.status === "failed") {
      return {
        text: action
          ? `Antigravity ${name} (${action}) failed without returning output.`
          : `Antigravity ${name} failed without returning output.`,
      }
    }
    return {
      text: action
        ? `Antigravity completed ${name} (${action}) without returning output over ACP v1.`
        : `Antigravity completed ${name} without returning output over ACP v1.`,
    }
  }
  if (blankContent) {
    // Keep non-text blocks in the generic result without letting blank text mask structured output.
    const content = update.content?.filter((item) => item.type !== "content" || item.content.type !== "text")
    return unmappedTools.format(name, { ...update, content: content?.length ? content : undefined }, input, cwd)
  }
  return unmappedTools.format(name, update, input, cwd)
}

export const antigravityTools: ToolAdapter = {
  normalize(update, cwd) {
    const translated = translateTool(update)
    return { ...translated, permission: permissionRequest(update, translated, cwd) }
  },
  format: formatResult,
  title: (name, _update, input) => passthroughTitle(name, input),
  waitForInput: (name, input) => passthroughTools.has(name) && !firstString(input, "description"),
}
