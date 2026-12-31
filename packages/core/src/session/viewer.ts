export * as SessionViewer from "./viewer.js"

import { createHash } from "node:crypto"
import { MediaRef } from "@opencode/schema/prompt"
import type { SessionError } from "@opencode/schema/session-error"
import { SessionView } from "@opencode/schema/session-view"
import type { Tool } from "@opencode/schema/tool"
import { isRecord } from "@opencode/util/record"
import { Schema } from "effect"
import { SessionBlob } from "./blob.js"
import type { SessionMessage } from "./message.js"
import { SessionStored } from "./stored.js"

/** What a message's row doesn't hold. */
export interface Context {
  /** Text streamed so far for the text part being written, which is stored empty until it ends. */
  readonly text?: string
  /** Progress metadata of running tool calls, by call ID. */
  readonly calls?: ReadonlyMap<string, Tool.Metadata>
  /** The stored blobs this message references itself, by hash. */
  readonly media?: ReadonlyMap<string, SessionBlob.Meta>
}

/**
 * Turns a stored message into its {@link SessionView} summary. Pure: the same input always gives the same view.
 *
 * Tool inputs and metadata come from models, plugins and older versions, so each summary reads only the fields it
 * needs and leaves out what isn't there.
 */
export function message(info: SessionMessage.MediaInfo, seq: number, context: Context = {}): SessionView.Message {
  const base = { id: info.id, seq, time: info.time }
  const detail = () => ({ detailRevision: revision(info) })
  switch (info.type) {
    case "assistant":
      return {
        ...base,
        type: "assistant",
        agent: info.agent,
        model: info.model,
        content: content(info, context),
        finish: info.finish,
        cost: info.cost,
        tokens: info.tokens,
        error: info.error,
        retry: info.retry,
        time: info.time,
      }
    case "user":
      return {
        ...base,
        // Otherwise the summary is the whole message.
        ...(info.files?.length || info.skills?.length ? detail() : {}),
        type: "user",
        text: info.text,
        ...(info.files?.length ? { files: info.files.map((file, index) => attachment(file, index)) } : {}),
        ...(info.agents?.length ? { agents: info.agents } : {}),
        ...(info.skills?.length ? { skills: info.skills.map(({ text: _, ...skill }) => skill) } : {}),
        ...(info.metadata ? { metadata: info.metadata } : {}),
      }
    case "synthetic":
      return { ...base, ...detail(), type: "synthetic", ...notice(info) }
    case "system":
      return { ...base, ...detail(), type: "system", ...notice(info) }
    case "skill":
      return {
        ...base,
        ...detail(),
        type: "skill",
        skill: info.skill,
        name: info.name,
        bytes: Buffer.byteLength(info.text),
      }
    case "shell":
      return {
        ...base,
        ...detail(),
        type: "shell",
        shellID: info.shellID,
        command: info.command,
        status: info.status,
        exit: info.exit,
        outputLines: info.output && lineCount(info.output.output),
        time: info.time,
      }
    case "compaction":
      return {
        ...base,
        ...detail(),
        type: "compaction",
        status: info.status,
        reason: info.reason,
        bytes: info.status === "failed" ? 0 : Buffer.byteLength(info.summary),
        ...(info.status === "completed" && info.native?.messages !== undefined ? { provider: true } : {}),
        ...(info.status === "completed" ? { model: info.model } : {}),
        ...(info.status === "failed" ? { error: info.error } : {}),
        ...(info.status === "running" ? {} : { cost: info.cost, tokens: info.tokens }),
      }
    case "idle":
      return { ...base, type: "idle", outcome: info.outcome, error: info.error }
    case "agent-switched":
      return { ...base, type: "agent-switched", agent: info.agent, previous: info.previous }
    case "model-switched":
      return { ...base, type: "model-switched", model: info.model, previous: info.previous }
    case "location-switched":
      return {
        ...base,
        type: "location-switched",
        location: { directory: info.location.directory },
        previous: info.previous && { directory: info.previous.location.directory },
      }
  }
}

