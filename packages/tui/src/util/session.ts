import type { JobInfo, ModelInfo, SessionMessageInfo } from "@opencode/client"
import { lastAssistantWithUsage } from "@opencode/client/solid"
import { SessionTurn } from "@opencode/util/session-turn"
import { Locale } from "./locale"

type SessionNode = {
  id: string
  parentID?: string | null
}

export function sessionFamily<T extends SessionNode>(sessions: readonly T[], sessionID: string) {
  const byID = new Map(sessions.map((session) => [session.id, session]))
  const current = byID.get(sessionID)
  if (!current) return []

  const children = new Map<string, T[]>()
  sessions.forEach((session) => {
    if (!session.parentID) return
    const group = children.get(session.parentID)
    if (group) group.push(session)
    else children.set(session.parentID, [session])
  })

  function root(session: T): T {
    const parent = session.parentID ? byID.get(session.parentID) : undefined
    return parent ? root(parent) : session
  }

  function walk(parentID: string, ancestors: boolean[]): Array<{ session: T; prefix: string }> {
    const group = children.get(parentID) ?? []
    return group.flatMap((session, index) => {
      const last = index === group.length - 1
      const prefix =
        ancestors.length === 0
          ? ""
          : ancestors
              .slice(1)
              .map((ancestor) => (ancestor ? "   " : "│  "))
              .join("") + (last ? "└─ " : "├─ ")
      return [{ session, prefix }, ...walk(session.id, [...ancestors, last])]
    })
  }

  return walk(root(current).id, [])
}

export function contextUsage(
  messages: ReadonlyArray<SessionMessageInfo>,
  models: ReadonlyArray<ModelInfo> | undefined,
  boundary?: string,
) {
  const last = lastAssistantWithUsage(messages, boundary)
  if (!last) return
  const tokens =
    last.tokens.input + last.tokens.output + last.tokens.reasoning + last.tokens.cache.read + last.tokens.cache.write
  if (tokens <= 0) return
  const model = models?.find((model) => model.providerID === last.model.providerID && model.id === last.model.id)
  const promptTokens =
    Math.max(0, last.tokens.input) + Math.max(0, last.tokens.cache.read) + Math.max(0, last.tokens.cache.write)
  const hasCacheSupport =
    last.tokens.cache.read > 0 ||
    last.tokens.cache.write > 0 ||
    messages.some(
      (message) =>
        message.type === "assistant" && ((message.tokens?.cache.read ?? 0) > 0 || (message.tokens?.cache.write ?? 0) > 0),
    ) ||
    Boolean(model?.cost?.some((tier) => tier.cache.read > 0 || tier.cache.write > 0))
  const cacheHitPercent = hasCacheSupport ? SessionTurn.cacheHitPercent(last.tokens) : undefined
  return {
    tokens,
    percent: model?.limit.context ? Math.round((tokens / model.limit.context) * 100) : undefined,
    promptTokens,
    cacheRead: Math.max(0, last.tokens.cache.read),
    cacheHitPercent,
    coldStart: hasCacheSupport && promptTokens > 0 && last.tokens.cache.read <= 0,
  }
}

export function formatContextUsage(tokens: number, percent?: number) {
  const value = Locale.number(tokens)
  return percent === undefined ? value : `${value} (${percent}%)`
}

// Running jobs in a session's tree. A subagent job belongs to the child it runs.
export function ownedJobs(jobs: readonly JobInfo[], sessionID: string, parentID: (id: string) => string | undefined) {
  return jobs.filter((job) => {
    const seen = new Set<string>()
    let current: string | undefined = job.kind === "subagent" ? job.childSessionID : job.sessionID
    while (current && !seen.has(current)) {
      if (current === sessionID) return true
      seen.add(current)
      // A subagent job runs in the direct child of the session that started it.
      current =
        parentID(current) ?? (job.kind === "subagent" && current === job.childSessionID ? job.sessionID : undefined)
    }
    return false
  })
}

