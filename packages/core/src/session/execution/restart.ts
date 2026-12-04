export * as SessionRestart from "./restart.js"

import { Cause, Context, Deferred, Effect, Exit, Layer, Option, Schema } from "effect"
import { isReadonlyArrayNonEmpty } from "effect/Array"
import { and, asc, eq, inArray, sql } from "drizzle-orm"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { ID } from "@opencode/schema/shell"
import { Agent } from "../../agent.js"
import { BlobStore } from "../../blob-store.js"
import { Bus } from "../../bus.js"
import { Database } from "../../database/database.js"
import { Environments } from "../../environments.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Flag } from "../../flag.js"
import { Instance } from "../../instance/service.js"
import { Job } from "../../job.js"
import { Permission } from "../../permission.js"
import { Plugin } from "../../plugin.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { CodeModeJob } from "../../codemode/job.js"
import { CodeModeSnapshotFile } from "../../codemode/snapshot-file.js"
import { CodeModeSnapshots } from "../../codemode/snapshots.js"
import { Session } from "../../session.js"
import { SessionContext } from "../context.js"
import { Shell } from "../../shell.js"
import { ImageGenerateTool } from "../../tool/plugin/image-generate.js"
import { ShellTool } from "../../tool/plugin/shell.js"
import { VideoGenerateTool } from "../../tool/plugin/video-generate.js"
import { VideoGeneration } from "../../video-generation.js"
import { BackgroundResult } from "../background-result.js"
import { SessionEvent } from "../event.js"
import { SessionExecution } from "../execution.js"
import { SessionHistory } from "../history.js"
import { SessionMessage } from "../message.js"
import { SessionSchema } from "../schema.js"
import { SessionStore } from "../store.js"
import { SessionInboxTable, SessionPartTable } from "../sql.js"
import { ShellResult } from "../../shell/result.js"
import { Tool } from "../../tool.js"
import { settle } from "../../tool/runtime.js"
import { ToolOutput } from "../../tool-output.js"
import { SubagentCompletion } from "../subagent-completion.js"
import { SubagentJob } from "../subagent-job.js"

const CONTINUE_AFTER_SERVER_RESTART =
  "The server restarted while you were working. Continue from where you left off without repeating completed work."

const RESUME_EXHAUSTED = {
  type: "aborted",
  message: "Execution was interrupted repeatedly and will not be resumed automatically.",
} as const

// What a call reports when a restarted server takes it over and waits on it as a background job.
const DURABLE_BACKGROUND =
  "The call was moved to the background because the server restarted. You will be notified automatically when it finishes. Do not poll for it; keep working on anything that does not depend on the result, or end your response."

const contentText = (content: Tool.Result["content"]) =>
  typeof content === "string"
    ? content
    : (content ?? []).flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n\n")

// The notice a taken-over call sends once its wait settles.
const durableNotice = (input: {
  call: DurableCall
  jobID: string
  state: "completed" | "cancelled" | "error"
  result?: Tool.Result
  error?: string
}) => {
  const body = input.result
    ? contentText(input.result.content)
    : (input.error ?? (input.state === "cancelled" ? "The call was cancelled." : "The call finished."))
  return {
    description: input.call.name,
    text: BackgroundResult.render(
      `kind="tool" id="${input.jobID}" state="${input.state}" tool="${input.call.name}"`,
      body,
    ),
    metadata: {
      source: "durable",
      tool: input.call.name,
      jobID: input.jobID,
      state: input.state,
      messageID: input.call.assistantMessageID,
      callID: input.call.callID,
    },
  }
}

export interface Options {
  /**
   * Times a single turn may be resumed before it is terminalized instead.
   * The counter is durable and only a terminal event resets it, so a turn
   * that keeps dying cannot crash-loop across restarts. Turns that complete
   * never accumulate: the budget is per-turn, not per-session.
   */
  readonly maxAttempts?: number
}

/**
 * Tools whose durable calls a restarted server takes over from the data saved on their running part. Only tools listed
 * here are taken over; shell has its own restart path.
 */
export const DurableTools = Context.Reference<ReadonlySet<string>>("@opencode/SessionRestart/DurableTools", {
  defaultValue: () => new Set(),
})

const DEFAULT_MAX_ATTEMPTS = 10

type Notices = Pick<Session.Interface, "synthetic">

/** The data an execute call saves: the run its snapshot and remote work are keyed by. */
const CodeModeRunData = Schema.Struct({ runID: Schema.String })

// Records an execute call whose Code Mode shells a boot sweep must not stop: its script job may resume and wait on
// the commands the call started. The sweep protects by call ID, because the job record carries only the run ID.
const protectCodeModeCall = (
  protectedCalls: Map<SessionSchema.ID, Set<string>>,
  sessionID: SessionSchema.ID,
  callID: string,
) => {
  const calls = protectedCalls.get(sessionID) ?? new Set<string>()
  calls.add(callID)
  protectedCalls.set(sessionID, calls)
}

// A running call whose durable data a previous server saved.
type DurableCall = {
  readonly sessionID: SessionSchema.ID
  readonly assistantMessageID: SessionMessage.ID
  readonly callID: string
  readonly name: string
  readonly data: Schema.Json
}

export interface Interface {
  /**
   * Resumes Sessions whose execution claim was never released — turns orphaned
   * by a process that died without teardown, or interrupted by a graceful
   * shutdown (which preserves the claim on purpose). The claim is never
   * cleared here: only a terminal event releases it, so a death anywhere in
   * the resume path leaves the same orphaned claim for the next boot.
   */
  readonly resumeSuspendedSessions: Effect.Effect<void>
}

/**
 * Recovery for orphaned executions. Claims are written at turn start by
 * SessionExecution, so this sweep needs no cooperation from the previous
 * process: crash, SIGKILL, isolate eviction, and graceful restart all leave
 * the same durable signature.
 *
 * Recovery is at-least-once: local coordination prevents concurrent drains,
 * not repeated external side effects after a crash.
 *
 * The sweep assumes every orphaned claim's owner is dead. The managed-server
 * protocol guarantees this: a successor is only spawned after the previous
 * process is confirmed dead (client service `kill`/`evict` poll the PID), the
 * registration lock admits one managed server at a time, and unregistered
 * servers sharing the database never sweep. The service is inert until called
 * — the managed server invokes it at boot; embedders may call it from their
 * own start-up.
 */
