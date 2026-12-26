export * as DoomLoopPlugin from "./doom-loop.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Session } from "@opencode/schema/session"
import type { SessionEvent } from "@opencode/schema/session-event"
import { Cause, Effect, Exit, Option, Scope, Stream } from "effect"
import { Tool } from "../tool.js"
import { DoomLoopDetector } from "./doom-loop/detector.js"
import { DoomLoopFold } from "./doom-loop/fold.js"

// Session state is rebuilt lazily from durable history on first tool-hook touch (fold), so a
// process restart continues A/C streaks instead of silently zeroing them. The one fact history
// cannot rebuild is a tripped circuit breaker (B's streak restarts at zero), so it is persisted
// in plugin KV and re-armed only by a real user message.
//
// Because every entry can be re-folded, the sessions map is a pure cache: past
// MAX_TRACKED_SESSIONS the least recently touched entry is dropped and re-folded on its next
// touch. Every eviction loss is miss-direction — bStreak restarts at zero exactly as after a
// restart, and calls accounted since the last durable write replay short. The breaker survives
// in KV, and an executing session touches the map on every hook, so the LRU tail is always a
// session no hook is touching.

const DEFAULT_MAX_TRACKED_SESSIONS = 64
const DEFAULT_MAX_TRACKED_INBOX = 1_024

type Tracked =
  | SessionEvent.Deleted
  | SessionEvent.InboxEnqueued
  | SessionEvent.InboxDelivered
  | SessionEvent.InboxCancelled
  | SessionEvent.Step.Ended
  | SessionEvent.Compaction.Ended
  | SessionEvent.Execution.Succeeded
  | SessionEvent.Execution.Failed
  | SessionEvent.Execution.Interrupted

interface Entry {
  state: DoomLoopDetector.SessionState
}

const circuitKey = (sessionID: Session.ID) => `circuit:${sessionID}`
const permissionMetadata = { source: "opencode.doom.loop" } as const

// Structured, non-sensitive facts only: never copy raw tool arguments into permission metadata
// or Permission.Event.Asked. Clients that display the call target read it locally via `source`.
const promptMetadata = (input: {
  signal: "a" | "b" | "c" | "guard" | "unobserved" | "circuit"
  tool: string
  count: number
  aStreak?: number
}) => ({
  ...permissionMetadata,
  signal: input.signal,
  tool: input.tool,
  count: input.count,
  ...(input.aStreak === undefined ? {} : { aStreak: input.aStreak }),
})

const tagOf = (value: unknown): string | undefined =>
  typeof value === "object" && value !== null && "_tag" in value
    ? typeof (value as { _tag: unknown })._tag === "string"
      ? (value as { _tag: string })._tag
      : undefined
    : undefined

// Typed permission failures carry free text (CorrectedError.feedback, host reasons), so log only
// a tag. Plain defects have no typed error and may include the cause for diagnosis.
const typedErrorTag = (error: unknown): string => {
  const inner = error instanceof Tool.Error ? tagOf(error.error) : undefined
  return inner ?? tagOf(error) ?? (error instanceof Error ? "Error" : typeof error)
}

const failureLogFields = (error: unknown, cause: Cause.Cause<unknown>) =>
  error === undefined ? { cause: Cause.pretty(cause) } : { error: typedErrorTag(error) }