/** The full content behind a summary: one part of an assistant message, or another kind of message at ordinal 0. */
export function detail(info: SessionMessage.MediaInfo, ordinal: number, context: Context = {}) {
  const item = detailed(info, ordinal)
  if (!item) return undefined
  const detailRevision = revision(item)
  if (info.type === "assistant" && item.type === "text" && ordinal === writing(info))
    return { detailRevision, detail: { ...item, text: written(context) } }
  if (item.type === "tool") return { detailRevision, detail: withProgress(item, context) }
  if (item.type === "user" && item.files)
    return {
      detailRevision,
      // Tool results have theirs replaced before they are decoded.
      detail: {
        ...item,
        files: item.files.map((file) => (isForeign(file) ? SessionBlob.unavailableFile(file) : file)),
      },
    }
  return { detailRevision, detail: item }
}

function detailed(info: SessionMessage.MediaInfo, ordinal: number) {
  if (info.type === "assistant") return info.content[ordinal]
  switch (info.type) {
    // Their summaries are whole.
    case "idle":
    case "agent-switched":
    case "model-switched":
    case "location-switched":
      return undefined
  }
  return ordinal === 0 ? info : undefined
}

const revision = (item: unknown) => createHash("sha256").update(JSON.stringify(item)).digest("base64url").slice(0, 22)

/** The text part a running message is still writing, or -1. One that ended empty can't be told from it. */
function writing(info: SessionMessage.Assistant) {
  if (info.time.completed !== undefined) return -1
  const index = info.content.findLastIndex((part) => part.type === "text")
  const part = info.content[index]
  return part?.type === "text" && part.text === "" ? index : -1
}

/** The open text so far. Half of a character waits for its other half. */
const written = ({ text = "" }: Context) => text.slice(0, wholeEnd(text, text.length))

/** A running call with its progress so far, which its row doesn't have. */
function withProgress(item: ToolPart, { calls }: Context): ToolPart {
  if (item.state.status !== "running") return item
  const progress = calls?.get(item.id)
  if (!progress) return item
  return { ...item, state: { ...item.state, metadata: { ...item.state.metadata, ...asJson(progress) } } }
}

/** Progress comes straight from a tool, so it may hold what JSON can't, such as `undefined`. */
function asJson(progress: Tool.Metadata): Tool.Metadata {
  try {
    return JSON.parse(JSON.stringify(progress))
  } catch {
    return {}
  }
}

const SubtitleLength = 200
const ErrorLength = 300
const ArgumentLength = 60
const Arguments = 3
const ScriptCalls = 20

type ToolPart = SessionMessage.AssistantTool
type Fields = Readonly<Record<string, unknown>>

interface Call {
  readonly input: Fields
  readonly metadata: Fields
  readonly text: string
  readonly finished: boolean
}

interface Summary {
  readonly path?: string
  readonly subtitle?: string
  readonly detail: SessionView.ToolDetail
}

function content(info: SessionMessage.Assistant, context: Context) {
  const open = writing(info)
  return info.content.map((item, index): SessionView.Part => {
    if (item.type === "tool") return tool(item, context)
    if (item.type === "reasoning") return reasoning(item, info.time.completed === undefined)
    const phase = string(item.native, "phase")
    if (index !== open) return { type: "text", text: item.text, phase }
    return { type: "text", text: written(context), phase, streaming: true }
  })
}

function reasoning(
  item: Extract<SessionMessage.AssistantContent, { type: "reasoning" }>,
  running: boolean,
): SessionView.Part {
  return {
    type: "reasoning",
    ...clipped("title", reasoningTitle(item.text), 120),
    bytes: Buffer.byteLength(item.text),
    time: item.time,
    ...(running && item.time?.completed === undefined ? { streaming: true } : {}),
    detailRevision: revision(item),
  }
}

