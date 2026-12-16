export * as WaitTool from "./wait.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { SessionEvent } from "@opencode/schema/session-event"
import { Clock, Context as EffectContext, Deferred, Duration, Effect, Schema, Stream } from "effect"
import { Bus } from "../../bus.js"
import { Flag } from "../../flag.js"
import { waitOffered } from "../wait-guidance.js"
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

/** Test hook that runs once the wait holds the jobs it watches, before it blocks on them. */
export const OnHolding = EffectContext.Reference<Effect.Effect<void>>("@opencode/WaitTool/OnHolding", {
  defaultValue: () => Effect.void,
})

const description =
  "Pause until a background job you started finishes. Call it only when you have no other work. It returns as soon as a job finishes, with that job's result, when a user message or automation arrives, or right away if nothing is running. After about 4.5 minutes it returns with the jobs still running and how long each has run; call it again to keep waiting. A result returned here isn't sent again as a <background-result>."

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

type Steer = "user_message" | "automation"
type WakeReason = "job" | Steer | "timeout"

function interrupt(items: readonly SessionInbox.Item[]): Steer | undefined {
  for (const item of items) {
    if (item.delivery !== "steer") continue
    if (item.type === "user") return "user_message"
    if (item.type === "synthetic" && item.payload.metadata?.source === "automation") return "automation"
  }
}

const extractBackgroundBody = (text: string): string => {
  const match = /^<background-result\b[^>]*>\n?([\s\S]*?)\n?<\/background-result>$/u.exec(text.trim())
  return match ? (match[1] ?? "") : text
}

const shellOutputLength = (kind: unknown, meta?: Record<string, unknown>) =>
  kind === "shell" && typeof meta?.outputLength === "number" ? meta.outputLength : undefined

