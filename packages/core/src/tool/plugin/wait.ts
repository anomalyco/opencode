export * as WaitTool from "./wait.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { SessionEvent } from "@opencode/schema/session-event"
import { Clock, Context as EffectContext, Deferred, Duration, Effect, Schema, Stream } from "effect"
import { Bus } from "../../bus.js"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import type { JobList } from "../../job/list.js"
import { Session } from "../../session.js"
import type { SessionInbox } from "../../session/inbox.js"
import { ToolOutput } from "../../tool-output.js"

export const name = "wait"
/** Maximum wait window (~4.5 min, just under the 5 min prompt-cache TTL). */
export const MAX_WAIT_MS = 270_000

const INLINE_MAX_CHARS = 8_000
const INLINE_MAX_LINES = 150

/** Test hook to shorten the cap without real-time 4.5-minute sleeps. */
export const MaxWaitMs = EffectContext.Reference<number>("@opencode/WaitTool/MaxWaitMs", {
  defaultValue: () => MAX_WAIT_MS,
})

/**
 * Whether a call is offered the `wait` tool: full Code Mode, and not a subagent. Registry-level text, which cannot tell
 * a subagent apart, asks the same question without the session.
 */
export const offered = (input: { readonly fullCodeMode: boolean; readonly subagent?: boolean }) =>
  input.fullCodeMode && input.subagent !== true

/** What a tool that just started background work tells the model to do next. */
export const startedHint = (offered: boolean) =>
  offered
    ? "Keep working on other tasks, or call `wait` when you have nothing else to do."
    : "Work on other tasks, or briefly tell the user what you started and end your response."

/** Test hook that runs once the wait holds the jobs it watches, before it blocks on them. */
export const OnHolding = EffectContext.Reference<Effect.Effect<void>>("@opencode/WaitTool/OnHolding", {
  defaultValue: () => Effect.void,
})

const description =
  "Pause until a background job you started finishes. Call it only when you have no other work. It returns as soon as a job finishes, with that job's result, when a message from the user arrives, or right away if nothing is running. After about 4.5 minutes it returns with the jobs still running and how long each has run; call it again to keep waiting. A result returned here isn't sent again as a <background-result>."

export const Input = Schema.Struct({})

/** Job kinds whose notice is skipped once a wait returns the result inline. */
const INLINE_KINDS = new Set(["codemode", "shell", "image", "video"])

export const formatElapsed = (ms: number): string => {
  const sec = Math.max(0, Math.round(ms / 1_000))
  if (sec < 60) return `${sec}s`
  const min = Math.floor(sec / 60)
  const rem = sec % 60
  return rem === 0 ? `${min}m` : `${min}m ${rem}s`
}

const jobLabel = (item: JobList.Item): string => {
  if (item.kind === "codemode") return "Code Mode script"
  if (item.kind === "shell") return `shell: ${item.command.replace(/\s+/g, " ").trim().slice(0, 60)}`
  if (item.kind === "subagent")
    return `subagent (${item.agent}): ${item.description.replace(/\s+/g, " ").trim().slice(0, 60)}`
  if (item.kind === "image") return `image: ${item.path}`
  return `video: ${item.path}`
}

const isUserInboxItem = (item: Pick<SessionInbox.Info, "type">) => item.type === "user"

type PendingBackground = {
  readonly inboxID: SessionInbox.Info["id"]
  readonly jobID: string
  readonly state: string
  readonly body: string
}

const extractBackgroundBody = (text: string): string => {
  const match = /^<background-result\b[^>]*>\n?([\s\S]*?)\n?<\/background-result>$/u.exec(text.trim())
  return match ? (match[1] ?? "") : text
}

const pendingBackgroundFromInbox = (items: ReadonlyArray<SessionInbox.Info>): PendingBackground[] => {
  const out: PendingBackground[] = []
  for (const item of items) {
    if (item.type !== "synthetic") continue
    const meta = item.payload.metadata
    // A background result names the job or child session it reports, whatever wrote it. Other synthetic messages,
    // such as a user's shell command failing to start, name neither and are left in the inbox.
    const jobID =
      typeof meta?.jobID === "string" ? meta.jobID : typeof meta?.childID === "string" ? meta.childID : undefined
    if (jobID === undefined) continue
    out.push({
      inboxID: item.id,
      jobID,
      state: typeof meta?.state === "string" ? meta.state : "completed",
      body: extractBackgroundBody(item.payload.text),
    })
  }
  return out
}