function tool(item: ToolPart, context: Context): SessionView.Tool {
  const { state } = withProgress(item, context)
  const input = state.status === "streaming" ? {} : state.input
  const metadata = (state.status === "streaming" ? undefined : state.metadata) ?? {}
  const content = (state.status === "completed" || state.status === "error" ? state.content : undefined) ?? []
  const text = content.flatMap((entry) => (entry.type === "text" ? [entry.text] : [])).join("\n")
  const summary = summarize(item.name, {
    input,
    metadata,
    text,
    finished: state.status === "completed" || state.status === "error",
  })
  const files = changedFiles(metadata)
  const media = content.flatMap((entry, index) => toolMedia(entry, index, context.media))
  const error = state.status === "error" ? state.error.message.trim() : undefined
  return {
    type: "tool",
    id: item.id,
    name: item.name,
    status: state.status,
    time: item.time,
    failure: state.status === "error" ? failure(item.name, state.error) : undefined,
    ...clipped("error", error, ErrorLength),
    path: summary.path,
    ...clipped("subtitle", firstLine(summary.subtitle), SubtitleLength, summary.subtitle),
    ...(files.length ? { files } : {}),
    ...(media.length ? { media } : {}),
    shellID: string(metadata, "shellID"),
    sessionID: string(metadata, "sessionID"),
    jobID: string(metadata, "jobID"),
    outputLines: text ? lineCount(text) : undefined,
    // An MCP App draws from its own result, so its row needs all of it.
    detail: metadata.mcpApp === undefined ? summary.detail : app(input, metadata.mcpApp),
    detailRevision: revision(item),
  }
}

const summarize = (name: string, call: Call) => (Object.hasOwn(summaries, name) ? summaries[name]! : plain)(call)

const summaries: Record<string, (call: Call) => Summary> = {
  shell,
  bash: shell,
  read,
  list: read,
  write,
  edit,
  multiedit: edit,
  patch: edit,
  apply_patch: edit,
  glob: search,
  grep: search,
  webfetch: web,
  websearch: web,
  skill,
  subagent,
  task: subagent,
  question,
  todowrite: todo,
  execute: script,
}

function shell({ input, metadata, finished }: Call): Summary {
  const command = string(input, "command") ?? ""
  const line = finished ? clipped("command", firstLine(command) ?? "", SubtitleLength, command) : { command }
  return {
    subtitle: command,
    detail: {
      type: "shell",
      command: line.command ?? "",
      commandCut: "commandCut" in line ? line.commandCut : undefined,
      description: string(input, "description"),
      workdir: string(input, "workdir") ?? string(input, "cwd"),
      state: string(metadata, "status"),
      exit: number(metadata, "exit"),
      timeout: boolean(metadata, "timeout"),
    },
  }
}

function read({ input }: Call): Summary {
  return {
    path: pathOf(input),
    subtitle: pathOf(input),
    detail: { type: "read", offset: number(input, "offset"), limit: number(input, "limit") },
  }
}

function write({ input }: Call): Summary {
  return {
    path: pathOf(input),
    subtitle: pathOf(input),
    detail: { type: "write", lines: lineCount(string(input, "content") ?? "") },
  }
}

function edit({ input, metadata }: Call): Summary {
  const path = pathOf(input) ?? changedFiles(metadata)[0]?.path
  return { path, subtitle: path, detail: { type: "edit" } }
}

function search({ input, metadata }: Call): Summary {
  const pattern = string(input, "pattern") ?? ""
  const cut = clipped("pattern", pattern, SubtitleLength)
  return {
    path: pathOf(input),
    subtitle: pattern,
    detail: {
      type: "search",
      pattern: cut.pattern ?? "",
      patternCut: cut.patternCut,
      include: string(input, "include"),
      count: natural(number(metadata, "count") ?? number(metadata, "matches")),
      truncated: boolean(metadata, "truncated"),
    },
  }
}

function web({ input, metadata }: Call): Summary {
  const url = string(input, "url")
  const query = string(input, "query")
  return {
    subtitle: url ?? query,
    detail: { type: "web", url, ...clipped("query", query, SubtitleLength), provider: string(metadata, "provider") },
  }
}

