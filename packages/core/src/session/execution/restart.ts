export * as SessionRestart from "./restart.js"

import { Cause, Clock, Context, Effect, Exit, Layer, Option, Schema } from "effect"
import { isReadonlyArrayNonEmpty } from "effect/Array"
import { and, asc, eq, inArray, sql } from "drizzle-orm"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { ID } from "@opencode/schema/shell"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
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
import { CodeModeRepl } from "../../codemode/repl.js"
import { CodeModeSnapshotFile } from "../../codemode/snapshot-file.js"
import { CodeModeSnapshots } from "../../codemode/snapshots.js"
import { Session } from "../../session.js"
import { SessionContext } from "../context.js"
import { Shell } from "../../shell.js"
import { ImageGenerateTool } from "../../tool/plugin/image-generate.js"
import { ShellTool } from "../../tool/plugin/shell.js"
import { VideoGenerateTool } from "../../tool/plugin/video-generate.js"
import { VideoGeneration } from "../../video-generation.js"
import { SessionDoorbell } from "../doorbell.js"
import { SessionEvent } from "../event.js"
import { SessionExecution } from "../execution.js"
import { ExecutionPlane } from "../execution-plane.js"
import { SessionHistory } from "../history.js"
import { SessionInbox } from "../inbox.js"
import { SessionMessage } from "../message.js"
import { SessionSchema } from "../schema.js"
import { SessionStore } from "../store.js"
import { SessionPartTable, SessionTable } from "../sql.js"
import { ShellResult } from "../../shell/result.js"
import { Tool } from "../../tool.js"
import { ToolOutput } from "../../tool-output.js"
import { SubagentCompletion } from "../subagent-completion.js"
import { SubagentJob } from "../subagent-job.js"
import { SessionStopTree } from "../stop-tree.js"
import { SessionSynthetic } from "../synthetic.js"

const CONTINUE_AFTER_SERVER_RESTART =
  "The server restarted while you were working. Continue from where you left off without repeating completed work."

const RESUME_EXHAUSTED = {
  type: "aborted",
  message: "Execution was interrupted repeatedly and will not be resumed automatically.",
} as const

export interface Options {
  /**
   * Times a single turn may be resumed before it is terminalized instead.
   * The counter is durable and only a terminal event resets it, so a turn
   * that keeps dying cannot crash-loop across restarts. Turns that complete
   * never accumulate: the budget is per-turn, not per-session.
   */
  readonly maxAttempts?: number
}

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