const INPUT_BLOCK_OPENER = /^\s*\/\/\s*@input:\s*[A-Za-z_$][\w$]*\s*<<\s*(['"]?)([A-Za-z_$][\w$]*)\1\s*$/
const PREAMBLE_BUILTINS = new Set([
  "export",
  "unset",
  "set",
  "shopt",
  "local",
  "declare",
  "typeset",
  "readonly",
  "cd",
  "pushd",
  "popd",
  "source",
  ".",
  "umask",
  "ulimit",
  "alias",
  "true",
  ":",
])

function truncateTitle(text: string, max: number) {
  if (text.length <= max) return text
  return `${text.slice(0, max - 1)}…`
}

function stripInputBlocks(source: string) {
  const lines = source.split("\n").map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line))
  const out: string[] = []
  let started = false
  for (let i = 0; i < lines.length; i++) {
    const match = INPUT_BLOCK_OPENER.exec(lines[i])
    if (match) {
      const close = lines.findIndex((line, at) => at > i && line === match[2])
      if (close !== -1) {
        i = close
        continue
      }
      if (!started) continue
    }
    if (lines[i].trim() !== "") started = true
    out.push(lines[i])
  }
  return out.join("\n")
}

function skipQuoted(text: string, start: number) {
  const quote = text[start]
  for (let i = start + 1; i < text.length; i++) {
    if (text[i] === "\\") {
      i++
      continue
    }
    if (text[i] === quote) return i + 1
  }
  return text.length
}

function readProperty(text: string, start: number): [string, number] | undefined {
  let i = start
  while (i < text.length && /\s/.test(text[i])) i++
  if (text[i] === ".") {
    i++
    while (i < text.length && /\s/.test(text[i])) i++
    const match = /^[A-Za-z_$][\w$]*/.exec(text.slice(i))
    return match ? [match[0], i + match[0].length] : undefined
  }
  if (text[i] === "[") {
    i++
    while (i < text.length && /\s/.test(text[i])) i++
    const quote = text[i]
    if (quote !== "'" && quote !== '"') return undefined
    i++
    const begin = i
    while (i < text.length && text[i] !== quote && text[i] !== "\\" && text[i] !== "\n") i++
    if (text[i] !== quote || i === begin) return undefined
    const name = text.slice(begin, i)
    i++
    while (i < text.length && /\s/.test(text[i])) i++
    return text[i] === "]" ? [name, i + 1] : undefined
  }
  return undefined
}

function nextNonWs(text: string, start: number) {
  let i = start
  while (i < text.length && /\s/.test(text[i])) i++
  return text[i]
}

function summarizeScriptCalls(body: string) {
  const names: string[] = []
  let total = 0
  for (let i = 0; i < body.length; ) {
    const ch = body[i]
    if (ch === "'" || ch === '"' || ch === "`") {
      i = skipQuoted(body, i)
      continue
    }
    if (body.startsWith("//", i)) {
      const nl = body.indexOf("\n", i + 2)
      i = nl === -1 ? body.length : nl + 1
      continue
    }
    if (body.startsWith("/*", i)) {
      const end = body.indexOf("*/", i + 2)
      i = end === -1 ? body.length : end + 2
      continue
    }
    const match = /^[A-Za-z_$][\w$]*/.exec(body.slice(i))
    if (!match) {
      i++
      continue
    }
    const prev = i > 0 ? body[i - 1] : undefined
    const ident = match[0]
    const afterIdent = i + ident.length
    if (prev && /[A-Za-z0-9_$.]/.test(prev)) {
      i = afterIdent
      continue
    }
    let called: string | undefined
    let cursor = afterIdent
    if (ident === "tools") {
      const parts: string[] = []
      for (let step = 0; step < 2; step++) {
        const prop = readProperty(body, cursor)
        if (!prop) break
        parts.push(prop[0])
        cursor = prop[1]
      }
      if (parts.length > 0 && nextNonWs(body, cursor) === "(") called = parts.join(".")
    } else if (ident === "agent") {
      const prop = readProperty(body, cursor)
      const after = prop ? prop[1] : cursor
      if (nextNonWs(body, after) === "(") {
        called = "agent"
        cursor = after
      }
    } else if ((ident === "llm" || ident === "fetch") && nextNonWs(body, cursor) === "(") {
      called = ident
    } else if (ident === "Bun") {
      const prop = readProperty(body, cursor)
      if (prop && (prop[0] === "spawn" || prop[0] === "write" || prop[0] === "file") && nextNonWs(body, prop[1]) === "(") {
        called = `Bun.${prop[0]}`
        cursor = prop[1]
      }
    }
    if (called) {
      total++
      if (!names.includes(called)) names.push(called)
      i = cursor
    } else {
      i = afterIdent
    }
  }
  if (total === 0) return undefined
  if (total === 1) return names[0]
  const head = names.slice(0, 3).join(" · ")
  return names.length > 3 ? `${head} +${names.length - 3} (${total} calls)` : `${head} (${total} calls)`
}