const capInlineOutput = Effect.fnUntraced(function* (
  toolOutput: ToolOutput.Interface,
  text: string,
  outputLength?: number,
) {
  const lines = text.split("\n")
  if (lines.length <= INLINE_MAX_LINES && text.length <= INLINE_MAX_CHARS) return text
  // Keep the shell's whole notice after the marker. If the notice itself is
  // oversized (a daemon error can span many paragraphs), cap the body as usual.
  const tail = outputLength !== undefined && text.startsWith("\n\n", outputLength) ? text.slice(outputLength) : ""
  const extra = tail.split("\n").length - 1
  const keep = tail.length <= INLINE_MAX_CHARS && extra < INLINE_MAX_LINES
  const notice = keep ? tail : ""
  const preview = lines
    .slice(0, INLINE_MAX_LINES - (keep ? extra : 0))
    .join("\n")
    .slice(0, INLINE_MAX_CHARS - notice.length)
  const existingPath = /full output saved to ([^\s\]\)]+)/i.exec(text)?.[1]
  const savedPath =
    existingPath ??
    (yield* toolOutput
      .save(Buffer.from(text, "utf-8"), ".txt")
      .pipe(Effect.catchDefect(() => Effect.succeed(undefined))))
  const suffix = savedPath
    ? `\n\n[output truncated to preview; full output saved to ${savedPath}]`
    : "\n\n[output truncated to preview]"
  return `${preview}${suffix}${notice}`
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
  readonly outputLength?: number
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
        if (!waitOffered(flags)) return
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

                // Subscribe before reading the inbox so a steer cannot arrive in the gap.
                const arrived = yield* Deferred.make<Steer>()
                const readInbox = sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => [] as SessionInbox.Info[]))
                yield* bus.subscribe([SessionEvent.InboxEnqueued, SessionEvent.InboxDeliveryChanged]).pipe(
                  Stream.runForEach(
                    Effect.fnUntraced(function* (event) {
                      if (event.data.sessionID !== sessionID) return
                      // Delivery changes carry no payload, so check the promoted inbox items.
                      if (event.type === SessionEvent.InboxDeliveryChanged.type && event.data.delivery !== "steer")
                        return
                      const reason = interrupt(
                        event.type === SessionEvent.InboxEnqueued.type ? [event.data.item] : yield* readInbox,
                      )
                      if (reason) yield* Deferred.succeed(arrived, reason)
                    }),
                  ),
                  Effect.forkScoped({ startImmediately: true }),
                )

                const listSessionJobs = jobs.backgroundJobs.pipe(
                  Effect.map((all) => all.filter((item) => item.sessionID === sessionID)),
                )
                const respond = (
                  wokeBy: WakeReason,
                  finished: ReadonlyArray<FinishedEntry> = [],
                  unclaimed: ReadonlyArray<FinishedEntry> = [],
                ) =>
                  Effect.gen(function* () {
                    const now = yield* Clock.currentTimeMillis
                    const running = (yield* listSessionJobs).filter((item) => item.status === "running")
                    return {
                      output: yield* render({
                        toolOutput,
                        wokeBy,
                        timeoutMs: capMs,
                        finished,
                        unclaimed,
                        running,
                        now,
                      }),
                    }
                  })
                const inboxItems = yield* readInbox

                // Queued prompts stay parked until idle, so waking for one would interrupt every subsequent wait.
                const reason = interrupt(inboxItems)
                if (reason) return yield* respond(reason)

                // Results already queued for this session are returned here, and their queued copies cancelled, so
                // the same result does not arrive a second time as a <background-result> message.
                const pendingIds = new Set<string>()
                const finished: FinishedEntry[] = []
                for (const item of inboxItems) {
                  if (item.type !== "synthetic") continue
                  const meta = item.payload.metadata
                  // A background result names the job or child session it reports, whatever wrote it. Other synthetic
                  // messages, such as a user's shell command failing to start, name neither and are left in the inbox.
                  const jobID =
                    typeof meta?.jobID === "string"
                      ? meta.jobID
                      : typeof meta?.childID === "string"
                        ? meta.childID
                        : undefined
                  if (jobID === undefined) continue
                  pendingIds.add(jobID)
                  const cancelled = yield* sessions.cancelInbox({ sessionID, inboxID: item.id }).pipe(
                    Effect.as(true),
                    Effect.catchTag("Session.InboxConflictError", () => Effect.succeed(false)),
                    Effect.catchTag("Session.NotFoundError", () => Effect.succeed(false)),
                  )
                  if (cancelled) {
                    finished.push({
                      id: jobID,
                      status: typeof meta?.state === "string" ? meta.state : "completed",
                      body: extractBackgroundBody(item.payload.text),
                      outputLength: shellOutputLength(meta?.source, meta),
                    })
                  }
                }
                if (finished.length > 0) return yield* respond("job", finished)

                const watch = (yield* listSessionJobs).filter((item) => !pendingIds.has(item.id))
                // Only a kind whose own notice goes through `Job.deliver` can have its result claimed here.
                const claimable = watch.filter((item) => INLINE_KINDS.has(item.kind)).map((item) => item.id)
                const runningIds = watch.filter((item) => item.status === "running").map((item) => item.id)
                if (runningIds.length === 0) return { output: "No background jobs are currently running." }

                const onHolding = yield* OnHolding
                let wokeBy: WakeReason = "job"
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
                      Deferred.await(arrived),
                      Effect.sleep(Duration.millis(capMs)).pipe(Effect.as("timeout" as const)),
                    ),
                  )
                })

                for (const info of yield* jobs.collect(claimable, waitUntil)) {
                  finished.push({
                    id: info.id,
                    status: info.status,
                    durationMs:
                      info.completed_at !== undefined ? Math.max(0, info.completed_at - info.started_at) : undefined,
                    body: info.output ?? info.error ?? "",
                    outputLength: shellOutputLength(info.type, info.metadata),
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

                return yield* respond(wokeBy, finished, unclaimed)
              }),
            ),
        })
      })
      .pipe(Effect.orDie)
  }),
}

const render = Effect.fnUntraced(function* (input: {
  readonly toolOutput: ToolOutput.Interface
  readonly wokeBy: WakeReason
  readonly timeoutMs: number
  readonly finished: ReadonlyArray<FinishedEntry>
  readonly unclaimed: ReadonlyArray<FinishedEntry>
  readonly running: ReadonlyArray<JobList.Item>
  readonly now: number
}) {
  const sections: string[] = []

  if (input.wokeBy === "user_message") {
    sections.push("Wait ended early because a user message arrived.")
  } else if (input.wokeBy === "automation") {
    sections.push("Wait ended early because an automation arrived.")
  } else if (input.wokeBy === "timeout" && input.finished.length === 0 && input.unclaimed.length === 0) {
    sections.push(`Wait timed out after ${formatElapsed(input.timeoutMs)} with no jobs finished.`)
  }

  for (const entry of input.finished) {
    const duration = entry.durationMs !== undefined ? `, took ${formatElapsed(entry.durationMs)}` : ""
    const body = entry.body?.trim()
      ? yield* capInlineOutput(input.toolOutput, entry.body, entry.outputLength)
      : "(no output)"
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