function skill({ input, metadata }: Call): Summary {
  const id = string(input, "id")
  const name = string(metadata, "name") ?? string(input, "name")
  return { subtitle: name ?? id, detail: { type: "skill", id, name } }
}

function subagent({ input, metadata }: Call): Summary {
  const description = string(input, "description")
  const agent = string(input, "agent") ?? string(input, "subagent_type")
  return {
    subtitle: description,
    detail: {
      type: "subagent",
      agent,
      description,
      model: string(input, "model"),
      state: string(metadata, "status"),
      background: boolean(input, "background"),
    },
  }
}

function question({ input, metadata }: Call): Summary {
  const questions = list(input, "questions").flatMap((item) => {
    const text = string(item, "question")
    if (text === undefined) return []
    return [
      {
        question: text,
        header: string(item, "header"),
        multiple: boolean(item, "multiple"),
        options: list(item, "options").flatMap((option) => {
          const label = string(option, "label")
          return label === undefined ? [] : [{ label, description: string(option, "description") }]
        }),
      },
    ]
  })
  const answers = Array.isArray(metadata.answers)
    ? metadata.answers.map((answer) => (Array.isArray(answer) ? answer.filter((item) => typeof item === "string") : []))
    : undefined
  return { subtitle: questions[0]?.question, detail: { type: "question", questions, answers } }
}

function todo({ input }: Call): Summary {
  const todos = list(input, "todos").flatMap((item) => {
    const content = string(item, "content")
    return content === undefined ? [] : [{ content, status: string(item, "status") ?? "pending" }]
  })
  return { detail: { type: "todo", todos } }
}

function script({ input, metadata, finished }: Call): Summary {
  const code = string(input, "code") ?? ""
  const calls = list(metadata, "toolCalls")
  const merged: Array<{ key: string; call: SessionView.ScriptCall }> = []
  for (const call of calls) {
    const name = string(call, "tool") ?? "unknown"
    const status = string(call, "status") ?? "completed"
    const args = isRecord(call.input) ? call.input : {}
    // Compared before anything is shortened: two long inputs may differ only past the cut.
    const key = JSON.stringify([name, status, args])
    const last = merged.at(-1)
    if (last?.key === key) {
      last.call = { ...last.call, count: last.call.count + 1 }
      continue
    }
    const own = isRecord(call.metadata) ? call.metadata : {}
    const summary = summarize(name, { input: args, metadata: own, text: "", finished: true })
    merged.push({
      key,
      call: {
        tool: name,
        status,
        count: 1,
        ...clipped("subtitle", firstLine(summary.subtitle), SubtitleLength, summary.subtitle),
        path: summary.path,
        shellID: string(own, "shellID"),
        sessionID: string(own, "sessionID"),
      },
    })
  }
  const line = finished ? clipped("code", firstLine(code) ?? "", SubtitleLength, code) : { code }
  return {
    detail: {
      type: "script",
      total: calls.length,
      failed: calls.filter((call) => string(call, "status") === "error").length,
      calls: merged.slice(-ScriptCalls).map((row) => row.call),
      ...(merged.length > ScriptCalls ? { callsCut: true } : {}),
      code: line.code ?? "",
      codeCut: "codeCut" in line ? line.codeCut : undefined,
      ...(metadata.error === true ? { threw: true } : {}),
    },
  }
}

function plain({ input }: Call): Summary {
  const names = Object.keys(input).toSorted()
  const subtitle = ["pattern", "url", "query", "description", "name", "prompt"].flatMap(
    (name) => string(input, name) ?? [],
  )[0]
  return {
    path: pathOf(input),
    subtitle: subtitle ?? pathOf(input),
    detail: {
      type: "plain",
      args: names.slice(0, Arguments).map((name) => {
        const raw = input[name]
        const cut = clipped("value", typeof raw === "string" ? raw : JSON.stringify(raw), ArgumentLength)
        return { name, value: cut.value ?? "", valueCut: cut.valueCut }
      }),
      ...(names.length > Arguments ? { argsCut: true } : {}),
    },
  }
}