function firstMeaningfulCodeLine(body: string) {
  let inBlock = false
  for (const raw of body.split("\n")) {
    let s = raw.trim()
    while (true) {
      if (inBlock) {
        const end = s.indexOf("*/")
        if (end === -1) {
          s = ""
          break
        }
        s = s.slice(end + 2).trimStart()
        inBlock = false
        continue
      }
      if (s.startsWith("/*")) {
        const end = s.indexOf("*/", 2)
        if (end === -1) {
          inBlock = true
          s = ""
          break
        }
        s = s.slice(end + 2).trimStart()
        continue
      }
      break
    }
    if (!s || s.startsWith("//")) continue
    if (s === "'use strict';" || s === '"use strict";' || s === "'use strict'" || s === '"use strict"') continue
    if (s.startsWith("import ") || s.startsWith("import{")) continue
    return s
  }
  return undefined
}

export function scriptCodeLabel(code: string) {
  const body = stripInputBlocks(code)
  const summary = summarizeScriptCalls(body) ?? firstMeaningfulCodeLine(body)
  return summary ? truncateTitle(summary, 120) : undefined
}

function unwrapShellWrapper(command: string) {
  const trimmed = command.trim()
  const match = /^(?:bash|sh|zsh)\s+(?:-lc|-cl|-c)\s+([\s\S]+)$/.exec(trimmed)
  if (!match) return trimmed
  const inner = match[1].trim()
  if (inner.length < 2) return trimmed
  const quote = inner[0]
  if ((quote !== "'" && quote !== '"') || inner.at(-1) !== quote) return trimmed
  return skipQuoted(inner, 0) === inner.length ? inner.slice(1, -1) : trimmed
}

function stripShellHeredocs(command: string) {
  if (!command.includes("<<")) return command
  const out: string[] = []
  let tag: string | undefined
  for (const raw of command.split("\n")) {
    const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw
    if (tag !== undefined) {
      if (line.trim() === tag) tag = undefined
      continue
    }
    out.push(line)
    tag = findShellHeredocTag(line)
  }
  return out.join("\n")
}

function findShellHeredocTag(line: string) {
  for (let i = 0; i < line.length; ) {
    if (line[i] === "'" || line[i] === '"') {
      i = skipQuoted(line, i)
      continue
    }
    if (line[i] === "<" && line[i + 1] === "<") {
      if (line[i + 2] === "<") {
        i += 3
        continue
      }
      i += 2
      if (line[i] === "-") i++
      while (i < line.length && /[ \t]/.test(line[i])) i++
      if (line[i] === "'" || line[i] === '"') i++
      const match = /^[A-Za-z0-9_-]+/.exec(line.slice(i))
      if (match) return match[0]
    }
    i++
  }
  return undefined
}

function splitShellStatements(line: string) {
  const out: Array<[number, number]> = []
  let start = 0
  let quote: string | undefined
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]
    if (quote) {
      if (quote !== "'" && ch === "\\") {
        i++
        continue
      }
      if (ch === quote) quote = undefined
      continue
    }
    if (ch === "\\") {
      i++
      continue
    }
    if (ch === "'" || ch === '"' || ch === "`") {
      quote = ch
      continue
    }
    if (ch === ";") {
      out.push([start, i])
      start = i + 1
    } else if ((ch === "&" && line[i + 1] === "&") || (ch === "|" && line[i + 1] === "|")) {
      out.push([start, i])
      i++
      start = i + 1
    }
  }
  out.push([start, line.length])
  return out
}

