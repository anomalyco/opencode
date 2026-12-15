import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Commands } from "../commands"
import { Runtime } from "../../framework/runtime"
import { Config } from "../../config"
import { Context, Effect, FileSystem, Option, Queue, Schedule, Semaphore } from "effect"
import { CliError } from "effect/cli"
import { ServerConnection } from "../../services/server-connection"
import { ServiceConfig } from "../../services/service-config"
import { Updater } from "../../services/updater"
import { UpdatePreflight } from "../../services/update-preflight"
import { Npm } from "@opencode/util/npm"
import {
  OPENCODE_ARTIFACT,
  OPENCODE_CHANNEL,
  OPENCODE_HIGHLIGHTS,
  OPENCODE_LOCAL,
  OPENCODE_VERSION,
} from "../../version"
import { Env } from "../../env"
import { Service } from "@opencode/client/effect/service"
import { OpenCode } from "@opencode/client/promise"
import { findSession } from "../../session-target"
import { errorMessage } from "../../util/error"

export default Runtime.handler(Commands, (input) =>
  Effect.gen(function* () {
    const requestedDirectory = Option.getOrUndefined(input.directory)
    const requestedServer = Option.getOrUndefined(input.server)
    if (requestedDirectory !== undefined) {
      const isDirectory = yield* FileSystem.FileSystem.pipe(
        Effect.flatMap((fileSystem) => fileSystem.stat(requestedDirectory)),
        Effect.map((info) => info.type === "Directory"),
        Effect.orElseSucceed(() => false),
      )
      // `opencode login` reads as a mistyped command more often than a directory, so answer with help, not ENOENT.
      if (!isDirectory)
        return yield* new CliError.ShowHelp({
          commandPath: [Commands.name],
          errors: [new CliError.ValidationError({ message: `No directory or command named "${requestedDirectory}"` })],
        })
      process.chdir(requestedDirectory)
    }
    const preflight = UpdatePreflight.make()
    yield* Effect.addFinalizer(() => Effect.promise(() => preflight.close()))
    const serviceStarts = yield* Queue.unbounded<{
      readonly reason: "missing" | "version-mismatch"
      readonly previousVersion?: string
    }>()
    yield* Queue.take(serviceStarts).pipe(
      Effect.flatMap((event) => Effect.logInfo("background service starting", event)),
      Effect.forever,
      Effect.forkScoped,
    )
    const server = yield* ServerConnection.resolve({
      server: requestedServer,
      standalone: input.standalone,
      mismatch: "replace",
      onStart: (reason, previousVersion) => {
        Queue.offerUnsafe(serviceStarts, { reason, previousVersion })
        if (reason === "version-mismatch" && preflight.begin(previousVersion)) return
        process.stderr.write(
          reason === "version-mismatch"
            ? "Restarting background server (version mismatch)...\n"
            : "Starting background server...\n",
        )
      },
    }).pipe(
      Effect.tapError(() =>
        Effect.promise(() => preflight.fail("OpenCode update could not start the new background service")),
      ),
    )
    const session = Option.getOrUndefined(input.session)
    // A missing --session ID becomes the ID of the session the first prompt creates.
    const sessionExists =
      session !== undefined &&
      (yield* Effect.tryPromise({
        try: () =>
          findSession(OpenCode.make({ baseUrl: server.endpoint.url, headers: Service.headers(server.endpoint) }), session),
        catch: (cause) => new Error(errorMessage(cause)),
      })) !== undefined
    const updater = yield* Updater.Service
    let installing: string | undefined
    let latest: Updater.RunResult | undefined
    const installListeners = new Set<(version: string) => void>()
    const resultListeners = new Set<(result: Updater.RunResult) => void>()
    // Background checks, `/update` lookups, and manual installs take turns so two installs never overlap.
    const checking = yield* Semaphore.make(1)
    yield* updater
      .run((version) => {
        installing = version
        installListeners.forEach((notify) => notify(version))
      })
      .pipe(
        Effect.ensuring(Effect.sync(() => (installing = undefined))),
        Effect.tap((result) =>
          Effect.sync(() => {
            if (!result || (result.type === latest?.type && result.version === latest.version)) return
            latest = result
            resultListeners.forEach((notify) => notify(result))
          }),
        ),
        checking.withPermits(1),
        Effect.repeat(Schedule.spaced("10 minutes")),
        Effect.forkScoped({ startImmediately: true }),
      )
    preflight.loading()
    const config = yield* Config.Service
    const npm = yield* Npm.Service
    const fileSystem = yield* FileSystem.FileSystem
    const runServicePromise = Effect.runPromiseWith(Context.make(FileSystem.FileSystem, fileSystem))
    const context = yield* Effect.context<FileSystem.FileSystem>()
    const runFork = Effect.runForkWith(context)
    const runPromise = Effect.runPromiseWith(context)
    const service = server.service
    const channel = process.env.OPENCODE_TUI_CHANNEL ?? OPENCODE_CHANNEL
    const { run } = yield* Effect.promise(() => import("@opencode/tui"))
    yield* run({
      app: {
        name: process.env.OPENCODE_CLIENT ?? OPENCODE_ARTIFACT,
        version: OPENCODE_VERSION,
        channel,
        highlights: OPENCODE_HIGHLIGHTS,
      },
      server: {
        endpoint: server.endpoint,
        storageKey:
          requestedServer === undefined ? undefined : yield* ServiceConfig.storageKey(requestedServer, channel),
        // Managed and standalone servers run here; an explicit --server may be on another machine.
        local: requestedServer === undefined,
        service: service
          ? {
              reconnect: (signal) => runServicePromise(service.reconnect(), { signal }),
              restart: () => runServicePromise(service.restart()),
            }
          : undefined,
      },
      args: {
        continue: input.continue,
        sessionID: sessionExists ? session : undefined,
        newSessionID: sessionExists ? undefined : session,
        prompt: Option.getOrUndefined(input.prompt),
        auto: input.auto || input.yolo || input.dangerouslySkipPermissions,
      },
      config: {
        path: config.path,
        get: () => runPromise(config.get()),
        update: (update) => runPromise(config.update(update)),
      },
      updater: {
        remote: requestedServer !== undefined,
        subscribe: (notify) => {
          if (latest) notify(latest)
          resultListeners.add(notify)
          return () => resultListeners.delete(notify)
        },
        check: (signal, notify) => {
          if (installing) notify(installing)
          installListeners.add(notify)
          return runPromise(checking.withPermits(1)(updater.check()), { signal }).finally(() =>
            installListeners.delete(notify),
          )
        },
        apply: (version) => runPromise(checking.withPermits(1)(updater.apply(version))),
      },
      packages: {
        prepare: (spec, install = true) => runPromise(install ? npm.add(spec) : npm.resolve(spec)),
      },
      environment: requestedServer === undefined ? Env.session() : undefined,
      // Nothing is reported for an explicit --server, which may need a password the command cannot carry: the resumed
      // command starts in a fresh environment, and a password in it would be stored in the terminal's record. A build
      // run from source does not report either: the terminal would resolve the bare command to an installed release,
      // whose channel does not have the session.
      programResume:
        Env.programResumeToken && requestedServer === undefined && !OPENCODE_LOCAL
          ? {
              token: Env.programResumeToken,
              // The name this build installs as, so the Node build resumes as opencode2-node. The terminal looks it up
              // on PATH, so it brings back whichever install that name finds there.
              command: Commands.name,
              // The directory argument needs no flag: the resume command runs in the directory OpenCode chdir'd to.
              standalone: input.standalone,
            }
          : undefined,
      terminalHandoff: () => preflight.finish(),
      log: (level, message, tags) => {
        const effect =
          level === "debug"
            ? Effect.logDebug(message, tags)
            : level === "warn"
              ? Effect.logWarning(message, tags)
              : level === "error"
                ? Effect.logError(message, tags)
                : Effect.logInfo(message, tags)
        runFork(effect)
      },
    }).pipe(Effect.provide(LayerNode.compile(Global.node)))
  }),
)