const app = (input: Fields, value: unknown): SessionView.ToolDetail => ({
  type: "app",
  app: JSON.parse(JSON.stringify(value)),
  input: JSON.parse(JSON.stringify(input)),
})

function failure(
  name: string,
  error: { readonly type: string; readonly message: string },
): SessionView.Tool["failure"] {
  if (error.type === "permission.rejected" || error.message === "The user declined this tool call") return "denied"
  // Stopped by a reload rather than by the user.
  if (error.type === "tool.interrupted") return "aborted"
  if (error.type !== "aborted") return "failed"
  return name === "question" ? "dismissed" : "aborted"
}

function changedFiles(metadata: Fields): SessionView.File[] {
  return list(metadata, "files").flatMap((file) => {
    const path = string(file, "file")
    if (path === undefined) return []
    const status = string(file, "status")
    return [
      {
        path,
        status: status === "added" || status === "deleted" || status === "modified" ? status : undefined,
        additions: natural(number(file, "additions")),
        deletions: natural(number(file, "deletions")),
        ...(string(file, "patch") ? { patch: true } : {}),
      },
    ]
  })
}

const isRef = Schema.is(MediaRef)

// SessionBlob writes this in place of a file whose bytes are gone.
const Unavailable = /^\[media unavailable: (?:(.*) \()?([^()\s]+\/[^()\s]+)\)?\]$/

function toolMedia(
  entry: SessionMessage.ToolStateCompleted["content"][number],
  index: number,
  known: Context["media"],
): SessionView.Media[] {
  if (entry.type === "file")
    return [
      {
        index,
        mime: entry.mime,
        name: entry.name,
        ...(entry.uri.startsWith("data:")
          ? { bytes: dataBytes(entry.uri) }
          : isRef(entry.uri)
            ? { ref: entry.uri, bytes: known?.get(SessionStored.refHash(entry.uri))?.bytes }
            : { unavailable: true }),
      },
    ]
  const gone = Unavailable.exec(entry.text)
  return gone?.[2] ? [{ index, mime: gone[2], name: gone[1], unavailable: true }] : []
}

type File = NonNullable<SessionMessage.MediaUser["files"]>[number]

/** Only a file whose bytes the message holds has its size. */
const isForeign = (file: File): file is Extract<File, { readonly uri: unknown }> & { readonly bytes?: undefined } =>
  "uri" in file && file.bytes === undefined

function attachment(file: File, index: number): SessionView.Attachment {
  const base = {
    index,
    mime: file.mime,
    name: file.name,
    source: file.source,
    description: file.description,
    mention: file.mention,
  }
  if (isForeign(file)) return { ...base, unavailable: true }
  if ("uri" in file) return { ...base, ref: file.uri, bytes: file.bytes }
  return { ...base, bytes: base64Bytes(file.data) }
}

function notice(info: SessionMessage.Synthetic | SessionMessage.System) {
  const entries = Object.entries(info.metadata ?? {})
  const short = entries.flatMap(([key, value]) =>
    typeof value === "boolean" ||
    (typeof value === "number" && Number.isFinite(value)) ||
    (typeof value === "string" && value.length <= 256)
      ? [[key, value] as const]
      : [],
  )
  return {
    description: info.description,
    bytes: Buffer.byteLength(info.text),
    ...(short.length ? { metadata: Object.fromEntries(short) } : {}),
    ...(short.length < entries.length ? { metadataCut: true as const } : {}),
  }
}

function reasoningTitle(text: string) {
  const line = firstLine(text)
  return line && (/^\*\*(.+?)\*\*/.exec(line)?.[1] ?? line)
}