// Factory-injected cap: tests construct a plugin with a small cap instead of mutating shared state.
export function makePlugin(options?: { maxTrackedSessions?: number; maxTrackedInbox?: number }) {
  const cap = options?.maxTrackedSessions ?? DEFAULT_MAX_TRACKED_SESSIONS
  const inboxCap = options?.maxTrackedInbox ?? DEFAULT_MAX_TRACKED_INBOX

  return define({
    id: "opencode.doom.loop",
    effect: Effect.fn(function* (ctx) {
    const scope = yield* Scope.Scope
    const sessions = new Map<Session.ID, Promise<Entry>>()
    const pendingInbox = new Map<string, { sessionID: Session.ID; isUser: boolean }>()

    const folded = (sessionID: Session.ID): Promise<Entry> =>
      Effect.runPromise(
        Effect.gen(function* () {
          const entry: Entry = { state: DoomLoopDetector.state() }
          const messages = yield* ctx.session.context({ sessionID })
          DoomLoopFold.fold(entry.state, messages)
          if ((yield* ctx.storage.get(circuitKey(sessionID))) === true) entry.state.circuitBroken = true
          return entry
        }).pipe(
          // A history or KV read failure must not fail the tool call: fall back to a fresh state
          // (the pre-fold behavior) rather than dropping detection entirely. Never silently —
          // this restarts the session's A/C/circuit state, so warn with the cause. catchCause
          // also covers defects thrown by the fold, which the old Promise.catch swallowed.
          Effect.catchCause((cause) =>
            Effect.logWarning(
              "doom-loop detector: failed to restore session state; continuing with a fresh state",
              { sessionID, cause: Cause.pretty(cause) },
            ).pipe(Effect.as<Entry>({ state: DoomLoopDetector.state() })),
          ),
        ),
      )

    // The promise enters the map synchronously so concurrent first touches share one fold.
    const session = (sessionID: Session.ID) => {
      const existing = sessions.get(sessionID)
      if (existing) {
        // LRU touch: Map.set on an existing key does not reorder, so reinsert at the tail.
        sessions.delete(sessionID)
        sessions.set(sessionID, existing)
        return existing
      }
      const created = folded(sessionID)
      sessions.set(sessionID, created)
      // Eviction is a bare delete: the KV breaker key belongs to the session lifecycle, not to
      // this cache, and everything else re-folds from durable history on the next touch.
      while (sessions.size > cap) {
        const oldest = sessions.keys().next().value
        if (oldest === undefined) break
        sessions.delete(oldest)
      }
      return created
    }

    // Event-time mutations chain onto the in-flight fold so they apply after it settles. Sessions
    // never touched by a hook are not created here: a fresh state is already the zeroed state.
    const mutate = (sessionID: Session.ID, fn: (state: DoomLoopDetector.SessionState) => void) => {
      const existing = sessions.get(sessionID)
      if (existing)
        sessions.set(
          sessionID,
          existing.then((entry) => {
            fn(entry.state)
            return entry
          }),
        )
    }

    const deliverWarning = (input: {
      sessionID: Session.ID
      tool: string
      sigHash: string
      warning: string
    }) => {
      const signal = DoomLoopDetector.warningSignal(input.tool, input.warning)
      const fields = { sessionID: input.sessionID, tool: input.tool, signal, sigHash: input.sigHash }
      return ctx.session
        .synthetic({
          sessionID: input.sessionID,
          text: `<system-update>\nThis is an automated doom-loop warning from OpenCode, not a user message. Do not repeat or quote this block in your reply.\n\n${input.warning}\n</system-update>`,
          description: `Doom-loop detector warning: signal ${signal}`,
          metadata: { source: permissionMetadata.source, signal },
          delivery: "steer",
          resume: false,
        })
        .pipe(
          Effect.tap(() => Effect.logInfo("doom loop synthetic warning delivered", fields)),
          Effect.catchCause((cause) =>
            Effect.logWarning("doom loop synthetic warning delivery failed", {
              ...fields,
              cause: Cause.pretty(cause),
            }),
          ),
        )
    }

    yield* ctx.tool.hook("execute.before", (event) =>
      Effect.gen(function* () {
        // The outer Code Mode tool is built per snapshot and re-enters with real tool names; its
        // own `execute` call carries no observable signature. Skipping by name also exempts an
        // MCP/custom tool literally named `execute` — a false-negative, conservative direction.
        if (event.tool === "execute") return
        const current = yield* Effect.promise(() => session(event.sessionID))
        const sigHash = DoomLoopDetector.signature(event.tool, event.input)
        const verdict = DoomLoopDetector.beforeCall(current.state, {
          tool: event.tool,
          sigHash,
          messageID: event.messageID,
        })
        if (verdict.kind === "pass") return
        if (verdict.kind === "circuit") {
          const resource = `${event.tool}:${sigHash}${DoomLoopDetector.resourceSuffix.circuit}`
          const fields = {
            sessionID: event.sessionID,
            tool: event.tool,
            signal: "circuit" as const,
            sigHash,
            resource,
          }
          // A sticky circuit (a previous denial) stops without re-asking, until the user speaks.
          if (verdict.sticky) {
            yield* Effect.logWarning("sticky doom loop circuit blocked the call", fields)
            yield* ctx.session.interrupt({ sessionID: event.sessionID }).pipe(Effect.ignore, Effect.forkIn(scope))
            return yield* new Tool.Error({ message: verdict.message, metadata: DoomLoopDetector.blockedMetadata })
          }
          // The breaker goes through doom_loop like every other signal: allow resets B and lets
          // the run continue; a denial makes the stop sticky and explains why it happened.
          yield* Effect.logInfo("doom loop permission check", fields)
          const outcome = yield* Effect.exit(
            ctx.permission.assert({
              sessionID: event.sessionID,
              agent: event.agent,
              action: "doom_loop",
              resources: [resource],
              save: [resource],
              metadata: promptMetadata({
                signal: "circuit",
                tool: event.tool,
                count: verdict.count,
              }),
              source: { type: "tool", messageID: event.messageID, id: event.id },
            }),
          )
          if (Exit.isSuccess(outcome)) {
            yield* Effect.logInfo("doom loop permission allowed", fields)
            current.state.bStreak = 0
            return
          }
          const error = Option.getOrUndefined(Exit.findErrorOption(outcome))
          // An interruption is not a denial. Typed failures log only an error tag because their
          // free text may contain user feedback; a plain defect may include the cause.
          if (Cause.hasInterrupts(outcome.cause)) {
            yield* Effect.logDebug("doom loop permission interrupted", fields)
          } else {
            yield* Effect.logWarning("doom loop permission not granted", {
              ...fields,
              ...failureLogFields(error, outcome.cause),
            })
          }
          // A rule-based denial makes the stop sticky; a CorrectedError carries model feedback and
          // returns as a plain Tool.Error so the model can act on it (no sticky stop, no interrupt).
          // Only a CorrectedError returns as plain feedback for the model (no sticky stop).
          // The public API errors are Tool.Error, so identify a correction by its tag (both a bare
          // error and the host-wrapped `error` field), rather than by class identity.
          const corrected =
            tagOf(error) === "Permission.CorrectedError" ||
            (error instanceof Tool.Error && tagOf(error.error) === "Permission.CorrectedError")
          if (!corrected) {
            yield* ctx.storage.set(circuitKey(event.sessionID), true).pipe(Effect.ignore)
            current.state.circuitBroken = true
            yield* ctx.session.interrupt({ sessionID: event.sessionID }).pipe(Effect.ignore, Effect.forkIn(scope))
          }
          return yield* new Tool.Error({
            message: `${verdict.message}\n\n${error?.message ?? "rejected"}`,
            metadata: DoomLoopDetector.blockedMetadata,
          })
        }
        const resource = `${event.tool}:${sigHash}${DoomLoopDetector.resourceSuffix[verdict.signal]}`
        const fields = {
          sessionID: event.sessionID,
          tool: event.tool,
          signal: verdict.signal,
          sigHash,
          resource,
        }
        yield* Effect.logInfo("doom loop permission check", fields)
        // host.ts maps BlockedError/CorrectedError to Tool.Error and keeps a plain rejection a
        // defect; stacking our copy on the mapped message preserves the "why blocked + what next"
        // guidance for both typed outcomes. Deliberately no inner `error`: toSessionError unwraps
        // to the innermost error's message when one is attached, which would discard our copy.
        // The blockedMetadata marker persists on the error part so the fold skips this call — it
        // never executed, so the live path never accounted it.
        return yield* ctx.permission
          .assert({
            sessionID: event.sessionID,
            agent: event.agent,
            action: "doom_loop",
            resources: [resource],
            save: [resource],
            metadata: promptMetadata({
              signal: verdict.signal,
              tool: event.tool,
              count: verdict.count,
              aStreak: verdict.aStreak,
            }),
            source: { type: "tool", messageID: event.messageID, id: event.id },
          })
          .pipe(
            // Observe the host Exit before mapping so typed failures keep their original tag and
            // a plain rejection defect is logged too. onExit passes the Exit through unchanged; it
            // cannot swallow or rewrite the result.
            Effect.onExit((exit) => {
              if (Exit.isSuccess(exit)) return Effect.logInfo("doom loop permission allowed", fields)
              if (Cause.hasInterrupts(exit.cause))
                return Effect.logDebug("doom loop permission interrupted", fields)
              return Effect.logWarning("doom loop permission not granted", {
                ...fields,
                ...failureLogFields(Option.getOrUndefined(Exit.findErrorOption(exit)), exit.cause),
              })
            }),
            Effect.mapError(
              (error) =>
                new Tool.Error({
                  message: `${verdict.message}\n\n${error.message}`,
                  metadata: DoomLoopDetector.blockedMetadata,
                }),
            ),
          )
      }),
    )

    yield* ctx.tool.hook("execute.after", (event) =>
      Effect.gen(function* () {
        if (event.tool === "execute") return
        const current = yield* Effect.promise(() => session(event.sessionID))
        const sigHash = DoomLoopDetector.signature(event.tool, event.input)
        if (event.status === "error") {
          // Failure events feed signal C only — they never enter A/B, or a run of failures with
          // distinct messages would count as identical empty outputs.
          // Deviation from ⑦, declared: error events carry no metadata, so a background shell's
          // launch failure cannot be distinguished and is counted into C. Deliberately conservative
          // direction (detect more; C still only ever asks, never hard-blocks silently).
          const warning = DoomLoopDetector.recordFailed(current.state, {
            tool: event.tool,
            sigHash,
            errorText: event.error.message,
            validation: event.error.message.startsWith(DoomLoopDetector.VALIDATION_PREFIX),
          })
          if (warning !== undefined)
            yield* deliverWarning({ sessionID: event.sessionID, tool: event.tool, sigHash, warning })
          return
        }
        // Unobserved layer (background shell — registered under the name "shell"; question):
        // A/B/C/D do not count it — the fixed receipt text would false-positive signal A immediately.
        const unobserved =
          event.tool === "question" ||
          (event.tool === "shell" && event.result.metadata !== undefined && event.result.metadata.status === "running")
        if (unobserved) {
          DoomLoopDetector.recordUnobserved(current.state, sigHash)
          return
        }
        const text = DoomLoopDetector.outputText(event.result.content, event.result.output)
        const warning = DoomLoopDetector.recordCompleted(current.state, { tool: event.tool, sigHash, text })
        if (warning === undefined) return
        yield* deliverWarning({ sessionID: event.sessionID, tool: event.tool, sigHash, warning })
      }),
    )

    yield* ctx.event.subscribe().pipe(
      Stream.filter(
        (event): event is Tracked =>
          event.type === "session.deleted" ||
          event.type === "session.inbox.enqueued" ||
          event.type === "session.inbox.delivered" ||
          event.type === "session.inbox.cancelled" ||
          event.type === "session.step.ended" ||
          event.type === "session.compaction.ended" ||
          event.type === "session.execution.succeeded" ||
          event.type === "session.execution.failed" ||
          event.type === "session.execution.interrupted",
      ),
      Stream.runForEach((event) =>
        Effect.gen(function* () {
          const sessionID = event.data.sessionID
          if (event.type === "session.deleted") {
            sessions.delete(sessionID)
            for (const [id, item] of pendingInbox) {
              if (item.sessionID === sessionID) pendingInbox.delete(id)
            }
            yield* ctx.storage.remove(circuitKey(sessionID)).pipe(Effect.ignore)
            return
          }
          if (event.type === "session.inbox.enqueued") {
            // Record item provenance on admission without resetting yet: a queued prompt admitted
            // mid-turn stays parked while the current turn continues (and may be cancelled before
            // promotion). Per-turn counters and the breaker reset when the prompt is delivered.
            pendingInbox.delete(event.data.inboxID)
            pendingInbox.set(event.data.inboxID, { sessionID, isUser: event.data.item.type === "user" })
            while (pendingInbox.size > inboxCap) {
              const oldest = pendingInbox.keys().next().value
              if (oldest === undefined) break
              pendingInbox.delete(oldest)
            }
            return
          }
          if (event.type === "session.inbox.cancelled") {
            pendingInbox.delete(event.data.inboxID)
            return
          }
          if (event.type === "session.inbox.delivered") {
            // Only real user messages re-arm the breaker and reset per-turn counters; synthetic
            // reminders must not. If an item was admitted before a restart (or evicted past
            // inboxCap), inspect the message synchronously projected by InboxDelivered.
            const known = pendingInbox.get(event.data.inboxID)
            pendingInbox.delete(event.data.inboxID)
            const isUser =
              known !== undefined && known.sessionID === sessionID
                ? known.isUser
                : yield* ctx.session.context({ sessionID }).pipe(
                    Effect.map((messages) =>
                      messages.some((message) => message.id === event.data.inboxID && message.type === "user"),
                    ),
                    Effect.catchCause((cause) =>
                      Effect.logWarning("doom loop inbox delivery context read failed; skipping user reset", {
                        sessionID,
                        cause: Cause.pretty(cause),
                      }).pipe(Effect.as(false)),
                    ),
                  )
            if (!isUser) return
            yield* ctx.storage.remove(circuitKey(sessionID)).pipe(Effect.ignore)
            mutate(sessionID, (state) => DoomLoopDetector.userMessage(state, event.data.inboxID))
            return
          }
          if (event.type === "session.step.ended") {
            if (event.data.files === undefined || event.data.files.length === 0) return
            mutate(sessionID, DoomLoopDetector.filesChanged)
            return
          }
          if (event.type === "session.compaction.ended") {
            mutate(sessionID, DoomLoopDetector.compacted)
            return
          }
          mutate(sessionID, DoomLoopDetector.tighten)
        }).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("doom loop event handling failed", { event: event.type, cause: Cause.pretty(cause) }),
          ),
        ),
      ),
      Effect.catchCause((cause) =>
        Effect.logWarning("doom loop event stream failed; event handling stopped", { cause: Cause.pretty(cause) }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
  }),
  })
}

export const Plugin = makePlugin()