const capInlineOutput = Effect.fnUntraced(function* (toolOutput: ToolOutput.Interface, text: string) {
  const lines = text.split("\n")
  if (lines.length <= INLINE_MAX_LINES && text.length <= INLINE_MAX_CHARS) return text
  const byLines = lines.slice(0, INLINE_MAX_LINES).join("\n")
  const preview = byLines.length <= INLINE_MAX_CHARS ? byLines : byLines.slice(0, INLINE_MAX_CHARS)
  const existingPath = /full output saved to ([^\s\]\)]+)/i.exec(text)?.[1]
  const savedPath =
    existingPath ??
    (yield* toolOutput
      .save(Buffer.from(text, "utf-8"), ".txt")
      .pipe(Effect.catchDefect(() => Effect.succeed(undefined))))
  const suffix = savedPath
    ? `\n\n[output truncated to preview; full output saved to ${savedPath}]`
    : "\n\n[output truncated to preview]"
  return `${preview}${suffix}`
})

const formatRunningList = (running: ReadonlyArray<JobList.Item>, now: number): string | undefined => {
  if (running.length === 0) return undefined
  const lines = running.map(
    (item) => `- ${item.id} (${jobLabel(item)}, running for ${formatElapsed(now - item.time.started)})`,
  )
  return `Still running:\n${lines.join("\n")}`
}

type FinishedEntry = {
  readonly id: string
  readonly status: string
  readonly durationMs?: number
  readonly body?: string
}

export const Plugin = {
  id: "opencode.tool.wait",
  effect: Effect.fn("WaitTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const sessions = yield* Session.Service
    const flags = yield* Flag.Service
    const bus = yield* Bus.Service
    const toolOutput = yield* ToolOutput.Service

    yield* ctx.tool
      .transform((editor) => {
        if (!flags.current().full_codemode.enabled) return
        editor.add({
          name,
          description,
          input: Input,
          output: Schema.String,
          options: { codemode: false },
          execute: (_, context) =>
            Effect.scoped(
              Effect.gen(function* () {
                const sessionID = context.sessionID
                const capMs = yield* MaxWaitMs

                // Subscribe before reading the inbox so a user message cannot arrive in the gap.
                const userArrived = yield* Deferred.make<void>()
                yield* bus.subscribe(SessionEvent.InboxEnqueued).pipe(
                  Stream.runForEach((event) => {
                    if (event.data.sessionID === sessionID && isUserInboxItem(event.data.item)) {
                      return Deferred.succeed(userArrived, undefined).pipe(Effect.asVoid)
                    }
                    return Effect.void
                  }),
                  Effect.forkScoped({ startImmediately: true }),
                )

                const listSessionJobs = jobs.backgroundJobs.pipe(
                  Effect.map((all) => all.filter((item) => item.sessionID === sessionID)),
                )
                const inboxItems = yield* sessions
                  .inbox(sessionID)
                  .pipe(Effect.orElseSucceed(() => [] as SessionInbox.Info[]))

                // A user message already queued: wake immediately without consuming background results.
                if (inboxItems.some(isUserInboxItem)) {
                  const now = yield* Clock.currentTimeMillis
                  const running = (yield* listSessionJobs).filter((item) => item.status === "running")
                  const parts = ["Wait ended early because a user message arrived."]
                  const runningText = formatRunningList(running, now)
                  if (runningText) parts.push(runningText)
                  return { output: parts.join("\n\n") }
                }

                // Results already queued for this session are returned here, and their queued copies cancelled, so
                // the same result does not arrive a second time as a <background-result> message.
                const pending = pendingBackgroundFromInbox(inboxItems)
                const pendingIds = new Set(pending.map((item) => item.jobID))
                const finished: FinishedEntry[] = []
                for (const item of pending) {
                  const cancelled = yield* sessions.cancelInbox({ sessionID, inboxID: item.inboxID }).pipe(
                    Effect.as(true),
                    Effect.catchTag("Session.InboxConflictError", () => Effect.succeed(false)),
                    Effect.catchTag("Session.NotFoundError", () => Effect.succeed(false)),
                  )
                  if (cancelled) finished.push({ id: item.jobID, status: item.state, body: item.body })
                }
                if (finished.length > 0) {
                  const now = yield* Clock.currentTimeMillis
                  const running = (yield* listSessionJobs).filter((item) => item.status === "running")
                  const text = yield* render({
                    toolOutput,
                    wokeBy: "job",
                    timeoutMs: capMs,
                    finished,
                    unclaimed: [],
                    running,
                    now,
                  })
                  return { output: text }
                }

                const watch = (yield* listSessionJobs).filter((item) => !pendingIds.has(item.id))
                // Only a kind whose own notice goes through `Job.deliver` can have its result claimed here.
                const claimable = watch.filter((item) => INLINE_KINDS.has(item.kind)).map((item) => item.id)
                const runningIds = watch.filter((item) => item.status === "running").map((item) => item.id)
                if (runningIds.length === 0) return { output: "No background jobs are currently running." }

                const onHolding = yield* OnHolding
                let wokeBy: "job" | "user_message" | "timeout" = "job"
                const waitUntil = Effect.gen(function* () {
                  // The hold is registered by the time this runs inside `collect`, before any job can deliver.
                  yield* onHolding
                  if (capMs <= 0) {
                    wokeBy = "timeout"
                    return
                  }
                  wokeBy = yield* Effect.raceFirst(
                    Effect.raceAll(runningIds.map((id) => jobs.wait({ id }))).pipe(Effect.as("job" as const)),
                    Effect.raceFirst(
                      Deferred.await(userArrived).pipe(Effect.as("user_message" as const)),
                      Effect.sleep(Duration.millis(capMs)).pipe(Effect.as("timeout" as const)),
                    ),
                  )
                })

                const collected = yield* jobs.collect(claimable, waitUntil)
                for (const item of collected) {
                  if (!item.info || !item.collected) continue
                  finished.push({
                    id: item.info.id,
                    status: item.info.status,
                    durationMs:
                      item.info.completed_at !== undefined
                        ? Math.max(0, item.info.completed_at - item.info.started_at)
                        : undefined,
                    body: item.info.output ?? item.info.error ?? "",
                  })
                }

                // A subagent's own notice carries its report, so it is never claimed, only waited on.
                const unclaimed: FinishedEntry[] = []
                for (const id of runningIds.filter((id) => !claimable.includes(id))) {
                  const info = yield* jobs.get(id)
                  if (info?.status === "running") continue
                  unclaimed.push({
                    id,
                    status: info?.status ?? "completed",
                    durationMs:
                      info?.completed_at !== undefined ? Math.max(0, info.completed_at - info.started_at) : undefined,
                  })
                }

                const now = yield* Clock.currentTimeMillis
                const running = (yield* listSessionJobs).filter((item) => item.status === "running")
                const text = yield* render({
                  toolOutput,
                  wokeBy,
                  timeoutMs: capMs,
                  finished,
                  unclaimed,
                  running,
                  now,
                })
                return { output: text }
              }),
            ),
        })
      })
      .pipe(Effect.orDie)
  }),
}