const string = (fields: Fields | undefined, name: string) => {
  const value = fields?.[name]
  return typeof value === "string" && value !== "" ? value : undefined
}
const number = (fields: Fields, name: string) => {
  const value = fields[name]
  return typeof value === "number" && Number.isFinite(value) ? value : undefined
}
const boolean = (fields: Fields, name: string) => {
  const value = fields[name]
  return typeof value === "boolean" ? value : undefined
}
const list = (fields: Fields, name: string) => {
  const value = fields[name]
  return Array.isArray(value) ? value.filter(isRecord) : []
}
const natural = (value: number | undefined) =>
  value === undefined || value < 0 || value > Number.MAX_SAFE_INTEGER ? undefined : Math.floor(value)
const pathOf = (input: Fields) => string(input, "path") ?? string(input, "filePath") ?? string(input, "file_path")

const firstLine = (text: string | undefined) => text?.trimStart().split("\n", 1)[0]?.trimEnd() || undefined

function lineCount(text: string) {
  const trimmed = text.endsWith("\n") ? text.slice(0, -1) : text
  return trimmed === "" ? 0 : trimmed.split("\n").length
}

/** `{ [name]: text }`, with `[name]Cut` when it is shorter than `whole`. */
function clipped<Name extends string>(name: Name, text: string | undefined, limit: number, whole = text) {
  const short = text === undefined || text.length <= limit ? text : text.slice(0, wholeEnd(text, limit))
  const cut = short !== undefined && whole !== undefined && short !== whole.trim() && short !== whole
  return { [name]: short, ...(cut ? { [`${name}Cut`]: true } : {}) } as {
    readonly [K in Name]?: string
  } & { readonly [K in `${Name}Cut`]?: true }
}

/** The end at or before `end` that doesn't split a character stored as two code units. */
function wholeEnd(text: string, end: number) {
  const last = text.charCodeAt(end - 1)
  return last >= 0xd800 && last <= 0xdbff ? end - 1 : end
}

const base64Bytes = (data: string) =>
  Math.max(0, Math.floor((data.length * 3) / 4) - (data.endsWith("==") ? 2 : data.endsWith("=") ? 1 : 0))
const dataBytes = (uri: string) => {
  const comma = uri.indexOf(",")
  if (comma === -1) return undefined
  return uri.slice(0, comma).endsWith(";base64") ? base64Bytes(uri.slice(comma + 1)) : uri.length - comma - 1
}

/** The most one message may take, as JSON. */
const MessageBytes = 256 * 1024

const size = (value: unknown) => Buffer.byteLength(JSON.stringify(value))

/**
 * JSON for the wire. Half of a surrogate pair, which stored text can hold, becomes U+FFFD: strict parsers, such as the
 * one on iOS, refuse the whole document over it.
 */
export function json(value: unknown) {
  const text = JSON.stringify(value)
  // JSON.stringify escapes only surrogates without their other half. A match may also be text about such an escape.
  return /\\ud[89a-f]/.test(text)
    ? text.replace(/\\(?:ud[89a-f][0-9a-f]{2}|.)/g, (escape) => (/^\\ud[89a-f]/.test(escape) ? "\\ufffd" : escape))
    : text
}

const encodeMessage = Schema.encodeSync(SessionView.Message)

/**
 * The JSON of a message's summary, never larger than `limit`: its longest texts are cut, then whole summaries are left
 * out. The details still hold everything.
 */
export function encode(info: SessionMessage.MediaInfo, seq: number, context?: Context, limit = MessageBytes) {
  const serialize = (view: SessionView.Message) => {
    const text = json(encodeMessage(view))
    return { text, fits: Buffer.byteLength(text) <= limit }
  }
  const revisions = new Map<number, string>()
  const revise = (ordinal: number) => {
    const known = revisions.get(ordinal)
    if (known !== undefined) return known
    const made = revision(detailed(info, ordinal))
    revisions.set(ordinal, made)
    return made
  }
  const view = message(info, seq, context)
  const whole = serialize(view)
  if (whole.fits) return whole.text
  for (let length = Math.floor(limit / 2); length >= 256; length = Math.floor(length / 2)) {
    const cut = serialize(shorten(view, length, revise))
    if (cut.fits) return cut.text
  }
  const small = shorten(view, 256, revise)
  if (small.type !== "assistant") return serialize({ ...bare(small, revise), incomplete: true }).text
  const outlined = serialize({ ...small, content: small.content.map((part, index) => outline(part, index, revise)) })
  return outlined.fits ? outlined.text : serialize({ ...small, content: [], incomplete: true }).text
}