/** Running shell tool calls in `messages`, paired with the assistant message that holds each. */
const runningShellCalls = (messages: ReadonlyArray<SessionMessage.Info>) =>
  messages.flatMap((message) =>
    message.type === "assistant"
      ? message.content.flatMap((part) =>
          part.type === "tool" && part.name === ShellTool.name && part.state.status === "running"
            ? [{ assistantMessageID: message.id, part }]
            : [],
        )
      : [],
  )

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
      const plane = yield* Effect.serviceOption(ExecutionPlane.Service).pipe(
        Effect.map(Option.getOrElse(ExecutionPlane.fallback)),
      )
      const execution = yield* SessionExecution.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const inbox = yield* SessionInbox.Service
      const instances = yield* Instance.Service
      const snapshots = yield* CodeModeSnapshots.Service
      const repl = yield* CodeModeRepl.Service
      const db = (yield* Database.Service).db
      const scope = yield* Effect.scope
      const maxAttempts = options?.maxAttempts ?? DEFAULT_MAX_ATTEMPTS

      const abandonOwned = (sessionID: SessionSchema.ID) =>
        store.claimOwned(sessionID, plane).pipe(
          Effect.andThen((generation) => store.abandonOwned(sessionID, plane, generation)),
          Effect.catchTag("Session.OwnerUnavailable", () => Effect.succeed(false)),
          Effect.asVoid,
        )
      const releaseTerminal = (sessionID: SessionSchema.ID, generation: number) =>
        store.assertOwned(sessionID, plane, generation).pipe(
          Effect.andThen(() => store.abandonOwned(sessionID, plane, generation)),
          Effect.flatMap((abandoned) =>
            abandoned ? Effect.void : Effect.fail(new SessionStore.OwnerUnavailable({ sessionID, ownerID: plane.id })),
          ),
        )
      type CleanupClaim = {
        readonly sessionID: SessionSchema.ID
        readonly generation: number
        readonly releaseAfter: boolean
      }
      const releaseCleanupClaims = (claims: ReadonlyArray<CleanupClaim>) =>
        Effect.forEach(
          claims.filter((claim) => claim.releaseAfter),
          (claim) => store.releaseOwned(claim.sessionID, plane, claim.generation).pipe(Effect.asVoid),
          { discard: true },
        )
      const assertCleanupClaims = (claims: ReadonlyArray<CleanupClaim>) =>
        Effect.forEach(claims, (claim) => store.assertOwned(claim.sessionID, plane, claim.generation), {
          discard: true,
        })
      const withCleanupClaims = <A>(
        sessionIDs: ReadonlyArray<SessionSchema.ID>,
        effect:
          | Effect.Effect<A, SessionStore.OwnerUnavailable>
          | ((claims: ReadonlyArray<CleanupClaim>) => Effect.Effect<A, SessionStore.OwnerUnavailable>),
      ) =>
        Effect.gen(function* () {
          const claims: CleanupClaim[] = []
          for (const sessionID of new Set(sessionIDs)) {
            const before = yield* db
              .select({ suspended: SessionTable.time_suspended })
              .from(SessionTable)
              .where(eq(SessionTable.id, sessionID))
              .get()
              .pipe(Effect.orDie)
            // Deleted Sessions need no claim; their orphaned recovery markers still require acknowledgement.
            if (!before) continue
            const claim = yield* store.claimOwned(sessionID, plane).pipe(
              Effect.map(
                (generation): CleanupClaim => ({
                  sessionID,
                  generation,
                  releaseAfter: before.suspended === null,
                }),
              ),
              Effect.catchTag("Session.OwnerUnavailable", () => Effect.succeed(undefined)),
            )
            if (!claim) {
              yield* releaseCleanupClaims(claims)
              return undefined
            }
            claims.push(claim)
          }
          const guarded = typeof effect === "function" ? effect(claims) : effect
          return yield* guarded.pipe(
            Effect.tap(() => assertCleanupClaims(claims)),
            Effect.catchTag("Session.OwnerUnavailable", () => Effect.succeed(undefined)),
            Effect.ensuring(releaseCleanupClaims(claims)),
          )
        })
      const liveForeign = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        const row = yield* db
          .select({
            owner: SessionTable.execution_owner,
            generation: SessionTable.execution_owner_generation,
            heartbeat: SessionTable.execution_heartbeat_expires_at,
          })
          .from(SessionTable)
          .where(eq(SessionTable.id, sessionID))
          .get()
          .pipe(Effect.orDie)
        if (!row?.owner) return false
        const now = yield* Clock.currentTimeMillis
        const registered = yield* store.ownerLiveness(row.owner, row.generation ?? 0)
        const live = registered ?? (row.heartbeat ?? 0) > now
        return live && row.owner !== plane.id
      })
      const listRecoverableSuspended = (): Effect.Effect<ReadonlyArray<SessionSchema.ID>> =>
        store
          .listSuspended()
          .pipe(
            Effect.flatMap((sessionIDs) =>
              Effect.forEach(
                sessionIDs,
                (sessionID) => liveForeign(sessionID).pipe(Effect.map((foreign) => ({ sessionID, foreign }))),
                { concurrency: "unbounded" },
              ).pipe(Effect.map((rows) => rows.filter((row) => !row.foreign).map((row) => row.sessionID))),
            ),
          )

      const { stopTree } = SessionStopTree.make(sessions, jobs)

      // The boot-only Code Mode cleanup depends on data and retained shells that only full_codemode writes.
      const fullCodemode = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
        const session = yield* store.get(sessionID)
        if (!session) return false
        return yield* Flag.enabled("full_codemode").pipe(
          instances.provide(session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(false)),
        )
      })

      const prepareResume = (sessionID: SessionSchema.ID) =>
        Effect.gen(function* () {
          // Durable before the resume runs, so a crash inside the resumed turn is
          // counted by the next sweep and the budget cannot be dodged.
          const accounted = yield* store.countResumeOwned(sessionID, plane)
          if (accounted === undefined) return "skip" as const
          const { attempts, generation } = accounted
          if (attempts > maxAttempts) {
            // Terminalize instead: the release hook clears the claim, resets the counter and
            // silences the doorbell atomically with the terminal event.
            yield* bus.publish(
              SessionEvent.Execution.Failed,
              { sessionID, error: RESUME_EXHAUSTED },
              {
                commit: () => releaseTerminal(sessionID, generation),
              },
            )
            return "exhausted" as const
          }
          yield* bus.publish(
            SessionEvent.Synthetic,
            {
              sessionID,
              text: CONTINUE_AFTER_SERVER_RESTART,
              description: "Continuing after restart",
              metadata: { notice: "restart" },
            },
            { commit: () => store.assertOwned(sessionID, plane, generation) },
          )
          return "resume" as const
        }).pipe(Effect.catchTag("Session.OwnerUnavailable", () => Effect.succeed("skip" as const)))

      // Upgrade → downgrade → re-upgrade: older binaries still mark restarts with wake_on_restart and ignore
      // session_v2.doorbell, so transfer any wakes they wrote before recovering anything.
      const transferWakeOnRestart = Effect.fnUntraced(function* () {
        yield* db
          .transaction(() =>
            Effect.gen(function* () {
              yield* db.run(sql`
                UPDATE session_v2
                SET doorbell = 1, time_updated = time_updated
                WHERE id IN (SELECT session_id FROM session_inbox WHERE wake_on_restart = 1)
              `)
              yield* db.run(sql`UPDATE session_inbox SET wake_on_restart = 0 WHERE wake_on_restart = 1`)
            }),
          )
          .pipe(Effect.orDie)
      })

      const restartMessage = (
        background: Job.Background,
        recovery: Exclude<Job.Recovery, { kind: "subagent" }>,
        failure?: string,
      ) => {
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
              ? `Video request for ${recovery.path} couldn't be saved after the server restarted: ${failure ?? "an unexpected recovery error"}.`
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
        notices: Notices,
        /** A Code Mode interruption notice wakes its idle owner, which has no execution left to report it. */
        notice?: { readonly resume: boolean },
        /** Why a still-running video job could not be recovered, reported instead of guessing a cause. */
        failure?: string,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        const noticeEffect = notices.synthetic({
          id: background.notificationID,
          sessionID: recovery.sessionID,
          ...restartMessage(background, recovery, failure),
          // Restart notices must not revive idle owners of long-lived background tools.
          // Interrupted executions resume separately after their notices are admitted.
          resume: notice?.resume ?? false,
        })
        const delivered = yield* Effect.andThen(guard, noticeEffect).pipe(
          Effect.as(true),
          Effect.catchTags({
            "Session.OwnerUnavailable": () => Effect.succeed(false),
            // The owner may be deleted after the pending row was read; the notice is owed
            // to nobody, so acknowledge the row instead of failing the whole sweep.
            "Session.NotFoundError": () => Effect.succeed(true),
            // Retain the owner's row: the conflict proves another item already owns the ID,
            // so deleting it would lose the notice without admitting anything.
            "Session.SyntheticConflictError": (error) =>
              Effect.logWarning("Failed to admit recovered tool notification due to ID conflict", {
                notificationID: background.notificationID,
                sessionID: recovery.sessionID,
                error,
              }).pipe(Effect.as(false)),
          }),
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
        yield* guard
        yield* jobs.completeBackground(background.notificationID)
        return delivered
      })

      // The video service keeps polling a running video itself, here or in another server, so the tool's wait, copy and
      // notice just continue. Without the session's Location it is reported as lost.
      const recoverVideoJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "video" }>,
        notices: Notices,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        if (background.status !== "running")
          return yield* recoverToolJob(background, recovery, notices, undefined, undefined, guard)
        const session = yield* store.get(recovery.sessionID)
        if (!session)
          return yield* recoverToolJob(background, recovery, notices, undefined, "its session no longer exists", guard)
        const optional = <I, S>(service: Context.Service<I, S>) =>
          Effect.map(Effect.serviceOption(service), Option.getOrUndefined)
        const recovered = yield* Effect.all([
          optional(VideoGeneration.Service),
          optional(BlobStore.Service),
          optional(Environment.Service),
          optional(Environments.Service),
          optional(FileAccess.Service),
          optional(Permission.Service),
        ]).pipe(
          instances.provide(session),
          Effect.map((services) => ({ _tag: "Available" as const, services })),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () =>
            Effect.succeed({ _tag: "DirectoryNotFound" as const }),
          ),
        )
        if (recovered._tag === "DirectoryNotFound")
          return yield* recoverToolJob(
            background,
            recovery,
            notices,
            undefined,
            "its project folder no longer exists",
            guard,
          )
        const [videos, blobs, environment, environments, access, permission] = recovered.services
        if (!videos || !blobs || !environment)
          return yield* recoverToolJob(background, recovery, notices, undefined, "an unexpected recovery error", guard)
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
          callID: recovery.callID ?? recovery.target?.callID ?? "",
        }
        if (!recovery.target) {
          yield* guard
          return yield* VideoGenerateTool.track({ ...trackBase, files: environment.files })
        }
        if (!environments || !access || !permission)
          return yield* recoverToolJob(background, recovery, notices, undefined, "an unexpected recovery error", guard)
        const target = recovery.target
        const environmentOf = (id: Environment.ID) =>
          id === environment.id ? Effect.succeed(environment) : environments.get(id)
        const targetEnvironment = yield* environmentOf(target.base.environment.id)
        const cwd = target.cwd
          ? { absolute: target.cwd.absolute, environment: yield* environmentOf(target.cwd.environment.id) }
          : undefined
        yield* guard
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
        /** The execute call the script runs, whose started commands the shell sweep must spare. */
        readonly callID: string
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
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        // The cancel runs under the call's own ID when its part is known; otherwise under a fresh ID, since the saved
        // run records its own call inside the snapshot.
        const messageID = call?.messageID ?? SessionMessage.ID.create()
        const callID = Tool.CallID.make(call?.callID ?? runID)
        if (session) {
          const discarded = yield* Effect.gen(function* () {
            yield* guard
            // Cold-boot Locations activate plugins asynchronously; wait so a plugin's durable tool is registered.
            const plugins = yield* Plugin.Service
            yield* plugins.awaitActivation
            yield* guard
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
        yield* guard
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
      const failCodeModeCall = (
        sessionID: SessionSchema.ID,
        call: CodeModeCall,
        guard?: Effect.Effect<void, SessionStore.OwnerUnavailable>,
      ) =>
        (guard ? Bus.fenced(bus, guard) : bus).publish(SessionEvent.Tool.Failed, {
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

      // A resumed script, with the call it runs so the shell sweep knows which started commands it still waits on.
      const makeResumable = (input: {
        readonly session: SessionSchema.Info
        readonly sessionID: SessionSchema.ID
        readonly background: Job.Background
        readonly call: CodeModeCall
        readonly resumed: ResumedCodeMode
      }): ResumableCodeModeScript => ({
        sessionID: input.sessionID,
        callID: input.call.callID,
        background: input.background,
        execute: input.resumed.execute,
        output: input.resumed.output,
        worker: CodeModeAgents.isWorkerSession(input.session),
        closed: closedWorker(input.sessionID),
        started: backgrounded(input.sessionID, input.call, input.background.id),
      })

      // A job this boot refuses: discard its run, replay its settled report, and settle its running part once so a
      // later boot cannot report it again. The call is recorded as settled, so the shell sweep stops the commands it
      // started instead of sparing them for a job that will never wait on them.
      const failJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "codemode" }>,
        session: SessionSchema.Info | undefined,
        call: CodeModeCall | undefined,
        settled: Set<string>,
        notices: Notices,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        yield* guard
        yield* discardCodeModeRun(session, recovery.sessionID, background.id, call, guard)
        yield* guard
        // A running job this boot cannot resume has no execution left to report it, so its interruption notice wakes
        // an idle non-worker like the job's own delivery would. A worker is never revived, and with the flag off the
        // notice stays admit-only for every background tool.
        const resume =
          background.status === "running" &&
          session !== undefined &&
          !CodeModeAgents.isWorkerSession(session) &&
          (yield* fullCodemode(session.id))
        const delivered = yield* recoverToolJob(background, recovery, notices, { resume }, undefined, guard)
        if (call === undefined) return
        settled.add(call.callID)
        yield* guard
        if (delivered && call.running) yield* failCodeModeCall(recovery.sessionID, call, guard)
      })

      const recoverCodeModeJob = Effect.fnUntraced(function* (
        background: Job.Background,
        recovery: Extract<Job.Recovery, { kind: "codemode" }>,
        settled: Set<string>,
        notices: Notices,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ): Effect.fn.Return<ResumableCodeModeScript | undefined, SessionStore.OwnerUnavailable> {
        const session = yield* store.get(recovery.sessionID)
        if (!session) {
          yield* failJob(background, recovery, undefined, undefined, settled, notices, guard)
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
        // Settle the part with the notice, so a second crash before the turn resumes cannot report it again.
        if (background.status !== "running" || found === undefined) {
          yield* failJob(background, recovery, session, found, settled, notices, guard)
          return
        }
        const resumed = yield* resumeCodeModeCall(session, found)
        if (resumed._tag !== "Resumed") {
          yield* failJob(background, recovery, session, found, settled, notices, guard)
          return
        }
        return makeResumable({ session, sessionID: recovery.sessionID, background, call: found, resumed })
      })

      // Reports a script this boot will not resume and settles its running call as interrupted. The notice ID is the
      // run's own, so a later boot that still sees the part cannot admit a second one. A worker's owner waits on its
      // result, so its notice stays admit-only instead of waking a worker nobody asked for.
      const settleInterruptedCodeModeCall = Effect.fnUntraced(function* (input: {
        readonly sessionID: SessionSchema.ID
        readonly call: CodeModeCall
        readonly notices: Notices
        readonly resume: boolean
        readonly guard?: Effect.Effect<void, SessionStore.OwnerUnavailable>
      }): Effect.fn.Return<boolean, SessionStore.OwnerUnavailable> {
        if (input.guard) yield* input.guard
        const delivered = yield* input.notices
          .synthetic({
            id: CodeModeJob.noticeID(input.call.runID),
            sessionID: input.sessionID,
            ...CodeModeJob.notice({ id: input.call.runID, status: "running" }),
            resume: input.resume,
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
        if (input.guard) yield* input.guard
        yield* failCodeModeCall(input.sessionID, input.call, input.guard)
        return true
      })

      // A handoff's suspend can end the foreground job before its row is written, leaving only the call's saved data.
      // Resume that call as a new job with the run's ID, or report it interrupted when no snapshot survives.
      const recoverCodeModeCalls = Effect.fnUntraced(function* (
        sessionID: SessionSchema.ID,
        notices: Notices,
        pending: ReadonlySet<string>,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ): Effect.fn.Return<ReadonlyArray<ResumableCodeModeScript>, SessionStore.OwnerUnavailable> {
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
              yield* guard
              // The flag off is a restart that doesn't resume Code Mode; discard the saved run so a later wait can't
              // pick it up. No notice: without the flag, restart behaviour is today's.
              if (resumed._tag === "FlagOff")
                return yield* discardCodeModeRun(session, sessionID, call.runID, call, guard)
              if (resumed._tag === "Unavailable") {
                // Every snapshot this boot can't resume is discarded through the execute cancel.
                yield* discardCodeModeRun(session, sessionID, call.runID, call, guard)
                yield* guard
                yield* settleInterruptedCodeModeCall({
                  sessionID,
                  call,
                  notices,
                  resume: !CodeModeAgents.isWorkerSession(session),
                  guard,
                })
                return
              }
              resumable.push(
                makeResumable({
                  session,
                  sessionID,
                  background: {
                    id: call.runID,
                    notificationID: SessionMessage.ID.create(),
                    recovery: { kind: "codemode", sessionID, jobID: call.runID },
                    status: "running",
                  },
                  call,
                  resumed,
                }),
              )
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
      const stopAndReleaseShell = (
        shell: Shell.Interface,
        id: ID,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) =>
        guard.pipe(
          Effect.andThen(() => shell.stop(id, "killed").pipe(Effect.ignore)),
          Effect.andThen(() => guard),
          Effect.andThen(() => shell.release(id).pipe(Effect.ignore)),
        )

      // A command a dead worker left is always stopped. Only full_codemode retains shells, so releasing one is Code
      // Mode's cleanup; a flag-off boot stops the command exactly as it did before retention existed.
      const stopDeadWorkerShell = (
        sessionID: SessionSchema.ID,
        shell: Shell.Interface,
        id: ID,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) =>
        Effect.gen(function* () {
          yield* guard
          yield* shell.stop(id, "killed").pipe(Effect.ignore)
          yield* guard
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
        readonly guard?: Effect.Effect<void, SessionStore.OwnerUnavailable>
      }) {
        if (input.guard) yield* input.guard
        if (!(yield* fullCodemode(input.sessionID))) return
        const shell = yield* shellOf(input.sessionID)
        if (!shell) return
        const running = (yield* shell.list()).flatMap((info) =>
          Schema.is(Schema.String)(info.metadata.callID) && info.metadata.sessionID === input.sessionID
            ? [{ id: info.id, callID: info.metadata.callID, persistent: ShellPersistent.isMarked(info.metadata) }]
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
            // A persistent shell outlives its starting call; only a dead worker's cleanup stops it.
            if (input.dead !== true && item.persistent) return Effect.void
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
            return stopAndReleaseShell(shell, item.id, input.guard)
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
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        const shell = background.status === "running" ? yield* shellOf(recovery.sessionID) : undefined
        const info =
          shell && Schema.is(ID)(recovery.shellID)
            ? yield* shell.get(recovery.shellID).pipe(Effect.option)
            : Option.none()
        if (!shell || Option.isNone(info))
          return yield* recoverToolJob(background, recovery, notices, undefined, undefined, guard)
        reattached.add(info.value.id)
        yield* guard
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
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        const calls = runningShellCalls(yield* SessionHistory.incompleteAssistants(db, sessionID))
        if (calls.length === 0) return
        const shell = yield* shellOf(sessionID)
        if (!shell) return
        yield* Effect.forEach(
          calls,
          Effect.fnUntraced(function* (call) {
            yield* guard
            const info = yield* shell.byToolCall({
              sessionID,
              assistantMessageID: call.assistantMessageID,
              callID: call.part.id,
            })
            if (!info) return
            const result = ShellTool.backgroundToolResult(info)
            if (!isReadonlyArrayNonEmpty(result.content)) return
            yield* (guard ? Bus.fenced(bus, guard) : bus).publish(SessionEvent.Tool.Success, {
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
            yield* guard
            yield* ShellTool.reattach({
              shell,
              jobs,
              sessions: notices,
              sessionID,
              info,
            })
          }),
          { discard: true },
        )
      })

      // Ends the work a dead worker left: its saved execute runs and Code Mode shells. Runs after recovery, so a script
      // this boot took over has already protected the work it still owns.
      const cleanupDeadWorker = Effect.fnUntraced(function* (
        sessionID: SessionSchema.ID,
        guard: Effect.Effect<void, SessionStore.OwnerUnavailable> = Effect.void,
      ) {
        const messages = yield* SessionHistory.incompleteAssistants(db, sessionID).pipe(
          Effect.orElseSucceed(() => [] as ReadonlyArray<SessionMessage.Info>),
        )
        const calls = runningShellCalls(messages)
        const session = yield* store.get(sessionID)
        // A call whose script this boot cannot resume is discarded through the execute cancel, which stops the work
        // its calls had running, and its part fails without a notice: the session stays asleep.
        for (const call of codeModeCalls(messages).filter((call) => call.running)) {
          yield* guard
          yield* discardCodeModeRun(session, sessionID, call.runID, call, guard)
          yield* guard
          yield* failCodeModeCall(sessionID, call, guard)
        }
        const shell = calls.length > 0 ? yield* shellOf(sessionID) : undefined
        if (shell) {
          yield* Effect.forEach(
            calls,
            (call) =>
              shell.byToolCall({ sessionID, assistantMessageID: call.assistantMessageID, callID: call.part.id }).pipe(
                Effect.tap(() => guard),
                Effect.flatMap((info) => (info ? stopDeadWorkerShell(sessionID, shell, info.id, guard) : Effect.void)),
              ),
            { discard: true },
          )
        }
        yield* guard
        yield* settleCodeModeShells({ sessionID, dead: true, guard })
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
        suspendedClaims: ReadonlySet<SessionSchema.ID>,
        unaccounted: Set<SessionSchema.ID>,
      ): Effect.fn.Return<"resume" | "held" | "none"> {
        const child = yield* store.get(recovery.childSessionID)
        if (!child || child.parentID !== recovery.parentSessionID || !(yield* store.get(recovery.parentSessionID))) {
          yield* jobs.completeBackground(background.notificationID)
          return "none" as const
        }

        if (background.status !== "running") {
          // Replay the settled report using the work captured with it.
          yield* deliverSubagentSafe(notices, background.notificationID, recovery, background)
          return "none" as const
        }

        if (yield* execution.isActive(recovery.childSessionID)) return "none" as const
        // An unclaimed running subagent row is a held child whose turn already settled and released
        // its execution claim. Keep it out of suspended/resume and rehydrate it as held below.
        if (!suspendedClaims.has(recovery.childSessionID)) return "held" as const
        // prepareResume publishes Execution.Failed directly on the bus outside the
        // coordinator, so the settle hook never reports an exhausted child.
        const decision = yield* prepareResume(recovery.childSessionID)
        if (decision !== "resume") {
          unaccounted.delete(recovery.childSessionID)
          if (decision === "exhausted") {
            yield* deliverSubagentSafe(notices, background.notificationID, recovery, {
              status: "error",
              error: RESUME_EXHAUSTED.message,
            })
          }
          return "none" as const
        }
        // Defer the start until every suspended session has counted its attempt; a fast
        // resumed child settling in Phase 1 would wake its parent past that budget.
        return "resume" as const
      })

      type ResumableSubagent = {
        readonly background: Job.Background
        readonly recovery: Extract<Job.Recovery, { kind: "subagent" }>
      }

      return Service.of({
        resumeSuspendedSessions: Effect.gen(function* () {
          yield* transferWakeOnRestart()
          const active = yield* execution.active
          const allPending = yield* jobs.pendingBackground
          // Cancelled unsettled subagent children stop for good: their claim and doorbell are abandoned
          // below, so their unsettled calls must not be recovered or settled as live work first. A stale
          // cancelled row is superseded when a newer running row names the same child.
          const cancelledSubagents = new Set<SessionSchema.ID>()
          for (let index = 0; index < allPending.length; index++) {
            const background = allPending[index]!
            if (
              background.status !== "cancelled" ||
              background.recovery.kind !== "subagent" ||
              background.error !== undefined
            )
              continue
            const childID = background.recovery.childSessionID
            if (active.has(childID)) continue
            const superseded = allPending
              .slice(index + 1)
              .some(
                (other) =>
                  other.status === "running" &&
                  other.recovery.kind === "subagent" &&
                  other.recovery.childSessionID === childID,
              )
            if (!superseded) cancelledSubagents.add(childID)
          }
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
          let pending: Job.Background[] = []
          const deadPending: Job.Background[] = []
          for (const background of allPending) {
            const recovery = background.recovery
            const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
            if (yield* liveForeign(owner)) continue
            if (recovery.kind === "subagent" && (yield* liveForeign(recovery.childSessionID))) continue
            const dead =
              (yield* isDeadWorkerTree(owner)) ||
              (recovery.kind === "subagent" && (yield* isDeadWorkerTree(recovery.childSessionID)))
            if (dead) deadPending.push(background)
            else pending.push(background)
          }
          // Suspended sessions a dead worker owns: none of their calls can resume, so Code Mode recovery skips them
          // and the sweep below cleans them.
          const deadSessions = new Map<SessionSchema.ID, SessionSchema.Info>()
          for (const sessionID of yield* listRecoverableSuspended()) {
            if (active.has(sessionID) || !(yield* isDeadWorkerTree(sessionID))) continue
            const session = yield* store.get(sessionID)
            if (session) deadSessions.set(sessionID, session)
          }
          // Phase 1: identify subtrees under a deleted root before recovery can touch them. Claims,
          // doorbells, and running jobs are cleared per-session under fenced cleanup claims below so
          // a takeover during cleanup never loses a successor's job row or claim.
          const keep = new Set([
            ...active,
            ...[...CodeModeAgents.openWorkerIDs()].map((id) => SessionSchema.ID.make(id)),
          ])
          const abandoned = new Set<SessionSchema.ID>(
            yield* store.abandonSubtrees({ keep, owner: plane, dryRun: true }),
          )
          const belongsTo = (background: Job.Background, ids: ReadonlySet<SessionSchema.ID>) =>
            background.recovery.kind === "subagent"
              ? ids.has(background.recovery.parentSessionID) || ids.has(background.recovery.childSessionID)
              : ids.has(background.recovery.sessionID)
          if (abandoned.size > 0) {
            const removed = pending.filter(
              (background) => background.status === "running" && belongsTo(background, abandoned),
            )
            deadPending.push(...removed)
            pending = pending.filter(
              (background) => !(background.status === "running" && belongsTo(background, abandoned)),
            )
          }
          let suspendedClaims = new Set(
            (yield* listRecoverableSuspended()).filter((sessionID) => !abandoned.has(sessionID)),
          )
          // Claimed Sessions wait for recovery's accounting, including Sessions that exhaust their budget. Dead workers
          // are left out: their calls are cleaned below, never resumed. Running subagent children join after Code Mode
          // adoption and the dead-tree sweep, when their claims and job rows are final.
          const suspended = new Set(
            [...suspendedClaims].filter((sessionID) => !active.has(sessionID) && !deadSessions.has(sessionID)),
          )
          const children = new Set<SessionSchema.ID>()
          const unaccounted = new Set<SessionSchema.ID>()
          const state = { defer: true }
          const deferredPoke = (sessionID: SessionSchema.ID) => (state.defer ? Effect.void : execution.poke(sessionID))
          // Phase 2: notices ring doorbells in SQLite as they are admitted; pokes wait for Phase 4,
          // so a reattached tool finishing mid-sweep cannot start its owner before its resume was counted.
          const notices: Notices = {
            synthetic: SessionSynthetic.make(store, inbox, deferredPoke),
          }
          // Reports settled before the crash still reach an abandoned parent's inbox, without waking it.
          const quiet: Notices = { synthetic: (input) => notices.synthetic({ ...input, resume: false }) }
          yield* Effect.gen(function* () {
            const recoverable = Effect.fnUntraced(function* (background: Job.Background) {
              return (yield* jobs.get(background.id))?.status !== "running"
            })
            // Shell and tool outcomes first, then calls a killed server left unsettled, and only then recovered children,
            // whose first resume would otherwise fail their own unsettled shell calls.
            const reattached = new Set<string>()
            const pendingIDs = new Set(pending.map((item) => item.id))
            const protectedCodeModeCalls = new Map<SessionSchema.ID, Set<string>>()
            /** Execute calls whose job this boot refused, so the shell sweep stops the commands they started. */
            const settledCodeModeCalls = new Set<string>()
            const resumableScripts: ResumableCodeModeScript[] = []
            // The exact runs this boot takes over, and the session each belongs to.
            const resumedRunSessions = new Map<string, SessionSchema.ID>()

            // A resumed script still waits on the commands its call started. Its part is completed now, so the shell
            // sweep can no longer tell from the part alone that the script is live.
            const collectScript = (script: ResumableCodeModeScript) => {
              resumedRunSessions.set(script.background.id, script.sessionID)
              resumableScripts.push(script)
              protectCodeModeCall(protectedCodeModeCalls, script.sessionID, script.callID)
            }
            const recoverCodeModeJobs = (backgrounds: Iterable<Job.Background>) =>
              Effect.forEach(
                backgrounds,
                Effect.fnUntraced(function* (background) {
                  const recovery = background.recovery
                  if (recovery.kind !== "codemode") return
                  yield* withCleanupClaims([recovery.sessionID], (claims) =>
                    Effect.gen(function* () {
                      yield* assertCleanupClaims(claims)
                      if (cancelledSubagents.has(recovery.sessionID)) {
                        const session = yield* store.get(recovery.sessionID)
                        const call = yield* codeModeCallForRun(recovery.sessionID, background.id)
                        yield* assertCleanupClaims(claims)
                        yield* discardCodeModeRun(
                          session,
                          recovery.sessionID,
                          background.id,
                          call,
                          assertCleanupClaims(claims),
                        )
                        yield* assertCleanupClaims(claims)
                        if (call?.running)
                          yield* failCodeModeCall(recovery.sessionID, call, assertCleanupClaims(claims))
                        yield* assertCleanupClaims(claims)
                        yield* jobs.completeBackground(background.notificationID)
                        return
                      }
                      if (!(yield* recoverable(background))) {
                        // This process already runs the job, so its watcher owns the notice, but the script still waits on
                        // the commands its call started. Its part is completed, so protect those shells by the call's ID.
                        const call = yield* codeModeCallForRun(recovery.sessionID, background.id)
                        if (call !== undefined)
                          protectCodeModeCall(protectedCodeModeCalls, recovery.sessionID, call.callID)
                        return
                      }
                      const script = yield* recoverCodeModeJob(
                        background,
                        recovery,
                        settledCodeModeCalls,
                        notices,
                        assertCleanupClaims(claims),
                      )
                      yield* assertCleanupClaims(claims)
                      if (script !== undefined) collectScript(script)
                    }),
                  )
                }),
                { discard: true },
              )
            const recoverCodeModeSession = (sessionIDs: Iterable<SessionSchema.ID>) =>
              Effect.forEach(
                [...sessionIDs].filter((sessionID) => !cancelledSubagents.has(sessionID)),
                (sessionID) =>
                  withCleanupClaims([sessionID], (claims) =>
                    recoverCodeModeCalls(sessionID, notices, pendingIDs, assertCleanupClaims(claims)).pipe(
                      Effect.tap(() => assertCleanupClaims(claims)),
                      Effect.tap((scripts) => Effect.sync(() => scripts.forEach(collectScript))),
                      Effect.catch((error) =>
                        Effect.logWarning("failed to resume a Code Mode script", { sessionID, error }),
                      ),
                    ),
                  ),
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
            const keptAgentIDs = new Set<SessionSchema.ID>()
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
            while (true) {
              const candidate = new Map([...deadSessions, ...orphanedWorkers])
              // A descendant's own background jobs may be the only row naming it in the dead sweep.
              for (const background of deadPending) {
                const recovery = background.recovery
                const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
                if (candidate.has(owner)) continue
                const session = yield* store.get(owner)
                if (session) candidate.set(owner, session)
              }
              // A durable agent() child never writes a JobTable row for itself. A crash between its
              // admission or report acknowledgment and claim leaves it ringing without a claim, so
              // its doorbell is the only row naming it in the dead sweep.
              for (const sessionID of yield* SessionDoorbell.listRinging(db, { includeMuted: true })) {
                if (keptAgentIDs.has(sessionID) || candidate.has(sessionID)) continue
                const session = yield* store.get(sessionID)
                if (session) candidate.set(sessionID, session)
              }
              const adopted: SessionSchema.Info[] = []
              for (const session of candidate.values()) {
                if (keptAgentIDs.has(session.id)) continue
                if (keptAgentChild(session)) {
                  adopted.push(session)
                  continue
                }
                if (CodeModeAgents.sessionMarker(session.id, session.metadata) !== undefined) continue
                // A non-marker SubagentTool descendant under a kept agent() child belongs to that child's live
                // tree: adopt it too so the dead-worker sweep does not stop its work. Never walk across
                // another Code Mode boundary: a dead worker or an unresumed agent() child owns nothing live.
                let current = session.parentID
                const seen = new Set<SessionSchema.ID>()
                while (current !== undefined && !seen.has(current)) {
                  seen.add(current)
                  const parent = candidate.get(current) ?? (yield* store.get(current))
                  if (parent === undefined) break
                  if (keptAgentChild(parent)) {
                    adopted.push(session)
                    break
                  }
                  if (
                    CodeModeAgents.sessionMarker(parent.id, parent.metadata) !== undefined &&
                    !CodeModeAgents.isOpenWorker(parent.id)
                  )
                    break
                  current = parent.parentID
                }
              }
              if (adopted.length === 0) break
              const adoptedIDs = new Set(adopted.map((session) => session.id))
              for (const id of adoptedIDs) keptAgentIDs.add(id)
              for (const session of adopted) {
                // No longer a dead worker: it resumes as a living session and the later sweep leaves it alone.
                deadSessions.delete(session.id)
                orphanedWorkers.delete(session.id)
                suspended.add(session.id)
              }
              yield* recoverCodeModeSession(adoptedIDs)
              const moved: Job.Background[] = []
              for (let index = deadPending.length - 1; index >= 0; index--) {
                const background = deadPending[index]!
                const recovery = background.recovery
                const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
                if (!adoptedIDs.has(owner)) continue
                if (
                  recovery.kind === "subagent" &&
                  (yield* isDeadWorkerTree(recovery.childSessionID)) &&
                  !keptAgentIDs.has(recovery.childSessionID)
                )
                  continue
                deadPending.splice(index, 1)
                pending.push(background)
                pendingIDs.add(background.id)
                moved.push(background)
              }
              yield* recoverCodeModeJobs(moved)
            }
            // Phase 1b: identify dead Code Mode agent() subtrees now that resumed scripts have kept
            // their living agent() children above. Kept children and active trees are left alone.
            for (const id of yield* store.abandonSubtrees({
              marker: CodeModeAgents.METADATA_KEY,
              keep: new Set([...keep, ...keptAgentIDs]),
              owner: plane,
              dryRun: true,
            })) {
              abandoned.add(id)
            }
            // Remember every session whose Code Mode job this sweep classified before re-filtering.
            const codeModeSessions = new Set(
              pending.flatMap((background) =>
                background.recovery.kind === "codemode" ? [background.recovery.sessionID] : [],
              ),
            )
            // Move running jobs owned by newly abandoned trees out of pending into deadPending so
            // they are cleaned and acknowledged under fenced cleanup claims below.
            if (abandoned.size > 0) {
              const removedAfterAbandon = pending.filter(
                (background) => background.status === "running" && belongsTo(background, abandoned),
              )
              if (removedAfterAbandon.length > 0) deadPending.push(...removedAfterAbandon)
              pending = pending.filter(
                (background) => !(background.status === "running" && belongsTo(background, abandoned)),
              )
              for (const id of abandoned) suspended.delete(id)
            }
            pendingIDs.clear()
            for (const background of pending) pendingIDs.add(background.id)
            suspendedClaims = new Set(
              (yield* listRecoverableSuspended()).filter((sessionID) => !abandoned.has(sessionID)),
            )
            // Adoption and the dead-tree sweep have settled which subagent children this boot owns.
            // Job.cancel persists the cancellation before interrupting the execution. A crash
            // in between leaves its claim (and maybe its doorbell) behind. Settlement writes an
            // error to the outbox atomically with release; such an older report can coexist with
            // a new claim. Only the cancelled child stops: its own children are still owed.
            for (const background of pending) {
              if (background.status !== "running" || background.recovery.kind !== "subagent") continue
              const childID = background.recovery.childSessionID
              if (!suspendedClaims.has(childID)) continue
              children.add(childID)
            }
            for (const { status, recovery, error } of pending) {
              if (status !== "cancelled" || recovery.kind !== "subagent" || error !== undefined) continue
              if (!active.has(recovery.childSessionID) && !children.has(recovery.childSessionID)) {
                yield* withCleanupClaims([recovery.childSessionID], (claims) =>
                  Effect.gen(function* () {
                    yield* assertCleanupClaims(claims)
                    yield* cleanupDeadWorker(recovery.childSessionID, assertCleanupClaims(claims))
                    yield* assertCleanupClaims(claims)
                    yield* abandonOwned(recovery.childSessionID)
                    suspended.delete(recovery.childSessionID)
                  }),
                )
              }
            }
            if (cancelledSubagents.size > 0) {
              for (let index = resumableScripts.length - 1; index >= 0; index--) {
                const script = resumableScripts[index]!
                if (!cancelledSubagents.has(script.sessionID)) continue
                resumableScripts.splice(index, 1)
                resumedRunSessions.delete(script.background.id)
                protectedCodeModeCalls.delete(script.sessionID)
              }
            }
            for (const childID of children) {
              if (active.has(childID) || deadSessions.has(childID)) continue
              suspended.add(childID)
              if (!suspendedClaims.has(childID)) unaccounted.add(childID)
            }
            // Dead-worker and shell cleanup now that recovery has taken over what it could. A dead worker is never told
            // its script was interrupted: the notice would wake it for a turn nobody waits on, so only its part is
            // settled, which the next boot cannot report again.
            for (const background of deadPending) {
              const recovery = background.recovery
              yield* withCleanupClaims(
                recovery.kind === "subagent"
                  ? [recovery.parentSessionID, recovery.childSessionID]
                  : [recovery.sessionID],
                (claims) =>
                  Effect.gen(function* () {
                    yield* assertCleanupClaims(claims)
                    // A settled subagent report for an abandoned agent() parent is still owed to that
                    // parent's inbox, quietly: admission records it without ringing or waking it.
                    if (recovery.kind === "subagent" && background.status !== "running") {
                      yield* deliverSubagentSafe(quiet, background.notificationID, recovery, background)
                      return
                    }
                    if (recovery.kind === "codemode") {
                      // The worker's script job names the run its saved call left behind, even when the call's part was
                      // already settled at shutdown. Discard it through the execute cancel like a dead session's saved calls.
                      const session = yield* store.get(recovery.sessionID)
                      const call = yield* codeModeCallForRun(recovery.sessionID, background.id)
                      yield* assertCleanupClaims(claims)
                      yield* discardCodeModeRun(
                        session,
                        recovery.sessionID,
                        background.id,
                        call,
                        assertCleanupClaims(claims),
                      )
                      yield* assertCleanupClaims(claims)
                      if (session && call?.running)
                        yield* failCodeModeCall(recovery.sessionID, call, assertCleanupClaims(claims))
                    }
                    if (recovery.kind === "shell" && background.status === "running") {
                      const shell = yield* shellOf(recovery.sessionID)
                      yield* assertCleanupClaims(claims)
                      if (shell && Schema.is(ID)(recovery.shellID))
                        yield* stopDeadWorkerShell(
                          recovery.sessionID,
                          shell,
                          recovery.shellID,
                          assertCleanupClaims(claims),
                        )
                    }
                    yield* assertCleanupClaims(claims)
                    yield* jobs.completeBackground(background.notificationID)
                  }),
              )
            }
            // An adopted child was removed from both maps, so what remains is what no resumed script waits on. Only an
            // orphaned worker gets the closed marker: a non-worker descendant of a dead worker tree must not be
            // stamped as one. Claims and doorbells are cleared atomically after cleanup succeeds under the claim token.
            for (const sessionID of new Set([...abandoned, ...deadSessions.keys(), ...orphanedWorkers.keys()])) {
              yield* withCleanupClaims([sessionID], (claims) =>
                Effect.gen(function* () {
                  yield* assertCleanupClaims(claims)
                  yield* cleanupDeadWorker(sessionID, assertCleanupClaims(claims))
                  yield* assertCleanupClaims(claims)
                  const orphaned = orphanedWorkers.get(sessionID)
                  if (orphaned) {
                    yield* sessions
                      .setMetadata({
                        sessionID,
                        metadata: CodeModeAgents.closedMetadata(sessionID, orphaned.metadata),
                      })
                      .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
                    yield* assertCleanupClaims(claims)
                  }
                  const claim = claims.find((item) => item.sessionID === sessionID)
                  if (claim) yield* store.abandonOwned(sessionID, plane, claim.generation)
                }),
              )
            }
            // Shell, video and directly durable jobs resume after the Code Mode sweep. Recovered children start later
            // still, so their first resume cannot fail on an unsettled shell call of their own.
            yield* Effect.forEach(
              pending,
              Effect.fnUntraced(function* (background) {
                const recovery = background.recovery
                if (recovery.kind === "subagent" || recovery.kind === "codemode") return
                if (!(yield* recoverable(background))) return
                yield* withCleanupClaims([recovery.sessionID], (claims) =>
                  Effect.gen(function* () {
                    yield* assertCleanupClaims(claims)
                    if (recovery.kind === "shell") {
                      const result = yield* recoverShellJob(
                        background,
                        recovery,
                        notices,
                        reattached,
                        assertCleanupClaims(claims),
                      )
                      yield* assertCleanupClaims(claims)
                      return result
                    }
                    if (recovery.kind === "video") {
                      const result = yield* recoverVideoJob(background, recovery, notices, assertCleanupClaims(claims))
                      yield* assertCleanupClaims(claims)
                      return result
                    }
                    yield* recoverToolJob(
                      background,
                      recovery,
                      notices,
                      undefined,
                      undefined,
                      assertCleanupClaims(claims),
                    )
                    yield* assertCleanupClaims(claims)
                  }),
                )
              }),
              { discard: true },
            )
            // A session that is not suspended can still own retained Code Mode shells after its script job ended. A
            // session can also have both a settled job and a resumable one; only the resumable call's shells are spared.
            // Code Mode recovery ran first: a call it took over is protected now, and the shell sweep must see the final
            // status recovery left on its part.
            yield* Effect.forEach(
              new Set([...suspended, ...codeModeSessions]),
              (sessionID) =>
                withCleanupClaims([sessionID], (claims) =>
                  Effect.suspend(() =>
                    suspended.has(sessionID)
                      ? settleBackgroundedCalls(sessionID, notices, reattached, assertCleanupClaims(claims))
                      : Effect.void,
                  ).pipe(
                    Effect.tap(() => assertCleanupClaims(claims)),
                    Effect.catch((error) =>
                      Effect.logWarning("failed to settle backgrounded shell calls", { sessionID, error }),
                    ),
                    Effect.andThen(
                      Effect.suspend(() =>
                        settleCodeModeShells({
                          sessionID,
                          protected: protectedCodeModeCalls.get(sessionID),
                          settled: settledCodeModeCalls,
                          guard: assertCleanupClaims(claims),
                        }),
                      ).pipe(
                        Effect.catch((error) =>
                          Effect.logWarning("failed to settle orphaned Code Mode shells", { sessionID, error }),
                        ),
                      ),
                    ),
                    Effect.tap(() => assertCleanupClaims(claims)),
                  ),
                ),
              { discard: true },
            )
            // Every script and child is classified and every shell is settled: a resumed script may now wait on its
            // agent() children. Start the deepest children first (recovery appends them after the parent that kept them),
            // so a kept child's call is settled before its parent's wait resumes that child.
            const resumeScript = (script: ResumableCodeModeScript) =>
              withCleanupClaims([script.sessionID], (claims) =>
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
                  repl,
                }).pipe(Effect.tap(() => assertCleanupClaims(claims))),
              )
            // A resumed script's wait reads surviving subagent jobs from state.jobs, so resume scripts only after
            // recoverSubagent and SubagentJob.rehydrate have registered them.
            const resumable: ResumableSubagent[] = []
            const heldSubagents: ResumableSubagent[] = []
            yield* Effect.forEach(
              pending,
              Effect.fnUntraced(function* (background) {
                const recovery = background.recovery
                if (recovery.kind !== "subagent") return
                if (!(yield* recoverable(background))) {
                  unaccounted.delete(recovery.childSessionID)
                  return
                }
                yield* withCleanupClaims([recovery.parentSessionID, recovery.childSessionID], (claims) =>
                  Effect.gen(function* () {
                    yield* assertCleanupClaims(claims)
                    const to = abandoned.has(recovery.parentSessionID) ? quiet : notices
                    const recovered = yield* recoverSubagent(background, recovery, to, suspendedClaims, unaccounted)
                    if (recovered === "resume") {
                      yield* assertCleanupClaims(claims)
                      resumable.push({ background, recovery })
                    } else if (recovered === "held") {
                      yield* assertCleanupClaims(claims)
                      heldSubagents.push({ background, recovery })
                    } else {
                      unaccounted.delete(recovery.childSessionID)
                    }
                  }),
                )
              }),
              { discard: true },
            )

            // A directly driven child can also settle and wake its parent. Account for every
            // claimed execution before starting any of them, leaving running jobs to SubagentJob.
            const resumed = yield* execution.active
            const direct = yield* Effect.filter(
              (yield* listRecoverableSuspended()).filter(
                (sessionID) => !resumed.has(sessionID) && !children.has(sessionID),
              ),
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
                  // Kept agent() children are resumed by their parent's wait; every other Code Mode worker was
                  // already abandoned by abandonSubtrees above.
                  if (!keptAgentChild(session)) yield* abandonOwned(sessionID)
                  return false
                }
                return (yield* prepareResume(sessionID)) === "resume"
              }),
            )
            yield* Effect.forEach(
              direct,
              Effect.fnUntraced(function* (sessionID) {
                // Start at once so the resume owns the Session before Phase 4 looks for doorbells.
                yield* execution
                  .resume(sessionID, { continued: true })
                  .pipe(Effect.ignore, Effect.forkIn(scope, { startImmediately: true }))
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
                  stopTree,
                })
                unaccounted.delete(recovery.childSessionID)
              }),
              { discard: true },
            )

            // Rehydrate unclaimed running subagent rows as held jobs with their existing notification id.
            // They are idle (their turn already settled), so after all tool recovery wake if inbox has
            // work, report if blocking is gone, else stay held.
            yield* Effect.forEach(
              heldSubagents,
              Effect.fnUntraced(function* ({ background, recovery }) {
                if ((yield* jobs.get(background.id))?.status === "running") return
                if (execution.restoreHeldSubagent)
                  yield* execution.restoreHeldSubagent(recovery.childSessionID, recovery.afterSeq)
                yield* SubagentJob.rehydrate(jobs, execution, recovery, {
                  notificationID: background.notificationID,
                  stopTree,
                })
              }),
              { discard: true },
            )
            yield* Effect.forEach([...resumableScripts].reverse(), resumeScript, { discard: true })
            yield* Effect.forEach(
              heldSubagents,
              Effect.fnUntraced(function* ({ recovery }) {
                if (execution.recheckSubagent)
                  yield* execution.recheckSubagent(recovery.childSessionID, {
                    restart: true,
                    poke: () => !state.defer,
                  })
              }),
              { discard: true },
            )
          })
          // Phase 4: only after Phases 1-3 complete normally, every doorbell left ringing without
          // a claim gets its drain after clearing stale bells whose work is already gone.
          state.defer = false
          yield* SessionDoorbell.listRinging(db).pipe(
            Effect.flatMap((ringing) =>
              Effect.forEach(
                ringing.filter((sessionID) => !unaccounted.has(sessionID)),
                (sessionID) =>
                  Effect.suspend(() =>
                    (execution.silenceIdle?.(sessionID) ?? Effect.succeed(false)).pipe(
                      Effect.flatMap((silenced) => (silenced ? Effect.void : execution.poke(sessionID))),
                    ),
                  ).pipe(Effect.ignoreCause),
                { discard: true },
              ),
            ),
            Effect.ignoreCause,
          )
        }),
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
    CodeModeRepl.node,
    Job.node,
    Session.node,
    SessionInbox.node,
    Instance.node,
    Database.node,
    Shell.daemonNode,
    CodeModeSnapshotFile.node,
  ],
})