const render = Effect.fnUntraced(function* (input: {
  readonly toolOutput: ToolOutput.Interface
  readonly wokeBy: "job" | "user_message" | "timeout"
  readonly timeoutMs: number
  readonly finished: ReadonlyArray<FinishedEntry>
  readonly unclaimed: ReadonlyArray<FinishedEntry>
  readonly running: ReadonlyArray<JobList.Item>
  readonly now: number
}) {
  const sections: string[] = []

  if (input.wokeBy === "user_message") {
    sections.push("Wait ended early because a user message arrived.")
  } else if (input.wokeBy === "timeout" && input.finished.length === 0 && input.unclaimed.length === 0) {
    sections.push(`Wait timed out after ${formatElapsed(input.timeoutMs)} with no jobs finished.`)
  }

  for (const entry of input.finished) {
    const duration = entry.durationMs !== undefined ? `, took ${formatElapsed(entry.durationMs)}` : ""
    const body = entry.body?.trim() ? yield* capInlineOutput(input.toolOutput, entry.body) : "(no output)"
    sections.push(`Job ${entry.id} (${entry.status}${duration}):\n${body}`)
  }

  for (const entry of input.unclaimed) {
    const duration = entry.durationMs !== undefined ? `, took ${formatElapsed(entry.durationMs)}` : ""
    sections.push(`Job ${entry.id} (${entry.status}${duration}): its result arrives as a <background-result> message.`)
  }

  const runningText = formatRunningList(input.running, input.now)
  if (runningText) sections.push(runningText)

  if (sections.length === 0) return "No background jobs are currently running."
  return sections.join("\n\n")
})