export class Service extends Context.Service<Service, Interface>()("@opencode/SessionRestart") {}

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const store = yield* SessionStore.Service
      const durableTools = yield* DurableTools
      const execution = yield* SessionExecution.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const instances = yield* Instance.Service
      const snapshots = yield* CodeModeSnapshots.Service
      const db = (yield* Database.Service).db
      const scope = yield* Effect.scope
      const maxAttempts = options?.maxAttempts ?? DEFAULT_MAX_ATTEMPTS

      const wake = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        const owner = yield* store.get(sessionID)
        if (owner && !owner.revert) yield* execution.wake(sessionID)
      })

      // The boot-only Code Mode cleanup depends on data and retained shells that only full_codemode writes.
      const fullCodemode = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        const session = yield* store.get(sessionID)
        if (!session) return false
        return yield* Flag.enabled("full_codemode").pipe(
          instances.provide(session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(false)),
        )
      })

      const prepareResume = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        // Durable before the resume runs, so a crash inside the resumed turn is
        // counted by the next sweep and the budget cannot be dodged.
        const attempts = yield* store.countResume(sessionID)
        if (attempts === undefined) return false
        if (attempts > maxAttempts) {
          // Terminalize instead: the release hook clears the claim and resets the
          // counter atomically with the terminal event.
          yield* bus.publish(
            SessionEvent.Execution.Failed,
            { sessionID, error: RESUME_EXHAUSTED },
            { commit: (seq) => store.release(sessionID, seq) },
          )
          return false
        }
        yield* bus.publish(SessionEvent.Synthetic, {
          sessionID,
          text: CONTINUE_AFTER_SERVER_RESTART,
          description: "Continuing after restart",
          metadata: { notice: "restart" },
        })
        return true
      })

      const restartMessage = (background: Job.Background, recovery: Exclude<Job.Recovery, { kind: "subagent" }>) => {
        if (recovery.kind === "codemode") return CodeModeJob.notice(background)
        const state = background.status === "running" ? "cancelled" : background.status
        if (recovery.kind === "shell") {
          const text =
            background.status === "running"
              ? "Command cancelled because the server restarted"
              : state === "completed"
                ? (background.output ?? "Command completed")
                : state === "error"
                  ? (background.error ?? "Command failed")
                  : "Command cancelled"
          return {
            description: recovery.command,
            ...ShellResult.notification({
              jobID: background.id,
              shellID: recovery.shellID,
              command: recovery.command,
              state,
              text,
            }),
          }
        }
        if (recovery.kind === "video") {
          const body =
            background.status === "running"
              ? `Video request for ${recovery.path} couldn't be saved after the server restarted: its project folder no longer exists.`
              : state === "completed"
                ? (background.output ?? `Video request finished. Saved video: ${recovery.path}.`)
                : state === "error"
                  ? (background.error ?? `Video request failed for ${recovery.path}.`)
                  : `Video request for ${recovery.path} was cancelled.`
          return {
            description: "Video generation",
            text: VideoGenerateTool.notice({ id: background.id, state, body }),
            metadata: { source: VideoGenerateTool.name, jobID: background.id, state, path: recovery.path },
          }
        }
        const body =
          background.status === "running"
            ? `Image request for ${recovery.path} was cancelled because the server restarted.`
            : state === "completed"
              ? (background.output ?? `Image request finished. Saved image: ${recovery.path} (${recovery.model}).`)
              : state === "error"
                ? (background.error ?? `Image request failed for ${recovery.path}.`)
                : `Image request for ${recovery.path} was cancelled.`
        return {
          description: "Image generation",
          text: ImageGenerateTool.notice({ id: background.id, state, body }),
          metadata: {
            source: "generate_image",
            jobID: background.id,
            state,
            path: recovery.path,
          },
        }
      }

      const recoverToolJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Exclude<Job.Recovery, { kind: "subagent" }>,
      ) {
        const delivered = yield* sessions
          .synthetic({
            id: background.notificationID,
            sessionID: recovery.sessionID,
            ...restartMessage(background, recovery),
            // Restart notices must not revive idle owners of long-lived background tools.
            // Interrupted executions resume separately after their notices are admitted.
            resume: false,
          })
          .pipe(
            Effect.as(true),
            // The owner may be deleted after the pending row was read; the notice is owed
            // to nobody, so acknowledge the row instead of failing the whole sweep.
            Effect.catchTag("Session.NotFoundError", () => Effect.succeed(true)),
            // Retain the owner's row: the conflict proves another item already owns the ID,
            // so deleting it would lose the notice without admitting anything.
            Effect.catchTag("Session.SyntheticConflictError", (error) =>
              Effect.logWarning("Failed to admit recovered tool notification due to ID conflict", {
                notificationID: background.notificationID,
                sessionID: recovery.sessionID,
                error,
              }).pipe(Effect.as(false)),
            ),
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("Unexpected failure delivering recovered tool notification", {
                    notificationID: background.notificationID,
                    sessionID: recovery.sessionID,
                    cause,
                  }).pipe(Effect.as(false)),
            ),
          )
        if (!delivered) return delivered
        yield* jobs.completeBackground(background.notificationID)
        return delivered
      })

      // The video service keeps polling a running video itself, here or in another server, so the tool's wait, copy and
      // notice just continue. Without the session's Location it is reported as lost.
      const recoverVideoJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "video" }>,
        notices: Notices,
      ) {
        if (background.status !== "running") return yield* recoverToolJob(background, recovery)
        const session = yield* store.get(recovery.sessionID)
        if (!session) return yield* recoverToolJob(background, recovery)
        const optional = <I, S>(service: Context.Service<I, S>) =>
          Effect.map(Effect.serviceOption(service), Option.getOrUndefined)
        const services = yield* Effect.all([
          optional(VideoGeneration.Service),
          optional(BlobStore.Service),
          optional(Environment.Service),
          optional(Environments.Service),
          optional(FileAccess.Service),
          optional(Permission.Service),
        ]).pipe(
          instances.provide(session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.undefined),
        )
        if (!services) return yield* recoverToolJob(background, recovery)
        const [videos, blobs, environment, environments, access, permission] = services
        if (!videos || !blobs || !environment) return yield* recoverToolJob(background, recovery)
        const trackBase = {
          jobs,
          sessions: notices,
          videos,
          blobs,
          scope,
          notificationID: background.notificationID,
          sessionID: recovery.sessionID,
          videoID: recovery.videoID,
          path: recovery.path,
        }
        if (!recovery.target) return yield* VideoGenerateTool.track({ ...trackBase, files: environment.files })
        if (!environments || !access || !permission) return yield* recoverToolJob(background, recovery)
        const target = recovery.target
        const environmentOf = (id: Environment.ID) =>
          id === environment.id ? Effect.succeed(environment) : environments.get(id)
        const targetEnvironment = yield* environmentOf(target.base.environment.id)
        const cwd = target.cwd
          ? { absolute: target.cwd.absolute, environment: yield* environmentOf(target.cwd.environment.id) }
          : undefined
        const resume = VideoGenerateTool.track({
          ...trackBase,
          files: targetEnvironment.files,
          authorization: {
            access,
            permission,
            context: {
              sessionID: recovery.sessionID,
              agent: target.agent ?? session.agent ?? Agent.defaultID,
              messageID: target.messageID,
              id: target.callID,
            },
            base: target.base,
            authorizedExternal: new Set(target.authorizedExternal),
          },
        })
        yield* cwd ? Effect.provideService(resume, Environment.CurrentWorkingDirectory, cwd) : resume
      })

      // With full_codemode every execute call is a job, and its run ID is the job's ID, so a planned handoff leaves a
      // snapshot the next server can wait on again. Without a usable snapshot the job is reported as interrupted.
      type CodeModeCall = {
        readonly messageID: SessionMessage.ID
        readonly callID: string
        readonly executed: boolean
        readonly running: boolean
        readonly runID: string
        /** The input the call ran with, which its after hook reports when a resumed run settles. */
        readonly input: Record<string, unknown>
      }

      /**
       * A script this boot can resume, collected before its job starts. Recovery settles every other saved run first, so
       * an `agent()` child is classified before the resumed script waits on it.
       */
      type ResumableCodeModeScript = {
        readonly sessionID: SessionSchema.ID
        readonly background: Job.Background
        readonly execute: Effect.Effect<Tool.NormalizedResult, Tool.Error>
        readonly output: ToolOutput.Interface
        readonly worker: boolean
        readonly closed: Effect.Effect<boolean>
        readonly started: Effect.Effect<void>
      }

      // One execute call, running or (after a resume) completed with its job's ID.
      const codeModeCall = (messageID: SessionMessage.ID, part: SessionMessage.AssistantContent) => {
        if (part.type !== "tool" || part.name !== "execute") return undefined
        if (part.state.status === "running") {
          const data = Option.getOrUndefined(Schema.decodeUnknownOption(CodeModeRunData)(part.state.data))
          return data === undefined
            ? undefined
            : {
                messageID,
                callID: part.id,
                executed: part.executed === true,
                running: true,
                runID: data.runID,
                input: part.state.input,
              }
        }
        if (part.state.status !== "completed") return undefined
        const jobID = part.state.metadata?.jobID
        return typeof jobID === "string"
          ? {
              messageID,
              callID: part.id,
              executed: part.executed === true,
              running: false,
              runID: jobID,
              input: part.state.input,
            }
          : undefined
      }

      // The execute calls in a session's messages, running or (after a resume) completed with their job's ID.
      const codeModeCalls = (messages: ReadonlyArray<SessionMessage.Info>) =>
        messages.flatMap((message) =>
          message.type === "assistant"
            ? message.content.flatMap((part) => {
                const call = codeModeCall(message.id, part)
                return call === undefined ? [] : [call]
              })
            : [],
        )

      // `load` reads from the latest completed compaction, so a call can fall out of view while its job keeps running.
      // Find the saved part by the run ID that keys its snapshot instead.
      const codeModeCallForRun = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, runID: string) {
        const row = yield* db
          .select()
          .from(SessionPartTable)
          .where(
            and(
              eq(SessionPartTable.session_id, sessionID),
              eq(SessionPartTable.type, "tool"),
              sql`(json_extract(${SessionPartTable.data}, '$.state.data.runID') = ${runID} or json_extract(${SessionPartTable.data}, '$.state.metadata.jobID') = ${runID})`,
            ),
          )
          .orderBy(asc(SessionPartTable.ordinal))
          .get()
          .pipe(Effect.orDie)
        if (!row) return undefined
        const part = Option.getOrUndefined(Schema.decodeUnknownOption(SessionMessage.AssistantContent)(row.data))
        return part === undefined ? undefined : codeModeCall(row.message_id, part)
      })

      // Builds the session's execute tool the way a turn does and asks it to wait on the call's saved run. Flag off and
      // an unavailable Location are distinct: the first is today's restart, the second is a run whose session cannot
      // be reached at all and whose interruption must still be reported.
      type ResumedCodeMode = {
        readonly _tag: "Resumed"
        readonly execute: Effect.Effect<Tool.NormalizedResult, Tool.Error>
        readonly output: ToolOutput.Interface
      }
      const resumeCodeModeCall = (
        session: SessionSchema.Info,
        call: CodeModeCall,
      ): Effect.Effect<ResumedCodeMode | { readonly _tag: "FlagOff" } | { readonly _tag: "Unavailable" }> =>
        Effect.gen(function* () {
          if (!(yield* Flag.enabled("full_codemode"))) return { _tag: "FlagOff" } as const
          const plugins = yield* Plugin.Service
          yield* plugins.awaitActivation
          const context = yield* SessionContext.Service
          const selection = yield* context.select(session.id)
          const resume = selection.tools.resume
          if (resume === undefined) return { _tag: "Unavailable" } as const
          const output = yield* Effect.serviceOption(ToolOutput.Service)
          if (Option.isNone(output)) return { _tag: "Unavailable" } as const
          const waiting = yield* resume({
            sessionID: session.id,
            agent: selection.agent.id,
            messageID: call.messageID,
            callID: Tool.CallID.make(call.callID),
            runID: call.runID,
            input: call.input,
          })
          if (Option.isNone(waiting)) return { _tag: "Unavailable" } as const
          return {
            _tag: "Resumed",
            // The job outlives this call's instance selection, so it holds the Location's lease itself.
            execute: instances
              .provide(session)(waiting.value)
              .pipe(Effect.mapError((error) => new Tool.Error({ message: error.message }))),
            output: output.value,
          } as const
        }).pipe(
          instances.provide(session),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.failCause(cause as Cause.Cause<never>)
              : Effect.logDebug("Code Mode run cannot resume from its session", {
                  sessionID: session.id,
                  runID: call.runID,
                  cause,
                }).pipe(Effect.as({ _tag: "Unavailable" as const })),
          ),
        )

      // Discards a saved run the sweep refuses to resume, through the execute tool's cancel phase, which stops the work
      // its calls had running before removing its snapshot. The registry, not a request's filtered inventory, finds
      // the saved tools, so a discarded run still stops its shell with full_codemode off or execute hidden.
      const discardCodeModeRun = Effect.fnUntraced(function* (
        session: SessionSchema.Info | undefined,
        sessionID: SessionSchema.ID,
        runID: string,
        call?: CodeModeCall,
      ) {
        // The cancel runs under the call's own ID when its part is known; otherwise under a fresh ID, since the saved
        // run records its own call inside the snapshot.
        const messageID = call?.messageID ?? SessionMessage.ID.create()
        const callID = Tool.CallID.make(call?.callID ?? runID)
        if (session) {
          const discarded = yield* Effect.gen(function* () {
            // Cold-boot Locations activate plugins asynchronously; wait so a plugin's durable tool is registered.
            const plugins = yield* Plugin.Service
            yield* plugins.awaitActivation
            const tools = yield* Tool.Service
            yield* tools.discard({
              sessionID,
              agent: session.agent ?? Agent.defaultID,
              messageID,
              callID,
              runID,
            })
          }).pipe(instances.provide(session), Effect.exit)
          if (Exit.isSuccess(discarded)) return
          if (Cause.hasInterruptsOnly(discarded.cause))
            return yield* Effect.failCause(discarded.cause as Cause.Cause<never>)
          yield* Effect.logDebug("Failed to discard a Code Mode run through its tools", {
            sessionID,
            runID,
            cause: discarded.cause,
          })
        }
        // The session or its Location services are gone: the snapshot store is global, so remove the run's file itself
        // once its header proves it belongs to this run and session.
        const saved = yield* snapshots.read(runID)
        if (Option.isNone(saved)) return
        if (saved.value.header.runID !== runID || saved.value.header.sessionID !== sessionID) return
        yield* snapshots.remove(runID)
      })

      const backgrounded = (sessionID: SessionSchema.ID, call: CodeModeCall, jobID: string) =>
        call.running
          ? bus.publish(SessionEvent.Tool.Success, {
              sessionID,
              assistantMessageID: call.messageID,
              id: call.callID,
              content: [{ type: "text", text: CodeModeJob.backgrounded(jobID) }],
              metadata: { jobID },
              executed: call.executed,
            })
          : Effect.void

      // Settles a running execute part whose run no boot will wait on again, so it cannot report a second time.
      const failCodeModeCall = (sessionID: SessionSchema.ID, call: CodeModeCall) =>
        bus.publish(SessionEvent.Tool.Failed, {
          sessionID,
          assistantMessageID: call.messageID,
          id: call.callID,
          error: { type: "aborted", message: "Interrupted by server restart." },
          executed: call.executed,
        })

      // A resumed job's session was marked closed while no worker was open here. The in-process handle set is empty at
      // boot, so ask the persisted marker instead.
      const closedWorker = (sessionID: SessionSchema.ID) =>
        Effect.map(
          store.get(sessionID),
          (session) => session === undefined || CodeModeAgents.isClosedWorker(session.id, session.metadata),
        )

      const recoverCodeModeJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "codemode" }>,
      ): Effect.fn.Return<ResumableCodeModeScript | undefined> {
        // This process already resumed the job; its watcher owns the notice. A settled in-memory entry whose notice
        // failed on an earlier sweep is still replayed.
        if ((yield* jobs.get(background.id))?.status === "running") return
        const session = yield* store.get(recovery.sessionID)
        if (!session) {
          yield* discardCodeModeRun(undefined, recovery.sessionID, background.id)
          yield* recoverToolJob(background, recovery)
          return
        }
        // Only a caller cancellation persists a cancelled row; a handoff leaves the row running (or writes none) so
        // its snapshot can be resumed. Any row that isn't running, or a call that can't be found or resumed, is
        // reported interrupted and its snapshot discarded through the execute cancel.
        // The indexed lookup finds a compacted part too, without loading the whole session for every job.
        const found =
          (yield* codeModeCallForRun(recovery.sessionID, background.id)) ??
          (yield* SessionHistory.load(db, recovery.sessionID, "latest").pipe(
            Effect.orElseSucceed(() => [] as ReadonlyArray<SessionMessage.Info>),
            Effect.map((messages) =>
              codeModeCalls(messages)
                .filter((item) => item.runID === background.id)
                .at(-1),
            ),
          ))
        if (background.status !== "running" || found === undefined) {
          yield* discardCodeModeRun(session, recovery.sessionID, background.id, found)
          const delivered = yield* recoverToolJob(background, recovery)
          // Settle the part with the notice, so a second crash before the turn resumes cannot report it again.
          if (delivered && found?.running) yield* failCodeModeCall(recovery.sessionID, found)
          return
        }
        const resumed = yield* resumeCodeModeCall(session, found)
        if (resumed._tag !== "Resumed") {
          yield* discardCodeModeRun(session, recovery.sessionID, background.id, found)
          const delivered = yield* recoverToolJob(background, recovery)
          if (delivered && found.running) yield* failCodeModeCall(recovery.sessionID, found)
          return
        }
        return {
          sessionID: recovery.sessionID,
          background,
          execute: resumed.execute,
          output: resumed.output,
          worker: CodeModeAgents.isWorkerSession(session),
          closed: closedWorker(recovery.sessionID),
          started: backgrounded(recovery.sessionID, found, background.id),
        }
      })

      // Reports a script this boot will not resume and settles its running call as interrupted. The notice ID is the
      // run's own, so a later boot that still sees the part cannot admit a second one.
      const settleInterruptedCodeModeCall = Effect.fnUntraced(function* (input: {
        readonly sessionID: SessionSchema.ID
        readonly call: CodeModeCall
        readonly notices: Notices
      }): Effect.fn.Return<boolean> {
        const delivered = yield* input.notices
          .synthetic({
            id: CodeModeJob.noticeID(input.call.runID),
            sessionID: input.sessionID,
            ...CodeModeJob.notice({ id: input.call.runID, status: "running" }),
          })
          .pipe(
            Effect.as(true),
            // A deleted session has nobody left to tell.
            Effect.catchTag("Session.NotFoundError", () => Effect.succeed(true)),
            // Another item owns the ID. This boot cannot tell the session, so the part is settled to stop it
            // repeating on the next one.
            Effect.catchTag("Session.SyntheticConflictError", () => Effect.succeed(true)),
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("failed to deliver a Code Mode interruption notice", {
                    sessionID: input.sessionID,
                    runID: input.call.runID,
                    cause,
                  }).pipe(Effect.as(false)),
            ),
          )
        // A failed notice leaves the running part for the next boot to retry.
        if (!delivered) return false
        yield* bus.publish(SessionEvent.Tool.Failed, {
          sessionID: input.sessionID,
          assistantMessageID: input.call.messageID,
          id: input.call.callID,
          error: { type: "aborted", message: "Interrupted by server restart." },
          executed: input.call.executed,
        })
        return true
      })

      // A handoff's suspend can end the foreground job before its row is written, leaving only the call's saved data.
      // Resume that call as a new job with the run's ID, or report it interrupted when no snapshot survives.
      const recoverCodeModeCalls = Effect.fnUntraced(function* (
        sessionID: SessionSchema.ID,
        notices: Notices,
        pending: ReadonlySet<string>,
        /** Execute calls whose shells the sweep must leave alone, by call ID, filled as calls resume. */
        protectedCalls: Map<SessionSchema.ID, Set<string>>,
      ): Effect.fn.Return<ReadonlyArray<ResumableCodeModeScript>, never> {
        // A build that lists execute as a directly durable tool recovers its calls through `recoverDurableCalls`.
        // Recovering them here as well would compete for the same part.
        if (durableTools.has("execute")) return []
        const session = yield* store.get(sessionID)
        if (!session) return []
        const messages = yield* SessionHistory.incompleteAssistants(db, sessionID).pipe(
          Effect.orElseSucceed(() => [] as ReadonlyArray<SessionMessage.Info>),
        )
        // A turn can run several execute calls at once; each running call is a script to resume or report.
        const calls = [
          ...new Map(
            codeModeCalls(messages)
              .filter((item) => item.running && !pending.has(item.runID))
              .map((item) => [item.runID, item]),
          ).values(),
        ]
        if (calls.length === 0) return []
        const resumable: ResumableCodeModeScript[] = []
        yield* Effect.forEach(
          calls,
          (call) =>
            Effect.gen(function* () {
              if ((yield* jobs.get(call.runID))?.status === "running") return
              const resumed = yield* resumeCodeModeCall(session, call)
              // The flag off is a restart that doesn't resume Code Mode; discard the saved run so a later wait can't
              // pick it up. No notice: without the flag, restart behaviour is today's.
              if (resumed._tag === "FlagOff") return yield* discardCodeModeRun(session, sessionID, call.runID, call)
              if (resumed._tag === "Unavailable") {
                // Every snapshot this boot can't resume is discarded through the execute cancel.
                yield* discardCodeModeRun(session, sessionID, call.runID, call)
                yield* settleInterruptedCodeModeCall({ sessionID, call, notices })
                return
              }
              resumable.push({
                sessionID,
                background: {
                  id: call.runID,
                  notificationID: SessionMessage.ID.create(),
                  recovery: { kind: "codemode", sessionID, jobID: call.runID },
                  status: "running",
                },
                execute: resumed.execute,
                output: resumed.output,
                worker: CodeModeAgents.isWorkerSession(session),
                closed: closedWorker(sessionID),
                started: backgrounded(sessionID, call, call.runID),
              })
              // The resumed script still waits on the commands this call started. Its part is completed now, so the
              // sweep can no longer tell from the part alone that the script is live.
              protectCodeModeCall(protectedCalls, sessionID, call.callID)
            }),
          { discard: true },
        )
        return resumable
      })

      // The Shell of a session's Location, booted so it takes back the commands the daemon still runs for it.
      const shellOf = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        const session = yield* store.get(sessionID)
        if (!session) return undefined
        return yield* Effect.serviceOption(Shell.Service).pipe(
          instances.provide(session),
          Effect.map(Option.getOrUndefined),
          // The session's directory is gone: its commands are reported like any lost background work.
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(undefined)),
        )
      })

      // A command whose call cannot resume is stopped and released, so the daemon may forget its retained shell.
      const stopAndReleaseShell = (shell: Shell.Interface, id: ID) =>
        shell.stop(id, "killed").pipe(Effect.ignore, Effect.andThen(shell.release(id).pipe(Effect.ignore)))

      // A command a dead worker left is always stopped. Only full_codemode retains shells, so releasing one is Code
      // Mode's cleanup; a flag-off boot stops the command exactly as it did before retention existed.
      const stopDeadWorkerShell = (sessionID: SessionSchema.ID, shell: Shell.Interface, id: ID) =>
        Effect.gen(function* () {
          yield* shell.stop(id, "killed").pipe(Effect.ignore)
          if (yield* fullCodemode(sessionID)) yield* shell.release(id).pipe(Effect.ignore)
        })

      // Running commands a Code Mode script started record the execute call as `metadata.callID`. When that call will
      // not resume — its session is a dead worker, this boot refused its job, or its part is no longer running — nobody
      // waits on the command: stop it and release the retained shell. A running part whose job may still resume keeps
      // it, and a plain shell call records its own ID rather than an execute call's, so it is left to shell recovery.
      const settleCodeModeShells = Effect.fnUntraced(function* (input: {
        readonly sessionID: SessionSchema.ID
        /** The session is a dead worker: none of its calls can resume. */
        readonly dead?: boolean
        /**
         * Execute call IDs whose script job may still resume and wait on the commands it started. Only that call's
         * shells are spared; a shell another call started is settled as before.
         */
        readonly protected?: ReadonlySet<string>
        /**
         * Execute call IDs whose job this boot could not resume. Their part may still read as running, but nothing
         * will wait on it again, so its shells are stopped instead of spared.
         */
        readonly settled?: ReadonlySet<string>
      }) {
        if (!(yield* fullCodemode(input.sessionID))) return
        const shell = yield* shellOf(input.sessionID)
        if (!shell) return
        const running = (yield* shell.list()).flatMap((info) =>
          Schema.is(Schema.String)(info.metadata.callID) && info.metadata.sessionID === input.sessionID
            ? [{ id: info.id, callID: info.metadata.callID }]
            : [],
        )
        if (running.length === 0) return
        const parts = yield* db
          .select({ callID: SessionPartTable.call_id, data: SessionPartTable.data })
          .from(SessionPartTable)
          .where(
            and(
              eq(SessionPartTable.session_id, input.sessionID),
              eq(SessionPartTable.type, "tool"),
              inArray(
                SessionPartTable.call_id,
                running.map((item) => item.callID),
              ),
            ),
          )
          .all()
          .pipe(Effect.orDie)
        const calls = new Map(
          parts.flatMap((row) =>
            row.callID !== null && row.data.type === "tool" && row.data.name === "execute"
              ? [[row.callID, row.data.state.status] as const]
              : [],
          ),
        )
        yield* Effect.forEach(
          running,
          (item) => {
            const status = calls.get(item.callID)
            // A script job that may resume still waits on the command, so its call's shells stay retained.
            if (input.dead !== true && input.protected?.has(item.callID) === true) return Effect.void
            // A plain shell call records its own ID here, and no execute part has that ID, so a direct call is
            // skipped and shell recovery reattaches or settles it. A Code Mode command whose execute part is missing
            // (dropped or compacted away) is skipped for the same reason: without that part the sweep cannot tell it
            // apart from a plain shell call.
            if (status === undefined) return Effect.void
            // A running part may still be resumed and wait on the command, unless this boot has already refused
            // its job. A dead worker never resumes.
            if (!input.dead && status === "running" && input.settled?.has(item.callID) !== true) return Effect.void
            return stopAndReleaseShell(shell, item.id)
          },
          { discard: true },
        )
      })

      // A shell job the previous server left running is watched again if its command is still known (running or
      // finished during the restart); otherwise it is reported as lost.
      const recoverShellJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "shell" }>,
        notices: Notices,
        reattached: Set<string>,
      ) {
        const shell = background.status === "running" ? yield* shellOf(recovery.sessionID) : undefined
        const info =
          shell && Schema.is(ID)(recovery.shellID)
            ? yield* shell.get(recovery.shellID).pipe(Effect.option)
            : Option.none()
        if (!shell || Option.isNone(info)) return yield* recoverToolJob(background, recovery)
        reattached.add(info.value.id)
        yield* ShellTool.reattach({
          shell,
          jobs,
          sessions: notices,
          sessionID: recovery.sessionID,
          info: info.value,
          notificationID: background.notificationID,
        })
      })

      // A server that stopped (shut down or killed) during a foreground shell call leaves the call unsettled, its
      // command still running in the daemon. Settle the call as moved to the background and watch the command.
      const settleBackgroundedCalls = Effect.fnUntraced(function* (
        sessionID: SessionSchema.ID,
        notices: Notices,
        reattached: ReadonlySet<string>,
      ) {
        const calls = (yield* SessionHistory.incompleteAssistants(db, sessionID)).flatMap((message) =>
          message.type === "assistant"
            ? message.content.flatMap((part) =>
                part.type === "tool" && part.name === ShellTool.name && part.state.status === "running"
                  ? [{ assistantMessageID: message.id, part }]
                  : [],
              )
            : [],
        )
        if (calls.length === 0) return
        const shell = yield* shellOf(sessionID)
        if (!shell) return
        yield* Effect.forEach(
          calls,
          Effect.fnUntraced(function* (call) {
            const info = yield* shell.byToolCall({
              sessionID,
              assistantMessageID: call.assistantMessageID,
              callID: call.part.id,
            })
            if (!info) return
            const result = ShellTool.backgroundToolResult(info)
            if (!isReadonlyArrayNonEmpty(result.content)) return
            yield* bus.publish(SessionEvent.Tool.Success, {
              sessionID,
              assistantMessageID: call.assistantMessageID,
              id: call.part.id,
              content: result.content,
              metadata: result.metadata,
              executed: call.part.executed === true,
            })
            // Backgrounded but stopped before the call was settled: its job row was already reattached (and, for a
            // command that already finished, may even be done).
            if (reattached.has(info.id)) return
            yield* ShellTool.reattach({ shell, jobs, sessions: notices, sessionID, info })
          }),
          { discard: true },
        )
      })

      // Takes over a durable call the previous server saved: a background job of this process waits on it again, then
      // its part reports that the call moved to the background, and a notice tells the session how it ended.
      const takeOverDurable = Effect.fnUntraced(function* (input: {
        readonly session: SessionSchema.Info
        readonly tools: Tool.Interface
        readonly call: DurableCall
        readonly notices: Notices
        readonly executed: boolean
      }) {
        const tool = (yield* input.tools.list()).find((item) => item.id === input.call.name)
        if (!tool) return
        const phases = Tool.durablePhases(tool.execute)
        if (phases === undefined) return
        const data = input.call.data
        const context: Tool.Context = {
          sessionID: input.session.id,
          agent: input.session.agent ?? Agent.defaultID,
          messageID: input.call.assistantMessageID,
          id: Tool.CallID.make(input.call.callID),
          progress: () => Effect.void,
          // The wait runs outside a turn, so it cannot make nested calls.
          tool: {
            call: () =>
              Effect.fail(
                new Tool.Error({ message: `The recovered durable call ${input.call.name} cannot call other tools.` }),
              ),
          },
        }
        const settled = yield* Deferred.make<Tool.Result>()
        const info = yield* jobs.start({
          id: input.call.callID,
          type: "durable",
          title: input.call.name,
          metadata: { sessionID: input.session.id, callID: input.call.callID },
          background: true,
          run: Effect.gen(function* () {
            const result = yield* Effect.suspend(() => phases.wait(data, context))
            const normalized = yield* settle(tool, result)
            yield* Deferred.succeed(settled, result)
            return contentText(normalized.content)
          }),
          cancel: Effect.suspend(() => phases.cancel(data, context)).pipe(Effect.ignore, Effect.asVoid),
        })
        yield* bus.publish(SessionEvent.Tool.Success, {
          sessionID: input.session.id,
          assistantMessageID: input.call.assistantMessageID,
          id: input.call.callID,
          content: [{ type: "text", text: DURABLE_BACKGROUND }],
          metadata: { status: "running" },
          executed: input.executed,
        })
        yield* Effect.gen(function* () {
          const current = (yield* jobs.wait({ id: info.id })).info
          if (!current || current.status === "running") return
          const result = (yield* Deferred.isDone(settled)) ? yield* Deferred.await(settled) : undefined
          const notice = durableNotice({
            call: input.call,
            jobID: info.id,
            state: current.status,
            ...(result === undefined ? {} : { result }),
            ...(current.error === undefined ? {} : { error: current.error }),
          })
          yield* input.notices
            .synthetic({
              sessionID: input.session.id,
              description: notice.description,
              text: notice.text,
              metadata: notice.metadata,
            })
            // A deleted session has no one left to tell.
            .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
        }).pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.asVoid)
      })

      // A durable call a restarted server left running: take it over as a background job of its session.
      const recoverDurableCalls = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, notices: Notices) {
        const session = yield* store.get(sessionID)
        if (!session) return
        const calls = (yield* SessionHistory.incompleteAssistants(db, sessionID)).flatMap((message) =>
          message.type === "assistant"
            ? message.content.flatMap((part) =>
                part.type === "tool" &&
                durableTools.has(part.name) &&
                part.state.status === "running" &&
                part.state.data !== undefined
                  ? [{ assistantMessageID: message.id, part, data: part.state.data }]
                  : [],
              )
            : [],
        )
        if (calls.length === 0) return
        yield* Effect.gen(function* () {
          // Tools are durable only with full_codemode; without it a saved call is not taken over.
          if (!(yield* Flag.enabled("full_codemode"))) return
          const tools = yield* Tool.Service
          yield* Effect.forEach(
            calls,
            (call) =>
              takeOverDurable({
                session,
                tools,
                call: {
                  sessionID,
                  assistantMessageID: call.assistantMessageID,
                  callID: call.part.id,
                  name: call.part.name,
                  data: call.data,
                },
                notices,
                executed: call.part.executed === true,
              }).pipe(
                Effect.catch((error) =>
                  Effect.logWarning("failed to take over a durable tool call", {
                    sessionID,
                    callID: call.part.id,
                    error,
                  }),
                ),
              ),
            { discard: true },
          )
        }).pipe(
          instances.provide(session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.void),
        )
      })

      // Ends the work saved on running parts whose call will never be resumed, such as a dead Code Mode worker's
      // script. Each tool's cancel stops what it started; a failure only leaves the orphan to the shell sweep.
      const cancelSavedCalls = Effect.fnUntraced(function* (input: {
        readonly session: SessionSchema.Info
        readonly calls: ReadonlyArray<{
          readonly assistantMessageID: SessionMessage.ID
          readonly callID: string
          readonly name: string
          readonly data: Schema.Json
        }>
      }) {
        if (input.calls.length === 0) return
        yield* Effect.gen(function* () {
          // Saved call data only exists under full_codemode; keep flag-off boots exactly as before.
          if (!(yield* Flag.enabled("full_codemode"))) return
          const tools = yield* Tool.Service
          const available = yield* tools.list()
          yield* Effect.forEach(
            input.calls,
            (call) => {
              const tool = available.find((item) => item.id === call.name)
              if (!tool) return Effect.void
              const phases = Tool.durablePhases(tool.execute)
              if (phases === undefined) return Effect.void
              const context: Tool.Context = {
                sessionID: input.session.id,
                agent: input.session.agent ?? Agent.defaultID,
                messageID: call.assistantMessageID,
                id: Tool.CallID.make(call.callID),
                progress: () => Effect.void,
                // The cancel runs outside a turn, so it cannot make nested calls.
                tool: {
                  call: () =>
                    Effect.fail(
                      new Tool.Error({ message: "The saved call " + call.name + " cannot call other tools." }),
                    ),
                },
              }
              return Effect.suspend(() => phases.cancel(call.data, context)).pipe(
                Effect.catch((error) =>
                  Effect.logWarning("failed to cancel a saved tool call", {
                    sessionID: input.session.id,
                    tool: call.name,
                    error,
                  }),
                ),
              )
            },
            { discard: true },
          )
        }).pipe(
          instances.provide(input.session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.void),
        )
      })

      // Ends the work a dead worker left: its saved durable calls, its running execute calls, and its Code Mode shells.
      // Runs after recovery, so a script this boot took over has already protected the work it still owns.
      const cleanupDeadWorker = Effect.fnUntraced(function* (
        sessionID: SessionSchema.ID,
        notices: Notices,
        settled: Set<string>,
      ) {
        const messages = yield* SessionHistory.incompleteAssistants(db, sessionID).pipe(
          Effect.orElseSucceed(() => [] as ReadonlyArray<SessionMessage.Info>),
        )
        const calls = messages.flatMap((message) =>
          message.type === "assistant"
            ? message.content.flatMap((part) =>
                part.type === "tool" && part.name === ShellTool.name && part.state.status === "running"
                  ? [{ assistantMessageID: message.id, part }]
                  : [],
              )
            : [],
        )
        const saved = messages.flatMap((message) =>
          message.type === "assistant"
            ? message.content.flatMap((part) =>
                part.type === "tool" && part.state.status === "running" && part.state.data !== undefined
                  ? [
                      {
                        assistantMessageID: message.id,
                        callID: part.id,
                        name: part.name,
                        data: part.state.data,
                      },
                    ]
                  : [],
              )
            : [],
        )
        const session = yield* store.get(sessionID)
        if (session) yield* cancelSavedCalls({ session, calls: saved })
        // A call whose script this boot cannot resume is settled once; its notice ID is the run's, so a later boot
        // cannot admit a second notice for the same part.
        for (const call of codeModeCalls(messages).filter((call) => call.running)) {
          const key = `${sessionID}\0${call.callID}`
          if (settled.has(key)) continue
          settled.add(key)
          yield* settleInterruptedCodeModeCall({ sessionID, call, notices })
        }
        const shell = calls.length > 0 ? yield* shellOf(sessionID) : undefined
        if (shell) {
          yield* Effect.forEach(
            calls,
            (call) =>
              shell
                .byToolCall({ sessionID, assistantMessageID: call.assistantMessageID, callID: call.part.id })
                .pipe(Effect.flatMap((info) => (info ? stopDeadWorkerShell(sessionID, shell, info.id) : Effect.void))),
            { discard: true },
          )
        }
        yield* settleCodeModeShells({ sessionID, dead: true })
      })

      const deliverSubagentSafe = Effect.fnUntraced(function* (
        notices: Notices,
        notificationID: Job.Background["notificationID"],
        recovery: Extract<Job.Recovery, { kind: "subagent" }>,
        result: Pick<Job.Background, "status" | "output" | "error">,
      ) {
        yield* SubagentCompletion.deliver(notices, jobs, {
          ...result,
          recovery,
          notificationID,
        }).pipe(
          // A deleted parent owes nothing to the report; clear its row.
          Effect.catchTag("Session.NotFoundError", () => jobs.completeBackground(notificationID)),
          // Retain the outbox row for the next boot: the notification ID is
          // already owned by another item, so deleting it would lose the report.
          Effect.catchTag("Session.SyntheticConflictError", (error) =>
            Effect.logWarning("Failed to admit recovered subagent notification due to ID conflict", {
              notificationID,
              parentSessionID: recovery.parentSessionID,
              childSessionID: recovery.childSessionID,
              error,
            }),
          ),
          // One bad row must never abort the sweep for other Sessions. A deleted parent
          // is acknowledged; any other failure keeps the row for the next boot.
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.failCause(cause)
              : store.get(recovery.parentSessionID).pipe(
                  Effect.flatMap((parent) =>
                    parent === undefined
                      ? jobs.completeBackground(notificationID)
                      : Effect.logWarning("Unexpected failure delivering recovered subagent notification", {
                          notificationID,
                          parentSessionID: recovery.parentSessionID,
                          childSessionID: recovery.childSessionID,
                          cause,
                        }),
                  ),
                ),
          ),
        )
      })

      const recoverSubagent = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "subagent" }>,
        notices: Notices,
      ): Effect.fn.Return<boolean> {
        const child = yield* store.get(recovery.childSessionID)
        if (!child || child.parentID !== recovery.parentSessionID || !(yield* store.get(recovery.parentSessionID))) {
          yield* jobs.completeBackground(background.notificationID)
          return false
        }

        if (background.status !== "running") {
          // Replay the settled report using the work captured with it.
          yield* deliverSubagentSafe(notices, background.notificationID, recovery, background)
          return false
        }

        if (yield* execution.isActive(recovery.childSessionID)) return false
        // prepareResume publishes Execution.Failed directly on the bus outside the
        // coordinator, so the settle hook never reports an exhausted child.
        if (!(yield* prepareResume(recovery.childSessionID))) {
          yield* deliverSubagentSafe(notices, background.notificationID, recovery, {
            status: "error",
            error: RESUME_EXHAUSTED.message,
          })
          return false
        }
        // Defer the start until every suspended session has counted its attempt; a fast
        // resumed child settling in Phase 1 would wake its parent past that budget.
        return true
      })

      type ResumableSubagent = {
        readonly background: Job.Background
        readonly recovery: Extract<Job.Recovery, { kind: "subagent" }>
      }

      return Service.of({
        resumeSuspendedSessions: Effect.gen(function* () {
          const active = yield* execution.active
          const allPending = yield* jobs.pendingBackground
          // Dead Code Mode workers (closed or orphaned unclosed workers with no surviving script) and their
          // descendants: drop their orphaned jobs, stop any daemon shells they left running, release their claims,
          // and persist `closed: true` on orphaned workers.
          const orphanedWorkers = new Map<SessionSchema.ID, SessionSchema.Info>()
          const deadWorkerCache = new Map<SessionSchema.ID, boolean>()
          const isDeadWorkerTree = Effect.fnUntraced(function* (
            sessionID: SessionSchema.ID,
          ): Effect.fn.Return<boolean> {
            const path: Array<SessionSchema.ID> = []
            const seen = new Set<SessionSchema.ID>()
            let current: SessionSchema.ID | undefined = sessionID
            let dead = false
            while (current !== undefined) {
              const cached = deadWorkerCache.get(current)
              if (cached !== undefined) {
                dead = cached
                break
              }
              if (seen.has(current)) break
              seen.add(current)
              path.push(current)
              const session: SessionSchema.Info | undefined = yield* store.get(current)
              if (!session) break
              const marker = CodeModeAgents.sessionMarker(session.id, session.metadata)
              if (marker !== undefined) {
                if (marker.closed === true) {
                  dead = true
                  break
                }
                if (!active.has(session.id) && !CodeModeAgents.isOpenWorker(session.id)) {
                  orphanedWorkers.set(session.id, session)
                  dead = true
                  break
                }
              }
              current = session.parentID
            }
            for (const id of path) deadWorkerCache.set(id, dead)
            return dead
          })
          // Classify before recovering and clean up only afterwards: recovery takes over the Code Mode scripts it can,
          // and what it could not resume is what the dead-worker sweep settles.
          const pending: Job.Background[] = []
          const deadPending: Job.Background[] = []
          for (const background of allPending) {
            const recovery = background.recovery
            const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
            const dead =
              (yield* isDeadWorkerTree(owner)) ||
              (recovery.kind === "subagent" && (yield* isDeadWorkerTree(recovery.childSessionID)))
            if (dead) deadPending.push(background)
            else pending.push(background)
          }
          // Suspended sessions a dead worker owns: none of their calls can resume, so Code Mode recovery skips them
          // and the sweep below cleans them.
          const deadSessions: SessionSchema.ID[] = []
          for (const sessionID of yield* store.listSuspended()) {
            if (active.has(sessionID) || !(yield* isDeadWorkerTree(sessionID))) continue
            deadSessions.push(sessionID)
          }
          const children = new Set(
            pending.flatMap((background) =>
              background.status === "running" && background.recovery.kind === "subagent"
                ? [background.recovery.childSessionID]
                : [],
            ),
          )
          yield* store.releaseOrphanedChildClaims()
          // Job.cancel persists the cancellation before interrupting the execution. A crash
          // in between leaves its claim behind. Settlement writes an error to the
          // outbox atomically with release; such an older report can coexist with a new claim.
          for (const { status, recovery, error } of pending) {
            if (status !== "cancelled" || recovery.kind !== "subagent" || error !== undefined) continue
            if (!active.has(recovery.childSessionID) && !children.has(recovery.childSessionID)) {
              yield* store.release(recovery.childSessionID)
            }
          }
          // Early notices wait for recovery's accounting, including Sessions that exhaust their budget. Dead workers
          // are left out: their calls are cleaned below, never resumed.
          const deadSessionIDs = new Set(deadSessions)
          const suspended = new Set(
            [...(yield* store.listSuspended()), ...children].filter(
              (sessionID) => !active.has(sessionID) && !deadSessionIDs.has(sessionID),
            ),
          )
          const state = { defer: true }
          const marked = yield* db
            .selectDistinct({ sessionID: SessionInboxTable.session_id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.wake_on_restart, true))
            .all()
            .pipe(Effect.orDie)
          const wakes = new Set(marked.map((row) => row.sessionID).filter((id) => !suspended.has(id)))
          yield* Effect.addFinalizer(() =>
            Effect.gen(function* () {
              state.defer = false
              yield* Effect.forEach(wakes, (sessionID) => Effect.ignoreCause(wake(sessionID)), { discard: true })
              suspended.clear()
            }),
          )
          // Hold notice wakes until every suspended session has counted its attempt, so a woken
          // child cannot settle mid-sweep and wake its parent past that budget.
          const notices: Notices = {
            synthetic: (input) =>
              sessions.synthetic({ ...input, resume: false }).pipe(
                Effect.tap(() => {
                  // A notice that asks for no wake stays in the inbox; a torn-down or worker session is not revived.
                  if (input.resume === false) return Effect.void
                  if (suspended.has(input.sessionID)) return Effect.void
                  if (!state.defer) return wake(input.sessionID)
                  wakes.add(input.sessionID)
                  return Effect.void
                }),
                Effect.uninterruptible,
              ),
          }
          const recoverable = Effect.fnUntraced(function* (background: Job.Background) {
            return (yield* jobs.get(background.id))?.status !== "running"
          })
          // Shell and tool outcomes first, then calls a killed server left unsettled, and only then recovered children,
          // whose first resume would otherwise fail their own unsettled shell calls.
          const reattached = new Set<string>()
          const pendingIDs = new Set(pending.map((item) => item.id))
          const protectedCodeModeCalls = new Map<SessionSchema.ID, Set<string>>()
          const resumableScripts: ResumableCodeModeScript[] = []
          // The exact runs this boot takes over, and the session each belongs to.
          const resumedRunSessions = new Map<string, SessionSchema.ID>()
          const recoveredScriptJobs = new Set<string>()
          const recoveredScriptSessions = new Set<SessionSchema.ID>()

          const recoverCodeModeJobs = (backgrounds: Iterable<Job.Background>) =>
            Effect.forEach(
              backgrounds,
              Effect.fnUntraced(function* (background) {
                if (recoveredScriptJobs.has(background.id)) return
                recoveredScriptJobs.add(background.id)
                const recovery = background.recovery
                if (recovery.kind !== "codemode" || !(yield* recoverable(background))) return
                const script = yield* recoverCodeModeJob(background, recovery)
                if (script === undefined) return
                resumedRunSessions.set(background.id, recovery.sessionID)
                resumableScripts.push(script)
              }),
              { discard: true },
            )
          const recoverCodeModeSession = (sessionIDs: Iterable<SessionSchema.ID>) =>
            Effect.forEach(
              sessionIDs,
              (sessionID) => {
                if (recoveredScriptSessions.has(sessionID)) return Effect.void
                recoveredScriptSessions.add(sessionID)
                return recoverCodeModeCalls(sessionID, notices, pendingIDs, protectedCodeModeCalls).pipe(
                  Effect.tap((scripts) =>
                    Effect.sync(() => {
                      for (const script of scripts) {
                        resumedRunSessions.set(script.background.id, sessionID)
                        resumableScripts.push(script)
                      }
                    }),
                  ),
                  Effect.catch((error) =>
                    Effect.logWarning("failed to resume a Code Mode script", { sessionID, error }),
                  ),
                )
              },
              { discard: true },
            )

          // Code Mode resume runs before the dead-worker and shell sweeps: a script this boot takes over still owns
          // the calls and commands it started, while one that cannot resume is reported and discarded here. Collect
          // each script it will run instead of starting it yet: an agent() child is classified and cleaned up before
          // the resumed script can wait on it again.
          yield* recoverCodeModeJobs(pending)
          // A foreground execute leaves no job row, so its running call is recovered from its snapshot. A handoff can
          // also settle the job before its row is written, leaving only that call and the saved data.
          yield* recoverCodeModeSession(suspended)

          // A durable agent() child has nobody else to run it: only the wait of the exact run that started it
          // reconnects to it. Keep such a child's claim and marker so that wait can resume it, while an agent.start()
          // worker, and a child whose own run did not resume, stays dead.
          const keptAgentChild = (session: SessionSchema.Info) => {
            const marker = CodeModeAgents.sessionMarker(session.id, session.metadata)
            return (
              marker?.kind === "agent" &&
              marker.runID !== undefined &&
              marker.closed !== true &&
              session.parentID !== undefined &&
              resumedRunSessions.get(marker.runID) === session.parentID
            )
          }

          // A kept child was classified dead only because no surviving run was known to wait on it yet. Recover it
          // as an ordinary suspended session before any resumed parent waits on it: its own scripts, saved calls and
          // pending jobs, or the turn would settle them as interrupted. Round by round, because a child's resumed
          // script can keep its own agent() children too.
          const adoptedAgentChildren = new Set<SessionSchema.ID>()
          while (true) {
            const candidates = new Map<SessionSchema.ID, SessionSchema.Info>()
            for (const sessionID of deadSessions) {
              if (adoptedAgentChildren.has(sessionID)) continue
              const session = yield* store.get(sessionID)
              if (session) candidates.set(sessionID, session)
            }
            for (const session of orphanedWorkers.values()) {
              if (!adoptedAgentChildren.has(session.id)) candidates.set(session.id, session)
            }
            const adopted = [...candidates.values()].filter(keptAgentChild)
            if (adopted.length === 0) break
            const adoptedIDs = new Set(adopted.map((session) => session.id))
            for (const session of adopted) {
              adoptedAgentChildren.add(session.id)
              deadSessionIDs.delete(session.id)
              suspended.add(session.id)
            }
            yield* recoverCodeModeSession(adoptedIDs)
            const moved: Job.Background[] = []
            for (let index = deadPending.length - 1; index >= 0; index--) {
              const background = deadPending[index]!
              const recovery = background.recovery
              const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
              if (!adoptedIDs.has(owner)) continue
              deadPending.splice(index, 1)
              pending.push(background)
              pendingIDs.add(background.id)
              moved.push(background)
            }
            yield* recoverCodeModeJobs(moved)
            // The kept child's own foreground calls settle before its parent's wait resumes the turn.
            yield* Effect.forEach(
              adoptedIDs,
              (sessionID) =>
                Effect.all([
                  settleBackgroundedCalls(sessionID, notices, reattached).pipe(
                    Effect.catch((error) =>
                      Effect.logWarning("failed to settle backgrounded shell calls", { sessionID, error }),
                    ),
                  ),
                  recoverDurableCalls(sessionID, notices).pipe(
                    Effect.catch((error) =>
                      Effect.logWarning("failed to take over durable tool calls", { sessionID, error }),
                    ),
                  ),
                ]),
              { discard: true },
            )
          }
          // Dead-worker and shell cleanup now that recovery has taken over what it could.
          const interruptedCodeModeCalls = new Set<string>()
          for (const background of deadPending) {
            const recovery = background.recovery
            if (recovery.kind === "codemode") {
              // The worker's script job names the run its saved call left behind, even when the call's part was
              // already settled at shutdown. Discard it through the execute cancel like a dead session's saved calls.
              const session = yield* store.get(recovery.sessionID)
              const call = yield* codeModeCallForRun(recovery.sessionID, background.id)
              if (session) {
                yield* cancelSavedCalls({
                  session,
                  calls: [
                    {
                      assistantMessageID: call?.messageID ?? SessionMessage.ID.create(),
                      callID: call?.callID ?? background.id,
                      name: "execute",
                      data: { runID: background.id },
                    },
                  ],
                })
                const key = `${recovery.sessionID}\0${call?.callID}`
                if (call?.running && !interruptedCodeModeCalls.has(key)) {
                  interruptedCodeModeCalls.add(key)
                  yield* settleInterruptedCodeModeCall({ sessionID: recovery.sessionID, call, notices })
                }
              }
            }
            if (recovery.kind === "shell" && background.status === "running") {
              const shell = yield* shellOf(recovery.sessionID)
              if (shell && Schema.is(ID)(recovery.shellID))
                yield* stopDeadWorkerShell(recovery.sessionID, shell, recovery.shellID)
            }
            if (recovery.kind === "subagent" && !active.has(recovery.childSessionID)) {
              yield* store.release(recovery.childSessionID)
            }
            yield* jobs.completeBackground(background.notificationID)
          }
          for (const sessionID of deadSessions) {
            const session = yield* store.get(sessionID)
            // The resumed script still waits on this child: it already resumed as a living session, so keep its
            // claim and in-flight work for that wait instead of cleaning it up as dead.
            if (session && keptAgentChild(session)) continue
            yield* cleanupDeadWorker(sessionID, notices, interruptedCodeModeCalls)
            yield* store.release(sessionID)
          }
          for (const session of orphanedWorkers.values()) {
            if (keptAgentChild(session)) continue
            if (!deadSessionIDs.has(session.id)) yield* cleanupDeadWorker(session.id, notices, interruptedCodeModeCalls)
            yield* sessions
              .setMetadata({
                sessionID: session.id,
                metadata: {
                  ...(session.metadata ?? {}),
                  [CodeModeAgents.METADATA_KEY]: { childID: session.id, structured: false, closed: true },
                },
              })
              .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
          }
          // Every script and child is classified: a resumed script may now wait on its agent() children. Start the
          // deepest children first (recovery appends them after the parent that kept them), so a kept child's call is
          // settled before its parent's wait resumes that child.
          yield* Effect.forEach(
            [...resumableScripts].reverse(),
            (script) =>
              CodeModeJob.resume({
                jobs,
                notices,
                output: script.output,
                scope,
                background: script.background,
                sessionID: script.sessionID,
                worker: script.worker,
                closed: script.closed,
                execute: script.execute,
                started: script.started,
              }),
            { discard: true },
          )
          // A script job this boot actually resumed still waits on the commands its script started. The job record
          // carries only its run ID, so map each live job to the execute call that owns those shells. Read after
          // recovery: a job that could not resume was reported and discarded, and its shells must be settled.
          const liveCodeModeJobs = new Set<string>()
          const settledCodeModeCalls = new Set<string>()
          for (const background of pending) {
            if (background.recovery.kind !== "codemode") continue
            const call = yield* codeModeCallForRun(background.recovery.sessionID, background.id)
            const live = background.status === "running" && (yield* jobs.get(background.id))?.status === "running"
            if (!live) {
              // The job did not survive recovery: its call was reported interrupted, so nothing waits on its shells.
              if (call !== undefined) settledCodeModeCalls.add(call.callID)
              continue
            }
            liveCodeModeJobs.add(background.id)
            if (call !== undefined)
              protectCodeModeCall(protectedCodeModeCalls, background.recovery.sessionID, call.callID)
          }
          // Shell, video and directly durable jobs resume after the Code Mode sweep. Recovered children start later
          // still, so their first resume cannot fail on an unsettled shell call of their own.
          yield* Effect.forEach(
            pending,
            Effect.fnUntraced(function* (background) {
              const recovery = background.recovery
              if (recovery.kind === "subagent" || recovery.kind === "codemode") return
              if (!(yield* recoverable(background))) return
              if (recovery.kind === "shell") return yield* recoverShellJob(background, recovery, notices, reattached)
              if (recovery.kind === "video") return yield* recoverVideoJob(background, recovery, notices)
              yield* recoverToolJob(background, recovery)
            }),
            { discard: true },
          )
          // Sessions whose script job did not resume but which may still own retained Code Mode shells.
          const settledCodeModeSessions = new Set(
            pending.flatMap((background) =>
              background.recovery.kind === "codemode" && !liveCodeModeJobs.has(background.id)
                ? [background.recovery.sessionID]
                : [],
            ),
          )
          yield* Effect.forEach(
            suspended,
            (sessionID) =>
              // The sweep runs after the other recovery: taking over a durable call settles its part, and the Code
              // Mode shell sweep must see that final status.
              Effect.all([
                settleBackgroundedCalls(sessionID, notices, reattached).pipe(
                  Effect.catch((error) =>
                    Effect.logWarning("failed to settle backgrounded shell calls", { sessionID, error }),
                  ),
                ),
                recoverDurableCalls(sessionID, notices).pipe(
                  Effect.catch((error) =>
                    Effect.logWarning("failed to take over durable tool calls", { sessionID, error }),
                  ),
                ),
              ]).pipe(
                // Read the protection after recovery: a call resumed in this pass is protected only now.
                Effect.andThen(
                  Effect.suspend(() =>
                    settleCodeModeShells({
                      sessionID,
                      protected: protectedCodeModeCalls.get(sessionID),
                      settled: settledCodeModeCalls,
                    }),
                  ).pipe(
                    Effect.catch((error) =>
                      Effect.logWarning("failed to settle orphaned Code Mode shells", { sessionID, error }),
                    ),
                  ),
                ),
              ),
            { discard: true },
          )
          // A session that is not suspended can still own retained Code Mode shells after its script job ended. A
          // session can also have both a settled job and a resumable one; only the resumable call's shells are spared.
          yield* Effect.forEach(
            settledCodeModeSessions,
            (sessionID) =>
              suspended.has(sessionID)
                ? Effect.void
                : settleCodeModeShells({
                    sessionID,
                    protected: protectedCodeModeCalls.get(sessionID),
                    settled: settledCodeModeCalls,
                  }).pipe(
                    Effect.catch((error) =>
                      Effect.logWarning("failed to settle orphaned Code Mode shells", { sessionID, error }),
                    ),
                  ),
            { discard: true },
          )
          const resumable: ResumableSubagent[] = []
          yield* Effect.forEach(
            pending,
            Effect.fnUntraced(function* (background) {
              const recovery = background.recovery
              if (recovery.kind !== "subagent" || !(yield* recoverable(background))) return
              if (yield* recoverSubagent(background, recovery, notices)) resumable.push({ background, recovery })
            }),
            { discard: true },
          )

          // A directly driven child can also settle and wake its parent. Account for every
          // claimed execution before starting any of them, leaving running jobs to SubagentJob.
          const resumed = yield* execution.active
          const direct = yield* Effect.filter(
            (yield* store.listSuspended()).filter((sessionID) => !resumed.has(sessionID) && !children.has(sessionID)),
            Effect.fnUntraced(function* (sessionID) {
              // A Code Mode child is never resumed by this loop. An agent.start() worker has nobody awaiting it after
              // a restart, and a durable agent() child is resumed by the wait of the script whose run this boot took
              // over. That wait needs the child's claim and marker, so release only a child without a resumed script.
              const session = yield* store.get(sessionID)
              if (
                session &&
                CodeModeAgents.sessionMarker(session.id, session.metadata) !== undefined &&
                !CodeModeAgents.isOpenWorker(session.id)
              ) {
                suspended.delete(sessionID)
                if (!keptAgentChild(session)) yield* store.release(sessionID)
                return false
              }
              return yield* prepareResume(sessionID)
            }),
          )
          yield* Effect.forEach(
            direct,
            Effect.fnUntraced(function* (sessionID) {
              suspended.delete(sessionID)
              yield* execution.resume(sessionID, { continued: true }).pipe(Effect.ignore, Effect.forkIn(scope))
            }),
            { concurrency: "unbounded", discard: true },
          )

          // Start children only now: their settlement reports wake parents, so the parent's
          // restart budget must already be charged. SessionExecution's settle hook owns the
          // report, so no jobs.wait observer is needed.
          yield* Effect.forEach(
            resumable,
            Effect.fnUntraced(function* ({ background, recovery }) {
              yield* SubagentJob.start(jobs, execution, recovery, {
                notificationID: background.notificationID,
                continued: true,
              })
              suspended.delete(recovery.childSessionID)
            }),
            { discard: true },
          )
        }).pipe(Effect.scoped),
      })
    }),
  )

export const node = makeGlobalNode({
  service: Service,
  layer: layer(),
  deps: [
    SessionStore.node,
    SessionExecution.node,
    Bus.node,
    Job.node,
    Session.node,
    Instance.node,
    Database.node,
    Shell.daemonNode,
    CodeModeSnapshotFile.node,
  ],
})
