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

// The viewed session plus descendants. Ancestors and siblings stay out so a
// subagent view does not inherit the parent's blockers, but its own requests
// remain visible and auto-acceptable.
export function sessionTreeIDs<T extends SessionNode>(sessions: readonly T[], sessionID: string) {
  const children = new Map<string, string[]>()
  for (const session of sessions) {
    if (!session.parentID) continue
    const list = children.get(session.parentID)
    if (list) {
      list.push(session.id)
      continue
    }
    children.set(session.parentID, [session.id])
  }

  const ids = [sessionID]
  const seen = new Set([sessionID])
  for (const id of ids) {
    for (const child of children.get(id) ?? []) {
      if (seen.has(child)) continue
      seen.add(child)
      ids.push(child)
    }
  }
  return ids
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

// A script moved to the background ends its execute call with the job's id; its first line of code names it.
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
  const line = code
    ?.split("\n")
    .map((item) => item.trim())
    .find((item) => item.length > 0)
  return line ?? job.title ?? "Script"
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