const shortError = <E extends SessionError.Error>(error: E, length: number): E =>
  size(error) <= length
    ? error
    : { ...error, message: error.message.slice(0, wholeEnd(error.message, 256)), response: undefined }

/** The revision of the detail at an ordinal. */
type Revise = (ordinal: number) => string

function shorten(whole: SessionView.Message, length: number, revise: Revise): SessionView.Message {
  const message =
    "error" in whole && whole.error && size(whole.error) > length
      ? { ...whole, error: shortError(whole.error, length), incomplete: true as const }
      : whole
  if (message.type === "user") return cutText(message, 0, length, revise)
  if (message.type === "shell") return { ...message, ...clip("command", message.command, length) }
  if (message.type !== "assistant") return message
  return {
    ...message,
    ...(message.retry && size(message.retry.error) > length
      ? { retry: { ...message.retry, error: shortError(message.retry.error, length) }, incomplete: true as const }
      : {}),
    content: message.content.map((part, index) => {
      if (part.type === "text") return cutText(part, index, length, revise)
      if (part.type !== "tool") return part
      if (part.detail.type === "shell" && part.detail.command.length > length)
        return {
          ...part,
          incomplete: true,
          detail: { ...part.detail, ...clip("command", part.detail.command, length) },
        }
      if (part.detail.type === "script" && part.detail.code.length > length)
        return { ...part, incomplete: true, detail: { ...part.detail, ...clip("code", part.detail.code, length) } }
      return size(part) > length ? outline(part, index, revise) : part
    }),
  }
}

/** Whole, a text needs no detail. Once cut it does. */
const cutText = <T extends SessionView.User | SessionView.AssistantText>(
  item: T,
  ordinal: number,
  length: number,
  revise: Revise,
): T =>
  item.text.length <= length
    ? item
    : { ...item, ...clip("text", item.text, length), detailRevision: item.detailRevision ?? revise(ordinal) }

/** What tells a part apart from others, for one whose summary has too much in it. */
function outline(part: SessionView.Part, ordinal: number, revise: Revise): SessionView.Part {
  if (part.type === "text") return cutText(part, ordinal, 256, revise)
  if (part.type === "reasoning") return part
  return {
    type: "tool",
    id: part.id,
    name: part.name.slice(0, wholeEnd(part.name, 256)),
    status: part.status,
    time: part.time,
    failure: part.failure,
    shellID: part.shellID,
    sessionID: part.sessionID,
    jobID: part.jobID,
    outputLines: part.outputLines,
    detail: { type: "plain", args: [] },
    detailRevision: part.detailRevision,
    incomplete: true,
  }
}

function bare(message: Exclude<SessionView.Message, SessionView.Assistant>, revise: Revise): SessionView.Message {
  if (message.type === "user")
    return {
      ...message,
      files: undefined,
      agents: undefined,
      skills: undefined,
      metadata: undefined,
      detailRevision: message.detailRevision ?? revise(0),
    }
  if (message.type === "synthetic" || message.type === "system")
    return {
      ...message,
      description: undefined,
      metadata: undefined,
      ...(message.metadata || message.metadataCut ? { metadataCut: true } : {}),
    }
  return message
}
const clip = <Name extends string>(name: Name, text: string, length: number) =>
  (text.length <= length
    ? { [name]: text }
    : { [name]: text.slice(0, wholeEnd(text, length)), [`${name}Cut`]: true }) as {
    readonly [K in Name]: string
  } & { readonly [K in `${Name}Cut`]?: true }
