export * as MonitorTool from "./monitor.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Clock, Effect, Schema } from "effect"
import { BackgroundResult } from "../../session/background-result.js"
import { Job } from "../../job.js"
import { Permission } from "../../permission.js"
import { NonNegativeInt } from "../../schema.js"
import { Session } from "../../session.js"
import { Shell } from "../../shell.js"
import { ToolOutput } from "../../tool-output.js"

export const name = "monitor"

/** Poll cadence for the watched command's output. */
export const POLL_MS = 500
/** Minimum gap between two pushed event messages, so a chatty command cannot flood the session. */
export const FLUSH_MS = 1_000
const PAGE_BYTES = 262_144
const MAX_INLINE_LINES = 200
const MAX_INLINE_BYTES = 16 * 1024

export const Input = Schema.Struct({
  command: Schema.String.annotate({
    description: "The command to watch. Its stdout and stderr are watched together.",
  }),
  filter: Schema.optionalKey(Schema.String).annotate({
    description:
      "A regular expression; only matching lines are reported. Omit to report every line. The command runs to completion unless `timeout` stops it first.",
  }),
  timeout: Schema.optionalKey(NonNegativeInt).annotate({
    description: "Milliseconds until the command stops. It runs until it exits without this.",
  }),
})

/**
 * Folds paged output into complete lines: appends every line the filter accepts to `matched` and returns the trailing
 * partial line to keep buffered. Pure so the watch loop's line handling is unit-testable.
 */
export const foldLines = (
  buffer: string,
  text: string,
  filter: RegExp | undefined,
  matched: Array<string>,
): string => {
  const lines = (buffer + text).split("\n")
  const partial = lines.pop() ?? ""
  for (const line of lines) if (filter === undefined || filter.test(line)) matched.push(line)
  return partial
}

/** Caps the final result inline; `over` says the full text was saved elsewhere. */
export const capMatches = (matched: ReadonlyArray<string>) => {
  const text = matched.join("\n")
  if (matched.length <= MAX_INLINE_LINES && text.length <= MAX_INLINE_BYTES) return { text, over: false }
  const lines = text.split("\n")
  let kept = lines.slice(0, MAX_INLINE_LINES).join("\n")
  while (kept.length > MAX_INLINE_BYTES && lines.length > 1) {
    lines.pop()
    kept = lines.join("\n")
  }
  if (kept.length > MAX_INLINE_BYTES) kept = kept.slice(0, MAX_INLINE_BYTES)
  return { text: kept, over: true }
}

export const Plugin = {
  id: "opencode.tool.monitor",
  effect: Effect.fn("MonitorTool.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const jobs = yield* Job.Service
    const shells = yield* Shell.Service
    const permission = yield* Permission.Service
    const toolOutput = yield* ToolOutput.Service

    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name,
          description:
            "Start a command in the background and watch its output. Every line matching `filter` arrives as a <monitor-events> message while the command runs, and the full result arrives when it exits, so you are notified instead of polling. Use it to watch a long-running command for specific events: a test suite's failures, a dev server's ready line, a build's errors. Cancel with the `cancel` tool.",
          input: Input,
          output: Schema.String,
          options: { codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              let filter: RegExp | undefined
              if (input.filter !== undefined) {
                try {
                  filter = new RegExp(input.filter)
                } catch {
                  return yield* new ToolFailure({
                    message: `Invalid filter regular expression: ${input.filter}`,
                  })
                }
              }
              yield* permission
                .assert({ action: name, resources: ["*"], save: ["*"], ...Permission.invocation(context) })
                .pipe(
                  Effect.mapError((error) => new ToolFailure({ message: "Unable to start the monitor", error })),
                )
              const info = yield* shells
                .create({
                  command: input.command,
                  timeout: input.timeout ?? 0,
                  metadata: { sessionID: context.sessionID, source: name },
                })
                .pipe(
                  Effect.mapError((error) => new ToolFailure({ message: "Unable to start the monitor", error })),
                )
              const sessionID = context.sessionID
              const shellID = info.id
              const matched: Array<string> = []
              let cursor = 0
              let buffer = ""
              let pushed = 0

              const send = (lines: ReadonlyArray<string>, state: "running" | "final") =>
                sessions
                  .synthetic({
                    sessionID,
                    description: input.command,
                    text:
                      state === "final"
                        ? BackgroundResult.render(`kind="monitor" jobID="${shellID}" state="${state}"`, lines.join("\n"))
                        : `<monitor-events jobID="${shellID}" state="${state}">\n${lines.join("\n")}\n</monitor-events>`,
                    metadata: { source: name, monitorID: shellID },
                  })
                  .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void), Effect.ignore)

              const run = Effect.gen(function* () {
                let lastFlush = yield* Clock.currentTimeMillis
                let status = "running"
                for (;;) {
                  const page = yield* shells.output(shellID, { cursor, limit: PAGE_BYTES })
                  cursor = page.cursor
                  buffer = foldLines(buffer, page.output, filter, matched)
                  const current = yield* shells.get(shellID)
                  if (current.status !== "running") {
                    status = current.status
                    if (buffer !== "" && (filter === undefined || filter.test(buffer))) matched.push(buffer)
                    buffer = ""
                    break
                  }
                  const now = yield* Clock.currentTimeMillis
                  if (matched.length > pushed && now - lastFlush >= FLUSH_MS) {
                    const batch = matched.slice(pushed)
                    pushed = matched.length
                    yield* send(batch, "running")
                    lastFlush = now
                  }
                  yield* Effect.sleep(POLL_MS)
                }
                const tail = matched.slice(pushed)
                if (tail.length > 0) yield* send(tail, "final")
                const capped = capMatches(matched)
                let text = `Monitor ${shellID} finished (${status}). Matched ${matched.length} line(s).\n${capped.text || "(no matching lines)"}`
                if (capped.over) {
                  const saved = yield* toolOutput
                    .save(Buffer.from(matched.join("\n"), "utf-8"), ".txt")
                    .pipe(Effect.catchDefect(() => Effect.succeed<string | undefined>(undefined)))
                  if (saved !== undefined) text += `\n\n[full output saved to ${saved}]`
                }
                return text
              })

              yield* jobs.start({
                id: shellID,
                type: name,
                title: input.command,
                metadata: { sessionID, shellID },
                recovery: { kind: "shell", sessionID, shellID, command: input.command },
                background: true,
                run,
                // Cancelling the job stops the command, keeping it and its output file.
                cancel: shells.stop(shellID, "killed").pipe(Effect.ignore),
              })

              return {
                output:
                  `Watching \`${input.command}\` as job ${shellID}` +
                  (filter === undefined ? "." : ` for lines matching /${input.filter}/.`) +
                  ` Matching lines arrive as <monitor-events> messages while it runs; the full result arrives when it exits. Call \`wait\` to block on it, or \`cancel\` with ids: ["${shellID}"] to stop it.`,
              }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}