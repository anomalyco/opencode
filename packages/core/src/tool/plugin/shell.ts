export * as ShellTool from "./shell.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { ShellCreateBefore } from "@opencode/plugin/effect/shell"
import { ID } from "@opencode/schema/shell"
import type { Shell as ShellSchema } from "@opencode/schema/shell"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { Tool } from "@opencode/schema/tool"
import path from "path"
import { Clock, Deferred, Effect, Exit, Fiber, Option, PlatformError, Schema, Stream, Struct } from "effect"
import { Agent } from "../../agent.js"
import { Bus } from "../../bus.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { CodeModeTool } from "../../codemode/tool.js"
import { Environment } from "../../environment/index.js"
import { Flag } from "../../flag.js"
import { waitOffered } from "../wait-guidance.js"
import { Job } from "../../job.js"
import { FileAccess } from "../../file-access.js"
import { Machine } from "../../machine/index.js"
import { Permission } from "../../permission.js"
import { RipgrepBinary } from "../../ripgrep/binary.js"
import { NonNegativeInt } from "../../schema.js"
import { Session } from "../../session.js"
import { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { Shell } from "../../shell.js"
import { ShellCompletion } from "../../shell/completion.js"
import { ShellPermissions } from "../../shell/permissions.js"
import { ShellSelect } from "../../shell/select.js"
import { ShellResult } from "../../shell/result.js"
import { Workspace } from "../../workspace.js"
import { toolFailure } from "../runtime.js"

export const name = "shell"
export const DEFAULT_TIMEOUT_MS = 2 * 60 * 1_000
const MAX_TIMEOUT_MS = 10 * 60 * 1_000
// A Code Mode command's timeout stops it: there it never moves to the background.
export const CODEMODE_TIMEOUT_MS = 10 * 60 * 1_000
export const CODEMODE_MAX_TIMEOUT_MS = 2 * 60 * 60 * 1_000
// How long a call the user interrupted waits for its stopped command to exit before settling with the output so far.
const INTERRUPT_WAIT = "500 millis"

const BACKGROUND_INSTRUCTION =
  "You will be notified automatically when the command finishes. The notification will include the command's output. Unless the user explicitly asks otherwise, DO NOT poll for completion, even if you need the final result to continue. Repeatedly sleeping and reading or searching the output file is polling, not useful work. You may read the current output if it lets you do useful work now, but do not repeatedly check it while waiting for the command to finish. Keep working on anything that does not depend on the result. If you have nothing else to do, end your response; you will be resumed automatically when the command finishes."

/** What a backgrounded command's result tells the model, once `wait` can block on it. */
export const backgroundInstruction = (wait: boolean) =>
  wait
    ? "You will be notified when the command finishes, with its output. Keep working on anything that doesn't depend on it, and call `wait` when you have nothing else to do. Don't poll, sleep, or re-read its output while waiting."
    : BACKGROUND_INSTRUCTION

/** The `background` input's description, which points at `wait` once it is offered. */
export const backgroundParameter = (wait: boolean) =>
  wait
    ? "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes; call `wait` if you need the result before continuing. Don't poll for completion."
    : "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion."
const OS =
  process.platform === "darwin"
    ? "macOS"
    : process.platform === "win32"
      ? "Windows"
      : process.platform === "linux"
        ? "Linux"
        : process.platform
const description = (shell?: string, codeMode = false, codeModeTimeout = false, persistent = false) =>
  [
    "Execute a shell command and return its output.",
    ...(shell ? [`Commands run on ${OS} using ${shell}.`] : []),
    "Quote file paths containing spaces or special characters.",
    "Prefer dedicated tools over shell commands when possible.",
    "When output is large, the full result is saved to a file and a truncated preview is returned.",
    "Rely on automatic truncation unless filtering the output is more useful.",
    // Code Mode has no background parameter, and no timeout without codemode_shell_timeout.
    ...(codeMode
      ? [
          codeModeTimeout
            ? "A command still running after its timeout is stopped and the call throws."
            : "Commands run until they exit.",
        ]
      : [
          "Commands still running after their timeout move to the background.",
          "Background commands return immediately, and you will be notified when they complete.",
        ]),
    ...(persistent ? [ShellPersistent.wording.cleanup] : []),
    "The current session ID is available in the OPENCODE_SESSION_ID environment variable.",
  ].join(" ")

const withPersistent = <Fields extends Schema.Struct.Fields>(base: Schema.Struct<Fields>) =>
  Schema.Struct({ ...base.fields, ...ShellPersistent.inputFields })

const input = (wait: boolean, persistent = false) => {
  const base = Schema.Struct({
    command: Schema.String.annotate({ description: "Shell command string to execute" }),
    workdir: Schema.optionalKey(Schema.String).annotate({
      description:
        "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead.",
    }),
    timeout: Schema.optionalKey(NonNegativeInt).annotate({
      description: `Optional timeout in milliseconds. The foreground wait defaults to ${DEFAULT_TIMEOUT_MS} and is capped at ${MAX_TIMEOUT_MS} (10 minutes). After that, the command moves to the background and you will be notified when it finishes. With background: true, an explicit timeout stops the command.`,
    }),
    background: Schema.optionalKey(Schema.Boolean).annotate({ description: backgroundParameter(wait) }),
  })
  return persistent ? withPersistent(base) : base
}

export const Input = input(false)

const CodeModeInput = Schema.Struct(Struct.omit(Input.fields, ["timeout", "background"]))

const CodeModeTimeoutInput = Schema.Struct({
  ...CodeModeInput.fields,
  timeout: Schema.optionalKey(NonNegativeInt).annotate({
    description: `Stops the command and throws after this many milliseconds (default ${CODEMODE_TIMEOUT_MS}, max ${CODEMODE_MAX_TIMEOUT_MS}).`,
  }),
})

const CodeModePersistentInput = withPersistent(CodeModeInput)

const CodeModePersistentTimeoutInput = withPersistent(CodeModeTimeoutInput)

type StartInput = typeof Input.Type & ShellPersistent.Marker

const StructuredOutput = Schema.Struct({
  shellID: Schema.optionalKey(Schema.String).annotate({
    description:
      "Present only while the command is still running in the background. You will be notified when it exits. A result without shellID is final.",
  }),
  exitCode: Schema.NullOr(Schema.Number).annotate({
    description:
      "The exit code once the command has exited: 0 means success. null while it is still running, or when a signal ended it.",
  }),
  signal: Schema.optionalKey(Schema.String).annotate({ description: "The signal that ended the command, if any" }),
  killed: Schema.optionalKey(Schema.String).annotate({
    description:
      "Why the command ended without an exit code, when the reason is known: the machine's worker restarted or lost the process, or the local process daemon stopped",
  }),
  truncated: Schema.Boolean,
  fullOutputPath: Schema.optionalKey(Schema.String).annotate({
    description: "File with the full output, when output was truncated or the command is running in the background",
  }),
  pid: Schema.optionalKey(NonNegativeInt).annotate({
    description: "Process ID while the command is running in the background",
  }),
  wallTimeSeconds: Schema.Number.annotate({ description: "Seconds since the command started" }),
  output: Schema.String.annotate({
    description:
      "Combined stdout and stderr as one string; there are no separate stdout or stderr fields. While shellID is present it is a notice instead, and the full output streams to fullOutputPath.",
  }),
})

// A Code Mode command is never moved to the background, so its result is always final.
const CodeModeOutput = Schema.Struct({
  ...Struct.omit(StructuredOutput.fields, ["shellID", "pid"]),
  fullOutputPath: Schema.optionalKey(Schema.String).annotate({
    description: "File with the full output, when output was truncated",
  }),
  output: Schema.String.annotate({
    description: "Combined stdout and stderr as one string; there are no separate stdout or stderr fields.",
  }),
})

// What a call's `start` decided, saved for its `wait` and `cancel`, which may run after a resume in another process.
const DurableData = Schema.Struct({
  shellID: Schema.String,
  command: Schema.String,
  timeout: Schema.Number,
  background: Schema.Boolean,
  automation: Schema.Boolean,
  timeoutBackgrounds: Schema.Boolean,
  ...ShellPersistent.fields,
})
type Data = typeof DurableData.Type

type Output = ReturnType<typeof ShellResult.output> & {
  status: "completed" | "running"
  wallTimeSeconds: number
  fullOutputPath?: string
  shellID?: string
  pid?: number
}

const resultMessages = (output: Output, wait: boolean, timeout?: number) => {
  const notice = output.status === "running" ? backgroundInstruction(wait) : ShellResult.notice(output, timeout)
  return [output.output || ShellResult.noOutput(output.exit), ...(notice ? [notice] : [])]
}

const toolResult = (output: Output, wait: boolean, timeout?: number) => {
  return {
    output: {
      ...Struct.omit(output, ["exit", "status", "timeout"]),
      exitCode: output.exit ?? null,
    },
    content: resultMessages(output, wait, timeout).map((text) => ({
      type: "text" as const,
      text,
    })),
    metadata: {
      status: output.status,
      ...ShellResult.metadata(output),
      ...(output.shellID !== undefined ? { shellID: output.shellID } : {}),
      ...(output.pid !== undefined ? { pid: output.pid } : {}),
    },
  }
}

// The error a Code Mode or automation call throws once its timeout stopped the command.
// Only codemode_shell_timeout caps the timeout, so only then does the message name the maximum.
const timedOut = (command: string, timeout: number, output: Output, capped: boolean) => {
  const line = command.trim().split("\n")[0] ?? ""
  const shown = line.length > 80 ? `${line.slice(0, 80)}…` : line
  return [
    !capped
      ? `\`${shown}\` was stopped at its ${timeout / 1_000}-second timeout. If it needs longer, pass a larger timeout.`
      : timeout >= CODEMODE_MAX_TIMEOUT_MS
        ? `\`${shown}\` was stopped at its ${timeout / 1_000}-second timeout, the maximum.`
        : `\`${shown}\` was stopped at its ${timeout / 1_000}-second timeout. If it needs longer, pass a larger timeout (max ${CODEMODE_MAX_TIMEOUT_MS}).`,
    output.output ? `Output so far:\n${output.output.replace(/\n$/, "")}` : "It printed nothing.",
    ...(output.fullOutputPath ? [`Full output: ${output.fullOutputPath}`] : []),
  ].join("\n\n")
}

const wallTimeSeconds = (time: ShellSchema.Time, end: number) => Math.max(0, end - time.started) / 1_000

const backgroundText = (info: ShellSchema.Info, timeout?: number) =>
  [
    `Command moved to the background (shell ID: ${info.id}).`,
    ...(info.pid === undefined ? [] : [`PID: ${info.pid}`]),
    `Output is streaming to: ${info.file}`,
    ...(timeout === undefined
      ? []
      : [
          "",
          `The command did not finish within its timeout of ${timeout / 1_000} seconds and was moved to the background. Do not start another copy while it is running.`,
        ]),
  ].join("\n")

const backgroundResult = (info: ShellSchema.Info, now: number, timeout?: number) => ({
  output: backgroundText(info, timeout),
  wallTimeSeconds: wallTimeSeconds(info.time, now),
  shellID: info.id,
  fullOutputPath: info.file,
  ...(info.pid === undefined ? {} : { pid: info.pid }),
  truncated: false,
  status: "running" as const,
})

// Tells the session how a background command ended, once its job settles.
const notify = Effect.fnUntraced(function* (
  sessions: Pick<Session.Interface, "synthetic">,
  jobs: Job.Interface,
  input: {
    readonly sessionID: SessionSchema.ID
    readonly id: string
    readonly shellID: string
    readonly command: string
    readonly settled: Deferred.Deferred<Output>
    readonly bus: Pick<Bus.Interface, "publish">
    readonly worker?: boolean
    readonly isClosed?: () => Effect.Effect<boolean>
    readonly release: Effect.Effect<void>
  },
) {
  const info = (yield* jobs.wait({ id: input.id })).info
  if (!info || info.status === "running") return
  // Worker teardown (`cancelSession`) cancels jobs without emitting cancel notices.
  if (input.worker && info.status === "cancelled" && !(yield* jobs.isCancelled(input.id))) return
  if (
    CodeModeAgents.isStopping(input.sessionID) ||
    (input.worker && !CodeModeAgents.isOpenWorker(input.sessionID)) ||
    (input.isClosed !== undefined && (yield* input.isClosed()))
  ) {
    if (info.notificationID) yield* jobs.completeBackground(info.notificationID)
    return yield* input.release
  }
  const output = info.status === "completed" ? yield* Deferred.await(input.settled) : undefined
  // Tell watchers the command itself settled, including when `wait` claims the result without a notice below.
  yield* input.bus.publish(ShellCompletion.Ended, {
    sessionID: input.sessionID,
    shellID: input.shellID,
    jobID: input.id,
    command: input.command,
    state: info.status,
    ...(output
      ? {
          output: {
            exitCode: output.exit ?? null,
            output: output.output,
            ...(output.timeout === true ? { timeout: true } : {}),
            ...(output.signal === undefined ? {} : { signal: output.signal }),
            ...(output.killed === undefined ? {} : { killed: true }),
          },
        }
      : {}),
  })
  // `wait` returning this result inline claims the notice.
  if (!(yield* jobs.deliver(input.id))) {
    if (info.notificationID) yield* jobs.completeBackground(info.notificationID)
    return yield* input.release
  }
  const text = output ? (info.output ?? "") : info.status === "error" ? (info.error ?? "Command failed") : "Cancelled"
  // A session deleted while its command ran has no one left to tell.
  yield* sessions
    .synthetic({
      ...(info.notificationID ? { id: info.notificationID } : {}),
      sessionID: input.sessionID,
      description: input.command,
      ...(input.worker ? { resume: false } : {}),
      ...ShellResult.notification({
        jobID: input.id,
        shellID: input.shellID,
        command: input.command,
        state: info.status,
        text,
        output,
      }),
    })
    .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
  if (info.notificationID) yield* jobs.completeBackground(info.notificationID)
  // The session has the result, so the shell no longer needs to outlive the exited cap.
  yield* input.release
})

// Waits for the command to end and reads what it printed.
const finished = Effect.fnUntraced(function* (shell: Shell.Interface, info: ShellSchema.Info) {
  const result = yield* shell.result(info)
  if (!result.capture) return yield* new Shell.NotFoundError({ id: info.id })
  const completed = result.info.time.completed ?? (yield* Clock.currentTimeMillis)
  return {
    ...ShellResult.output(result),
    status: "completed" as const,
    wallTimeSeconds: wallTimeSeconds(result.info.time, completed),
    ...(result.capture.truncated ? { fullOutputPath: result.info.file } : {}),
  }
})

// The job that waits on a command for its call (or its session, once backgrounded).
const startJob = Effect.fnUntraced(function* (
  jobs: Job.Interface,
  shell: Shell.Interface,
  input: {
    readonly sessionID: SessionSchema.ID
    readonly info: ShellSchema.Info
    readonly background?: boolean
    readonly notificationID?: SessionMessage.ID
    readonly timeout?: () => number
  },
) {
  const info = input.info
  const persistent = ShellPersistent.isMarked(info.metadata)
  const settled = yield* Deferred.make<Output>()
  const metadata = {
    sessionID: input.sessionID,
    shellID: info.id,
    ...(persistent ? ShellPersistent.marked : {}),
  }
  // Once the job is gone nothing waits on the result, so the shell need not stay retained.
  const releasing = shell.release(info.id).pipe(Effect.ignore)
  const job = yield* jobs.start({
    // CodeMode children share a tool-call ID, but each shell must own its job.
    id: info.id,
    type: name,
    title: info.command,
    metadata,
    recovery: {
      kind: "shell",
      sessionID: input.sessionID,
      shellID: info.id,
      command: info.command,
      ...(persistent ? ShellPersistent.marked : {}),
    },
    ...(input.notificationID ? { notificationID: input.notificationID } : {}),
    background: input.background,
    run: finished(shell, info).pipe(
      Effect.tap((output) => Deferred.succeed(settled, output)),
      Effect.map((output) => {
        // A wait can claim the job before notify sends the same outcome to the inbox.
        Object.assign(metadata, ShellResult.backgroundMetadata(output))
        return resultMessages(output, false, input.timeout?.()).join("\n\n")
      }),
      // Interrupting the job (its registry closing) stops the command too, unless the server is handing this daemon
      // command over: then it keeps running for the next server, which still needs its result.
      Effect.onInterrupt(() =>
        shell.handoffPrepared(info.id)
          ? Effect.void
          : shell.stop(info.id, "killed").pipe(Effect.ignore, Effect.andThen(releasing)),
      ),
    ),
    // Cancelling the job stops the command, keeping it and its output file. Its retained flag goes with the result.
    cancel: shell.stop(info.id, "killed").pipe(Effect.ignore, Effect.andThen(releasing)),
  })
  return { job, settled }
})

/** The tool result of a call whose command moved to the background. */
export const backgroundToolResult = (info: ShellSchema.Info, wait: boolean) => {
  // Narrowed to what a backgrounded command reports, so it can be published as is.
  const metadata = {
    shellID: info.id,
    status: "running" as const,
    truncated: false,
    ...(info.pid === undefined ? {} : { pid: info.pid }),
  }
  return {
    content: [backgroundText(info), backgroundInstruction(wait)].map((text) => ({
      type: "text" as const,
      text,
    })),
    metadata,
  }
}

// Shells this process has already reattached per Job.Service, so reconnect and the boot sweep cannot both
// register a watcher for the same shell (concurrently or after it settled).
const reattached = new WeakMap<Job.Interface, Set<ShellSchema.ID>>()

/**
 * Watches a command taken over from a previous server as a background job of its session, and notifies the
 * session when it finishes, as for a command the model ran in the background. A finished command's notice is
 * admitted before this returns.
 */
export const reattach = Effect.fnUntraced(function* (input: {
  readonly shell: Shell.Interface
  readonly jobs: Job.Interface
  readonly sessions: Pick<Session.Interface, "synthetic">
  readonly bus: Pick<Bus.Interface, "publish">
  readonly sessionID: SessionSchema.ID
  readonly info: ShellSchema.Info
  // The job's existing durable row, if the previous server had backgrounded it.
  readonly notificationID?: SessionMessage.ID
}) {
  const ids = reattached.get(input.jobs) ?? new Set<ShellSchema.ID>()
  if (!reattached.has(input.jobs)) reattached.set(input.jobs, ids)
  if (ids.has(input.info.id)) return
  ids.add(input.info.id)
  if ((yield* input.jobs.get(input.info.id)) !== undefined) return
  const { job, settled } = yield* startJob(input.jobs, input.shell, { ...input, background: true }).pipe(
    Effect.tapCause(() => Effect.sync(() => ids.delete(input.info.id))),
  )
  const notifying = notify(input.sessions, input.jobs, {
    release: input.shell.release(input.info.id).pipe(Effect.ignore),
    sessionID: input.sessionID,
    id: job.id,
    shellID: input.info.id,
    command: input.info.command,
    settled,
    bus: input.bus,
  })
  const current = yield* input.shell.get(input.info.id).pipe(Effect.option)
  if (Option.isSome(current) && current.value.status !== "running")
    return yield* notifying.pipe(
      Effect.catch((error) =>
        Effect.logWarning("failed to report a recovered shell command", { id: input.info.id, error }),
      ),
    )
  yield* input.shell.watch(notifying)
})

export const Plugin = {
  id: "opencode.tool.shell",
  effect: Effect.fn("ShellTool.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const jobs = yield* Job.Service
    const bus = yield* Bus.Service
    const access = yield* FileAccess.Service
    const currentWorkingDirectory = yield* Environment.workingDirectoryResolver
    const shell = yield* Shell.Service
    const shellSelect = yield* ShellSelect.Service
    const compatibleShell = shellSelect.resolve({ priority: "compat" })
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service
    const ripgrep = yield* RipgrepBinary.Service

    const isPairedMachine = (target: FileAccess.Target) =>
      target.machine !== undefined && !Workspace.isID(target.machine)

    const validateWorkdir = (target: FileAccess.Target) =>
      Environment.typeFollowing(target.environment.files, target.absolute).pipe(
        Effect.catchTag("Environment.NotFound", () =>
          Effect.fail(
            new Error(
              target.machine === undefined
                ? `Working directory does not exist: ${target.absolute}`
                : `Working directory does not exist on ${target.machine}: ${target.absolute}`,
            ),
          ),
        ),
        Effect.flatMap((workdir) =>
          workdir === "directory"
            ? Effect.void
            : Effect.fail(new Error(`Working directory is not a directory: ${target.absolute}`)),
        ),
      )

    const prepare = Effect.fn("ShellTool.prepare")(function* (
      invocation: ShellCreateBefore,
      context: Tool.Context,
      requested: { readonly cwd: string; readonly target: FileAccess.Target },
    ) {
      const workingDirectory = yield* currentWorkingDirectory
      // Resolved before the hooks ran; only a hook that moved the working directory needs it resolved again. It always
      // resolves from a base, so a moved path is a plain path on the machine the command was asked for.
      const target =
        invocation.cwd === requested.cwd
          ? requested.target
          : yield* access.resolve({
              path: invocation.cwd,
              base:
                requested.target.environment.id === workingDirectory.environment.id
                  ? workingDirectory
                  : requested.target,
              kind: "directory",
            })
      invocation.cwd = target.absolute
      const timeout = invocation.timeout
      const requests = yield* ShellPermissions.requests(access, {
        command: invocation.command,
        program: invocation.shell,
        target,
        policy: Effect.gen(function* () {
          const session = yield* sessions.get(context.sessionID)
          const agent = yield* agents.resolve(context.agent)
          return Permission.Policy.fromRules(agent?.permissions ?? [], session.permissions ?? [])
        }),
      })
      yield* Effect.forEach(
        requests,
        (request) => permission.assert({ ...request, ...Permission.invocation(context) }),
        { discard: true },
      )
      // Local and workspace targets validate the directory upfront so a missing cwd fails before spawning.
      // Paired machines skip the upfront stat RPC (saving 1 full wire RTT per shell call) because the worker
      // validates cwd on spawn; we stat only on spawn failure to report the exact directory error.
      if (!isPairedMachine(target)) yield* validateWorkdir(target)
      return { timeout, target }
    })

    // Not in this Location's scope: a daemon command outlives a Location that closes while the server runs, and
    // its session must still hear how it ended.
    const notifyWhenDone = (
      sessionID: SessionSchema.ID,
      id: string,
      shellID: ShellSchema.ID,
      command: string,
      settled: Deferred.Deferred<Output>,
    ) =>
      shell.watch(
        notify(sessions, jobs, {
          release: shell.release(shellID).pipe(Effect.ignore),
          sessionID,
          id,
          shellID,
          command,
          settled,
          bus,
          worker: CodeModeAgents.isOpenWorker(sessionID),
          isClosed: () =>
            sessions.get(sessionID).pipe(
              Effect.map((session) => CodeModeAgents.isClosedWorker(session.id, session.metadata)),
              Effect.orElseSucceed(() => false),
            ),
        }),
      )

    // Stops the command of a call the user asked to stop, and fails the call with the output so far. The command
    // stays observable, output file included.
    const cancelled = Effect.fnUntraced(function* (info: ShellSchema.Info, jobID: string) {
      yield* shell.stop(info.id, "killed").pipe(Effect.ignore)
      // The stop escalates to SIGKILL on its own; the session does not wait for that to settle the call.
      const result = yield* shell.result(info, { wait: INTERRUPT_WAIT })
      // The stopped job settles from the same exit; this only releases it.
      yield* jobs.cancel(jobID)
      const stopped = ShellResult.interrupted(result)
      return yield* new ToolFailure({
        message: stopped.message,
        // The notice ends the message; renderers show what precedes it as the output, like a finished call's.
        metadata: {
          interrupted: true,
          truncated: result.capture?.truncated ?? false,
          shellID: info.id,
          notice: stopped.notice,
        },
      })
    })

    // The calls started in this process, by shell ID: what `wait` and `cancel` need that JSON cannot hold. A call
    // waited on after a resume in another process finds nothing here and reconnects to its shell by ID.
    const running = new Map<
      string,
      {
        readonly info: ShellSchema.Info
        readonly stopped: Deferred.Deferred<void>
        readonly listener: Fiber.Fiber<unknown> | undefined
        readonly started:
          | { readonly job: { readonly id: string }; readonly settled: Deferred.Deferred<Output> }
          | undefined
        // The timeout the result reports: a before hook may change it, and backgrounding clears it.
        readonly timeout: { value: number }
      }
    >()
    const release = (shellID: string) =>
      Effect.suspend(() => {
        const entry = running.get(shellID)
        running.delete(shellID)
        return entry?.listener ? Fiber.interrupt(entry.listener) : Effect.void
      })

    // Spawns the command: everything decided once for the call is in the data it returns.
    const start = (input: StartInput, context: Tool.Context) => {
      const state = flags.current()
      if (state.subagent_join.enabled && context.automation !== undefined && ShellPersistent.isMarked(input))
        return Effect.fail(new ToolFailure({ message: "Persistent shells cannot be started inside automations." }))
      const persistent = state.subagent_join.enabled && ShellPersistent.isMarked(input)
      // Code Mode input has no background parameter; persistent implies background on both surfaces.
      const background = ("background" in input && input.background === true) || persistent
      // A background command's timeout stops it, and so does a Code Mode command's: only the script's own timeout
      // moves the script, with the command, to the background. Without codemode_shell_timeout a Code Mode command
      // runs until it exits, or until an automation's time limit stops the program.
      const stops = background || context.codemode === true
      const codeModeTimeout = context.codemode === true && state.codemode_shell_timeout.enabled
      // A foreground or Code Mode timeout of 0 falls back to the default, so it can't block until the command exits.
      const requested = "timeout" in input ? input.timeout : undefined
      // A persistent shell has no timeout: the before hook below clamps it after plugin hooks run.
      const timeout = codeModeTimeout
        ? Math.min(requested || CODEMODE_TIMEOUT_MS, CODEMODE_MAX_TIMEOUT_MS)
        : stops
          ? (requested ?? 0)
          : Math.min(requested || DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS)
      const finalTimeout = { value: timeout }
      // An automation's code has nobody to hear how a backgrounded command ends. There a timeout stops the command
      // and fails the call, and the command gets no job the session could move to the background or be told about.
      const timeoutBackgrounds = !stops && context.automation === undefined
      // The data, as soon as the command exists: an interrupt delivered as start returns would otherwise leave the
      // command running with nothing to wait on or cancel it.
      let data: Data | undefined
      // Uninterruptible from spawning to returning the data, so an interrupt cannot orphan a started command.
      return Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          // Listens for the user's stop for the whole call, starting before the command does, so a stop always
          // reaches this tool through `cancel` instead of interrupting it, even while the command starts.
          const stopped = yield* Deferred.make<void>()
          const listener = context.cancel
            ? yield* context.cancel.pipe(
                Effect.andThen(Deferred.succeed(stopped, undefined)),
                Effect.interruptible,
                Effect.forkChild({ startImmediately: true }),
              )
            : undefined
          // Raced against the slow work that precedes the command, so a stop then ends the call at once.
          const stoppedBeforeStart = Deferred.await(stopped).pipe(
            Effect.andThen(
              Effect.fail(new ToolFailure({ message: "Command interrupted by the user before it started." })),
            ),
          )
          return yield* Effect.gen(function* () {
            const workingDirectory = yield* currentWorkingDirectory
            // The same default `Shell.create` gives the hooks, so `prepare` can tell whether one moved it.
            const cwd = input.workdir ?? workingDirectory.absolute
            const target = yield* restore(
              Effect.raceFirst(
                access.resolve({
                  path: cwd,
                  base: input.workdir === undefined ? workingDirectory : undefined,
                  kind: "directory",
                }),
                stoppedBeforeStart,
              ),
            )
            // The rg the grep and glob tools use, if already there; the shell never downloads it.
            const rg = target.environment.local ? yield* ripgrep.installed : undefined
            const preparedTarget: { value: FileAccess.Target | undefined } = { value: undefined }
            const info = yield* shell.create(
              {
                command: input.command,
                cwd,
                // The environment a command runs in is settled from the requested working directory, before
                // hooks run. A hook may move the directory; today that cannot change the environment.
                environment: target.environment,
                timeout,
                shell: yield* compatibleShell,
                // The call in the transcript that started the command, so clients can tell whose it is.
                metadata: {
                  sessionID: context.sessionID,
                  callID: (yield* CodeModeTool.Parent) ?? context.id,
                  ...(background ? { background: true } : {}),
                  ...(persistent ? ShellPersistent.marked : {}),
                },
                waited: timeoutBackgrounds,
                // With full_codemode the call waits for the result, possibly in a later server after a restart.
                ...(state.full_codemode.enabled ? { retain: true } : {}),
                toolCall: {
                  sessionID: context.sessionID,
                  assistantMessageID: context.messageID,
                  callID: context.id,
                },
              },
              (invocation) =>
                Effect.gen(function* () {
                  invocation.env.AGENT = "1"
                  invocation.env.OPENCODE = "1"
                  invocation.env.AI_AGENT ||= "opencode"
                  invocation.env.OPENCODE_SESSION_ID = context.sessionID
                  // Appended, so an rg already on the user's PATH still wins, as it does for the search tools.
                  if (rg) {
                    const key = Object.keys(invocation.env).find((name) => name.toUpperCase() === "PATH") ?? "PATH"
                    invocation.env[key] = [invocation.env[key], path.dirname(rg)].filter(Boolean).join(path.delimiter)
                  }
                  // Asking for permission can take a while; a stop then ends the call before any command starts.
                  const prepared = yield* restore(
                    Effect.raceFirst(prepare(invocation, context, { cwd, target }), stoppedBeforeStart),
                  )
                  const final = persistent ? 0 : prepared.timeout
                  finalTimeout.value = final
                  preparedTarget.value = prepared.target
                  // A persistent shell has no timeout, and a direct foreground timeout moves the command to the
                  // background instead of stopping it. Set after the hooks so one that changed timeout cannot arm
                  // a timer.
                  invocation.timeout = timeoutBackgrounds ? 0 : final
                }),
            ).pipe(
              Effect.catchTag("AppProcessError", (error) => {
                const remote = preparedTarget.value
                const cause = PlatformError.isPlatformError(error.cause) ? error.cause.reason.cause : error.cause
                if (
                  remote === undefined ||
                  !isPairedMachine(remote) ||
                  cause instanceof Machine.NotSent ||
                  cause instanceof Machine.Unknown
                )
                  return Effect.fail(error)
                return restore(Effect.raceFirst(validateWorkdir(remote), stoppedBeforeStart)).pipe(
                  Effect.catchTag("Environment.Failed", () => Effect.fail(error)),
                  Effect.andThen(Effect.fail(error)),
                )
              }),
            )
            // Until start returns its data nothing else can release the shell, so a failure here stops it.
            const started = yield* Effect.gen(function* () {
              yield* context.progress({ shellID: info.id })
              return context.automation === undefined
                ? yield* startJob(jobs, shell, {
                    sessionID: context.sessionID,
                    info,
                    background: persistent,
                    timeout: () => finalTimeout.value,
                  })
                : undefined
            }).pipe(
              Effect.onError(() =>
                shell
                  .release(info.id)
                  .pipe(Effect.ignore, Effect.andThen(shell.stop(info.id, "killed").pipe(Effect.ignore))),
              ),
            )
            running.set(info.id, { info, stopped, listener, started, timeout: finalTimeout })
            data = {
              shellID: info.id,
              command: input.command,
              timeout: finalTimeout.value,
              background,
              ...(persistent ? ShellPersistent.marked : {}),
              automation: context.automation !== undefined,
              timeoutBackgrounds,
            }
            return data
          }).pipe(Effect.onError(() => (listener ? Fiber.interrupt(listener) : Effect.void)))
        }),
      ).pipe(
        Effect.annotateSpans({
          "gen_ai.tool.call.id": context.id,
          ...(background ? { "opencode.shell.background": true } : {}),
        }),
        Effect.mapError(toolFailure(`Unable to execute command: ${input.command}`)),
        Effect.onExit((exit) => (data === undefined || Exit.isSuccess(exit) ? Effect.void : cancel(data))),
      )
    }

    // Settles the call: in the process that started it through its job, or after a resume by its shell ID.
    const wait = (data: Data, context: Tool.Context) =>
      Effect.gen(function* () {
        const entry = running.get(data.shellID)
        const timeout = entry?.timeout ?? { value: data.timeout }
        const output = yield* (entry === undefined ? reconnect(data, context) : settle(data, entry, context, timeout)).pipe(
          Effect.ensuring(release(data.shellID)),
        )
        // A Code Mode or automation command its timeout stopped fails the call; the script may catch it.
        if ((context.codemode === true || data.automation) && "timeout" in output && output.timeout)
          return yield* new ToolFailure({
            message: timedOut(
              data.command,
              timeout.value,
              output,
              context.codemode === true && flags.current().codemode_shell_timeout.enabled,
            ),
          })
        return toolResult(output, waitOffered(flags), timeout.value)
      }).pipe(
        // Shell spans, including the job that waits for a backgrounded command, name the call that started them.
        Effect.annotateSpans({
          "gen_ai.tool.call.id": context.id,
          ...(data.background ? { "opencode.shell.background": true } : {}),
        }),
        Effect.mapError(toolFailure(`Unable to execute command: ${data.command}`)),
      )

    const settle = (
      data: Data,
      entry: NonNullable<ReturnType<typeof running.get>>,
      context: Tool.Context,
      finalTimeout: { value: number },
    ) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          const { info, stopped, started } = entry
          if (started === undefined) {
            const output = yield* restore(finished(shell, info))
            yield* shell.release(info.id).pipe(Effect.ignore)
            return output
          }
          const { job, settled } = started
          // Stopped while the command was starting: stop it now.
          if (yield* Deferred.isDone(stopped)) return yield* cancelled(info, job.id)

          if (data.background) {
            yield* jobs.background(job.id)
            yield* notifyWhenDone(context.sessionID, job.id, info.id, info.command, settled)
            return backgroundResult(info, yield* Clock.currentTimeMillis)
          }

          const waiting = jobs.block({ id: job.id, sessionID: context.sessionID })
          const blocked =
            data.timeoutBackgrounds && finalTimeout.value > 0
              ? waiting.pipe(
                  Effect.timeoutOption(finalTimeout.value),
                  Effect.flatMap((result) =>
                    Option.isSome(result)
                      ? Effect.succeed(result.value)
                      : jobs
                          .background(job.id)
                          .pipe(
                            Effect.map((info) =>
                              info ? { type: "backgrounded" as const, info, timedOut: true } : undefined,
                            ),
                          ),
                  ),
                )
              : waiting
          // A user's stop arrives through `cancel`. Any other interrupt reaches the call's `cancel` phase.
          const outcome = yield* restore(
            Effect.raceFirst(
              blocked.pipe(Effect.map((result) => ({ type: "settled" as const, result }))),
              Deferred.await(stopped).pipe(Effect.as({ type: "cancelled" as const })),
            ),
          )
          if (outcome.type === "cancelled") return yield* cancelled(info, job.id)
          const result = outcome.result
          if (result?.type === "backgrounded") {
            yield* shell.timeout(info.id, 0)
            const elapsed = "timedOut" in result ? finalTimeout.value : undefined
            finalTimeout.value = 0
            yield* notifyWhenDone(context.sessionID, job.id, info.id, info.command, settled)
            return backgroundResult(info, yield* Clock.currentTimeMillis, elapsed)
          }
          // The call reads the result now; its job no longer keeps the shell.
          yield* shell.release(info.id).pipe(Effect.ignore)
          if (result?.info.status === "error")
            return yield* Effect.fail(new Error(result.info.error ?? "Command failed"))
          if (result?.info.status === "cancelled") return yield* Effect.fail(new Error("Command cancelled"))

          return yield* Deferred.await(settled)
        }),
      )

    // After a resume in another process: the command is found by its shell ID, still running or already exited.
    const reconnect = Effect.fnUntraced(function* (data: Data, context: Tool.Context) {
      const id = data.shellID
      if (!Schema.is(ID)(id))
        return yield* new ToolFailure({ message: `The durable shell call has an invalid shell ID: ${id}` })
      const info = yield* shell.get(id).pipe(
        Effect.catchTag("Shell.NotFoundError", () =>
          Effect.fail(
            new ToolFailure({
              message: `Shell command ${id} is no longer available. It may have been lost with the process daemon that ran it.`,
            }),
          ),
        ),
      )
      // A persistent shell is never waited on after a handoff: make sure it has a job again, then report the
      // still-running handle immediately.
      if (ShellPersistent.isMarked(data)) {
        if ((yield* jobs.get(id)) === undefined) {
          const pending = (yield* jobs.pendingBackground).find((item) => item.id === id)
          yield* reattach({
            shell,
            jobs,
            sessions,
            bus,
            sessionID: context.sessionID,
            info,
            ...(pending ? { notificationID: pending.notificationID } : {}),
          })
        }
        return backgroundResult(info, yield* Clock.currentTimeMillis)
      }
      const output = yield* finished(shell, info).pipe(
        Effect.catchTag("Shell.NotFoundError", () =>
          Effect.fail(new ToolFailure({ message: `Shell command ${id} ended and its output is no longer available.` })),
        ),
      )
      yield* shell.release(id).pipe(Effect.ignore)
      return output
    })

    // A real interrupt stops the command, unless the server is handing its daemon over: then the command and its job
    // keep running, and the next server takes the call over and moves the command to the background. An
    // automation's command has no job to hand over.
    const cancel = (data: Data) =>
      Effect.gen(function* () {
        yield* release(data.shellID)
        if (!Schema.is(ID)(data.shellID)) return
        // A handed-over daemon command is resumed by the next server, which still needs the finished command.
        if (!data.automation && shell.handoffPrepared(data.shellID)) return
        // The call is over without reading a result, so nothing needs the shell kept.
        yield* shell.release(data.shellID).pipe(Effect.ignore)
        if (data.automation) return yield* shell.stop(data.shellID, "killed").pipe(Effect.ignore)
        // The job is the shell's ID. Without it here, as after a resume in another process, stop the shell itself.
        const job = yield* jobs.cancel(data.shellID).pipe(Effect.orElseSucceed(() => undefined))
        if (job === undefined) yield* shell.stop(data.shellID, "killed").pipe(Effect.ignore)
      })

    // The JSON a durable call saves; a resumed one is checked before it is trusted.
    const decodeData = Schema.decodeUnknownOption(DurableData)
    const execute = Tool.durable<StartInput, typeof StructuredOutput, Data>({
      start,
      wait: (data, context) =>
        Option.match(decodeData(data), {
          onNone: () => Effect.fail(new Tool.Error({ message: "The durable shell call has no shell ID." })),
          onSome: (data) => wait(data, context),
        }),
      cancel: (data, _context) =>
        Option.match(decodeData(data), {
          onNone: () => Effect.void,
          onSome: cancel,
        }),
    })

    // The descriptions name the selected shell, so they're rebuilt whenever it changes.
    yield* bus.subscribe(ShellSelect.Event.Updated).pipe(
      Stream.runForEach(() => ctx.tool.reload()),
      Effect.forkScoped({ startImmediately: true }),
    )
    const runSync = Effect.runSyncWith(yield* Effect.context())
    yield* ctx.tool
      .transform((editor) => {
        // Named in both the direct and the Code Mode description, so a model knows the shell either way.
        const shellName = ShellSelect.name(runSync(compatibleShell))
        const state = flags.current()
        const codeModeTimeout = state.codemode_shell_timeout.enabled
        const join = state.subagent_join.enabled
        editor.add({
          name,
          // With full_codemode, shell is allowed in Code Mode and pinned so the catalog always lists it.
          options: state.full_codemode.enabled
            ? {
                codemode: {
                  pinned: true,
                  description: description(shellName, true, codeModeTimeout, join),
                  input: join
                    ? codeModeTimeout
                      ? CodeModePersistentTimeoutInput
                      : CodeModePersistentInput
                    : codeModeTimeout
                      ? CodeModeTimeoutInput
                      : CodeModeInput,
                  ...(join ? {} : codeModeTimeout ? { output: CodeModeOutput } : {}),
                },
              }
            : { codemode: false },
          description: description(shellName, false, false, join),
          input: input(waitOffered(flags), join),
          output: StructuredOutput,
          execute,
        })
      })
      .pipe(Effect.orDie)
  }),
}