function stripEnvAssignments(statement: string) {
  let s = statement.trimStart()
  while (true) {
    const match = /^[A-Za-z_][A-Za-z0-9_]*=/.exec(s)
    if (!match) return s
    let i = match[0].length
    while (i < s.length && !/\s/.test(s[i])) {
      if (s[i] === "'" || s[i] === '"') i = skipQuoted(s, i)
      else if (s[i] === "\\") i += 2
      else i++
    }
    s = s.slice(i).trimStart()
  }
}

function firstMeaningfulShellStatement(line: string) {
  for (const [start, end] of splitShellStatements(line)) {
    const raw = line.slice(start, end)
    const leading = raw.length - raw.trimStart().length
    const trimmed = raw.trim()
    if (!trimmed || trimmed.startsWith("#")) continue
    const stripped = stripEnvAssignments(trimmed)
    if (!stripped) continue
    const head = stripped.split(/\s+/, 1)[0]
    if (PREAMBLE_BUILTINS.has(head)) continue
    const envOffset = trimmed.length - stripped.length
    const collapsed = line.slice(start + leading + envOffset).replace(/\s+/g, " ").trim()
    if (collapsed) return truncateTitle(collapsed, 160)
  }
  return undefined
}

export function shellLabel(command: string) {
  const cleaned = stripShellHeredocs(unwrapShellWrapper(command))
  const buf: string[] = []
  let inCont = false
  for (const raw of cleaned.split("\n")) {
    const trimmed = raw.trim()
    if (!inCont && (!trimmed || trimmed.startsWith("#"))) continue
    if (trimmed.endsWith("\\")) {
      buf.push(trimmed.slice(0, -1).trimEnd())
      inCont = true
      continue
    }
    buf.push(trimmed)
    inCont = false
    const found = firstMeaningfulShellStatement(buf.join(" "))
    if (found) return found
    buf.length = 0
  }
  if (buf.length > 0) {
    const found = firstMeaningfulShellStatement(buf.join(" "))
    if (found) return found
  }
  return "Shell"
}

// A script moved to the background ends its execute call with the job's id; summarize its code while skipping @input blocks and boilerplate.
export function scriptLabel(messages: readonly SessionMessageInfo[], job: JobInfo) {
  const code = messages
    .flatMap((message) => (message.type === "assistant" ? message.content : []))
    .flatMap((part) =>
      part.type === "tool" &&
      part.name === "execute" &&
      part.state.status === "completed" &&
      part.state.metadata?.jobID === job.id &&
      typeof part.state.input.code === "string"
        ? [part.state.input.code]
        : [],
    )
    .at(-1)
  const label = code ? scriptCodeLabel(code) : undefined
  const title = job.title?.trim()
  return label ?? (title && title !== "Code Mode script" ? title : undefined) ?? "Script"
}

type ListedJob = Extract<JobInfo, { kind: "codemode" | "image" | "video" }>

// Subagents and shells have their own tabs.
export function listedJobs(jobs: readonly JobInfo[], sessionID: string) {
  return jobs.filter(
    (job): job is ListedJob =>
      job.sessionID === sessionID && (job.kind === "codemode" || job.kind === "image" || job.kind === "video"),
  )
}

// What a listed job's row says: what it is, what it runs or the file it makes, and the model when the job names one.
export function jobLabel(messages: readonly SessionMessageInfo[], job: ListedJob) {
  if (job.kind === "codemode") return { kind: "Script", title: scriptLabel(messages, job) }
  // The path may come from another machine, so either separator ends the directory.
  const title = job.path.split(/[\\/]/).at(-1) || job.path
  if (job.kind === "image") return { kind: "Image", title, detail: job.model }
  return { kind: "Video", title }
}

// A job's progress as its row shows it: the share done when the job reports one, else the step it names.
export function jobProgress(progress: JobInfo["progress"]) {
  if (progress?.progress === undefined) return progress?.message ?? progress?.phase
  const share = progress.total ? progress.progress / progress.total : progress.progress
  return `${Math.round(Math.min(1, Math.max(0, share)) * 100)}%`
}
