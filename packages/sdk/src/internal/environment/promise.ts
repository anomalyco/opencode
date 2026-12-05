import type { EnvironmentDriver } from "@opencode/core/environment/driver"
import type { FilesImpl } from "@opencode/core/environment/files"
import { makeMemoryDriver } from "@opencode/core/environment/memory"
import { Identity } from "@opencode/core/machine/identity"
import { WorkerClient } from "@opencode/core/machine/worker-client"
import type { WorkspaceProvider } from "@opencode/core/workspace/provider"
import { Environment } from "@opencode/schema/environment"
import { Workspace } from "@opencode/schema/workspace"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Duration, Effect, Exit, PlatformError, Redacted, Scope, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import type {
  DialWebSocketInput,
  Driver,
  DriverOptions,
  EnvironmentFilesImpl,
  ExecProcess,
  FromStdioInput,
  FromWebSocketInput,
  HostIdentity,
  MakeDriverInput,
  MemoryDriver,
  PromiseWorkspaceProvider,
  WebSocketLike,
} from "./promise-types"

interface DriverEntry {
  acquired: boolean
  closed: boolean
  readonly close: () => Promise<void>
  readonly acquire: () => Effect.Effect<EnvironmentDriver.Driver, Workspace.ProviderError, Scope.Scope>
}

const hostSigners = new WeakMap<HostIdentity, Identity.Signer>()
const driverEntries = new WeakMap<Driver, DriverEntry>()

const errorMessage = (cause: unknown) => (cause instanceof Error ? cause.message : String(cause))

const toProviderError = (cause: unknown) =>
  cause instanceof Workspace.ProviderError
    ? cause
    : new Workspace.ProviderError({ message: errorMessage(cause), cause })

const toFileError = (path: string, cause: unknown): Environment.FileError => {
  if (
    cause instanceof Environment.NotFound ||
    cause instanceof Environment.WrongKind ||
    cause instanceof Environment.Failed
  ) {
    return cause
  }
  return new Environment.Failed({ path, cause })
}

const toPlatformError = (method: string, cause: unknown) =>
  PlatformError.systemError({
    _tag: "Unknown",
    module: "EnvironmentDriver",
    method,
    description: errorMessage(cause),
    cause,
  })

const unsupported = (detail: string) =>
  PlatformError.badArgument({
    module: "EnvironmentDriver",
    method: "spawn",
    description: `${detail} not supported by EnvironmentDriver.make`,
  })

const reveal = (value: string | Redacted.Redacted<string>) =>
  Redacted.isRedacted(value) ? Redacted.value(value) : value

const memoAsync = <A>(thunk: () => Promise<A>): Effect.Effect<A, unknown> => {
  let pending: Promise<A> | undefined
  return Effect.tryPromise(() => {
    if (!pending) {
      pending = Promise.resolve()
        .then(thunk)
        .catch((err) => {
          pending = undefined
          throw err
        })
    }
    return pending
  })
}

const toEffectOptions = (options: DriverOptions | undefined): EnvironmentDriver.DriverOptions | undefined => {
  if (!options) return undefined
  const home = options.home
  const rg = options.rg
  return {
    ...(options.shell === undefined ? {} : { shell: options.shell }),
    ...(options.caseInsensitive === undefined ? {} : { caseInsensitive: options.caseInsensitive }),
    ...(home === undefined ? {} : { home: typeof home === "string" ? Effect.succeed(home) : memoAsync(home) }),
    ...(rg === undefined ? {} : { rg: typeof rg === "string" ? Effect.succeed(rg) : memoAsync(rg) }),
  }
}

export const toPromiseHostIdentity = (signer: Identity.Signer): HostIdentity => {
  const identity: HostIdentity = {
    publicKey: () => Effect.runPromise(signer.publicKey()),
    sign: (bytes) => Effect.runPromise(signer.sign(bytes)),
  }
  hostSigners.set(identity, signer)
  return identity
}

export const toEffectSigner = (hostIdentity: HostIdentity): Identity.Signer => {
  const existing = hostSigners.get(hostIdentity)
  if (existing) return existing
  return {
    publicKey: () =>
      Effect.tryPromise({
        try: () => hostIdentity.publicKey(),
        catch: (cause) => new Identity.InvalidKey({ file: "host-identity", reason: errorMessage(cause) }),
      }),
    sign: (bytes) =>
      Effect.tryPromise({
        try: () => hostIdentity.sign(bytes),
        catch: (cause) => new Identity.InvalidKey({ file: "host-identity", reason: errorMessage(cause) }),
      }),
  }
}

const fromReadableStream = (readable: ReadableStream<Uint8Array>, method: string) =>
  Stream.fromReadableStream({
    evaluate: () => readable,
    onError: (cause) => toPlatformError(method, cause),
  })

const adaptFiles = (files: Partial<EnvironmentFilesImpl> | undefined): Partial<FilesImpl> | undefined => {
  if (!files) return undefined
  const read = files.read
  const write = files.write
  const stat = files.stat
  const list = files.list
  const remove = files.remove
  const move = files.move
  const mkdir = files.mkdir
  const append = files.append
  return {
    ...(read
      ? {
          read: (path, range) =>
            Effect.tryPromise({
              try: () => read(path, range),
              catch: (cause) => toFileError(path, cause),
            }),
        }
      : {}),
    ...(write
      ? {
          write: (path, bytes) =>
            Effect.tryPromise({
              try: () => write(path, bytes),
              catch: (cause) => {
                const err = toFileError(path, cause)
                return err instanceof Environment.Failed ? err : new Environment.Failed({ path, cause: err })
              },
            }),
        }
      : {}),
    ...(stat
      ? {
          stat: (path) =>
            Effect.tryPromise({
              try: () => stat(path),
              catch: (cause) => {
                const err = toFileError(path, cause)
                return err instanceof Environment.NotFound || err instanceof Environment.Failed
                  ? err
                  : new Environment.Failed({ path, cause: err })
              },
            }),
        }
      : {}),
    ...(list
      ? {
          list: (path) =>
            Effect.tryPromise({
              try: () => list(path),
              catch: (cause) => toFileError(path, cause),
            }),
        }
      : {}),
    ...(remove
      ? {
          remove: (path) =>
            Effect.tryPromise({
              try: () => remove(path),
              catch: (cause) => {
                const err = toFileError(path, cause)
                return err instanceof Environment.Failed ? err : new Environment.Failed({ path, cause: err })
              },
            }),
        }
      : {}),
    ...(move
      ? {
          move: (from, to) =>
            Effect.tryPromise({
              try: () => move(from, to),
              catch: (cause) => {
                const err = toFileError(from, cause)
                return err instanceof Environment.NotFound || err instanceof Environment.Failed
                  ? err
                  : new Environment.Failed({ path: from, cause: err })
              },
            }),
        }
      : {}),
    ...(mkdir
      ? {
          mkdir: (path) =>
            Effect.tryPromise({
              try: () => mkdir(path),
              catch: (cause) => {
                const err = toFileError(path, cause)
                return err instanceof Environment.Failed ? err : new Environment.Failed({ path, cause: err })
              },
            }),
        }
      : {}),
    ...(append
      ? {
          append: (path, bytes) =>
            Effect.tryPromise({
              try: () => append(path, bytes),
              catch: (cause) => {
                const err = toFileError(path, cause)
                return err instanceof Environment.Failed ? err : new Environment.Failed({ path, cause: err })
              },
            }),
        }
      : {}),
  }
}

const closeSafely = (close: () => Promise<void>) =>
  Effect.tryPromise({ try: close, catch: () => undefined }).pipe(Effect.ignore)

const registerDriver = <Extra extends object = Record<never, never>>(
  coreDriver: EnvironmentDriver.Driver,
  onClose: () => Promise<void>,
  extra?: Extra,
): Driver & Extra => {
  let closing: Promise<void> | undefined
  const entry: DriverEntry = {
    acquired: false,
    closed: false,
    close: () => {
      entry.closed = true
      return (closing ??= Promise.resolve().then(onClose))
    },
    acquire: () => Effect.acquireRelease(Effect.succeed(coreDriver), () => closeSafely(entry.close)),
  }
  const handle = Object.assign({ close: entry.close }, extra) as Driver & Extra
  driverEntries.set(handle, entry)
  return handle
}

export const makeDriver = (impl: MakeDriverInput): Driver => {
  const spawner = ChildProcessSpawner.make((command) =>
    Effect.gen(function* () {
      if (command._tag === "PipedCommand") return yield* unsupported("piped commands are")
      const opts = command.options
      if (opts.shell) return yield* unsupported("the shell option is")
      if (opts.additionalFds) return yield* unsupported("extra file descriptors are")
      if (opts.cwd === undefined) return yield* unsupported("a command without a working directory is")

      const rawStdin =
        opts.stdin === undefined || typeof opts.stdin === "string" || Stream.isStream(opts.stdin)
          ? (opts.stdin ?? "ignore")
          : opts.stdin.stream
      if (rawStdin !== "ignore" && !Stream.isStream(rawStdin)) {
        return yield* unsupported("stdin mode is")
      }
      const stdin: ReadableStream<Uint8Array> | "ignore" = Stream.isStream(rawStdin)
        ? Stream.toReadableStream(rawStdin)
        : "ignore"

      const controller = new AbortController()
      const env = Object.fromEntries(
        Object.entries(opts.env ?? {}).map(([key, value]) => [key, value === undefined ? undefined : reveal(value)]),
      )
      const cwd = opts.cwd

      const proc = yield* Effect.callback<ExecProcess, PlatformError.PlatformError>((resume, signal) => {
        signal.addEventListener("abort", () => controller.abort(), { once: true })
        let pending: Promise<ExecProcess>
        try {
          pending = impl.exec({
            command: command.command,
            args: command.args.map(reveal),
            cwd,
            env,
            stdin,
            signal: controller.signal,
          })
        } catch (cause) {
          if (!signal.aborted) resume(Effect.fail(toPlatformError("spawn", cause)))
          return
        }
        pending.then(
          (started) => {
            if (signal.aborted) {
              void Promise.resolve()
                .then(() => started.kill("SIGKILL"))
                .catch(() => {})
              return
            }
            resume(Effect.succeed(started))
          },
          (cause) => {
            if (!signal.aborted) resume(Effect.fail(toPlatformError("spawn", cause)))
          },
        )
      })

      let settled = false
      const exitPromise = proc.exitCode.then(
        (result) => {
          settled = true
          return result
        },
        (error) => {
          settled = true
          throw error
        },
      )
      // Prevent unhandled rejection if caller drops the handle before awaiting exitCode.
      void exitPromise.catch(() => {})

      const sendKill = (signal?: string) =>
        Effect.tryPromise({
          try: async () => {
            await proc.kill(signal)
          },
          catch: (cause) => toPlatformError("kill", cause),
        })

      const stop = (signal: string, forceKillAfter?: Duration.Input) =>
        Effect.suspend(() => {
          if (settled) return Effect.void
          const sent = sendKill(signal)
          if (forceKillAfter === undefined) return sent
          return sent.pipe(
            Effect.andThen(
              Effect.tryPromise({ try: () => exitPromise, catch: () => undefined }).pipe(
                Effect.asVoid,
                Effect.ignore,
                Effect.timeoutOrElse({
                  duration: forceKillAfter,
                  orElse: () => (settled ? Effect.void : sendKill("SIGKILL")),
                }),
              ),
            ),
          )
        })

      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          controller.abort()
          if (!proc.stdout.locked) void proc.stdout.cancel().catch(() => {})
          if (!proc.stderr.locked) void proc.stderr.cancel().catch(() => {})
        }).pipe(
          Effect.andThen(
            stop(opts.killSignal ?? "SIGTERM", opts.forceKillAfter ?? CrossSpawnSpawner.RELEASE_FORCE_KILL_AFTER).pipe(
              Effect.ignore,
            ),
          ),
        ),
      )

      let view: "merged" | "separate" | undefined
      const consumed = new Set<"stdout" | "stderr" | "all">()
      const select = (
        name: "stdout" | "stderr" | "all",
        mode: "merged" | "separate",
        build: () => Stream.Stream<Uint8Array, PlatformError.PlatformError>,
      ) =>
        Stream.suspend(() => {
          if (view === undefined) view = mode
          if (view !== mode) {
            return Stream.fail(
              PlatformError.badArgument({
                module: "EnvironmentDriver",
                method: "output",
                description: "read either all, or stdout and stderr, not both",
              }),
            )
          }
          if (consumed.has(name)) {
            return Stream.fail(
              PlatformError.badArgument({
                module: "EnvironmentDriver",
                method: "output",
                description: `${name} stream was already consumed`,
              }),
            )
          }
          consumed.add(name)
          return build()
        })

      return ChildProcessSpawner.makeHandle({
        pid: ChildProcessSpawner.ProcessId(proc.pid),
        exitCode: Effect.tryPromise({
          try: () => exitPromise,
          catch: (cause) => toPlatformError("exitCode", cause),
        }).pipe(
          Effect.flatMap((result) =>
            result.code === null
              ? Effect.fail(
                  toPlatformError(
                    "exitCode",
                    new CrossSpawnSpawner.KilledBySignal((result.signal ?? "SIGTERM") as NodeJS.Signals),
                  ),
                )
              : Effect.succeed(ChildProcessSpawner.ExitCode(result.code)),
          ),
        ),
        isRunning: Effect.sync(() => !settled),
        kill: (killOpts) =>
          stop(killOpts?.killSignal ?? opts.killSignal ?? "SIGTERM", killOpts?.forceKillAfter ?? opts.forceKillAfter),
        stdin: Sink.fail(unsupported("piped stdin sink is")),
        stdout: select("stdout", "separate", () => fromReadableStream(proc.stdout, "stdout")),
        stderr: select("stderr", "separate", () => fromReadableStream(proc.stderr, "stderr")),
        all: select("all", "merged", () =>
          Stream.merge(fromReadableStream(proc.stdout, "stdout"), fromReadableStream(proc.stderr, "stderr")),
        ),
        getInputFd: () => Sink.fail(unsupported("extra file descriptors are")),
        getOutputFd: () => Stream.fail(unsupported("extra file descriptors are")),
        unref: Effect.succeed(Effect.void),
      })
    }),
  )

  const coreDriver: EnvironmentDriver.Driver = {
    spawner,
    overrides: adaptFiles(impl.files),
    options: toEffectOptions(impl.options),
  }

  return registerDriver(coreDriver, async () => {
    await impl.close?.()
  })
}

export const makeMemory = (): MemoryDriver => {
  const memory = makeMemoryDriver()
  return registerDriver(memory, async () => {}, {
    symlink: (target: string, path: string) => Effect.runPromise(memory.symlink(target, path)),
  })
}

const wrapScopedDriver = (
  scope: Scope.Closeable,
  run: Effect.Effect<EnvironmentDriver.Driver, unknown, Scope.Scope>,
): Promise<Driver> => {
  // Start synchronously in the caller's turn so WebSocket listeners attach before any `await`.
  const promise = Effect.runPromise(
    run.pipe(
      Effect.provideService(Scope.Scope, scope),
      Effect.onError((cause) => Scope.close(scope, Exit.failCause(cause))),
    ),
  )
  return promise.then((coreDriver) =>
    registerDriver(coreDriver, () => Effect.runPromise(Scope.close(scope, Exit.void))),
  )
}

export const connectWebSocket = (input: FromWebSocketInput): Promise<Driver> => {
  const scope = Scope.makeUnsafe()
  return wrapScopedDriver(
    scope,
    WorkerClient.fromWebSocket(input.socket).pipe(
      Effect.flatMap((carrier) =>
        WorkerClient.dial(input.id, carrier, {
          peerKey: input.peerKey,
          hostIdentity: toEffectSigner(input.hostIdentity),
        }),
      ),
    ),
  )
}

const openWebSocket = (url: string, headers: Readonly<Record<string, string>> | undefined): WebSocketLike =>
  // Bun and Node accept `{ headers }` as the second WebSocket constructor argument; DOM lib types only declare protocols.
  headers ? new WebSocket(url, { headers } as never) : new WebSocket(url)

export const dialWebSocketConnection = async (input: DialWebSocketInput): Promise<Driver> => {
  const socket = openWebSocket(input.url, input.headers)
  return connectWebSocket({
    id: input.id,
    socket,
    peerKey: input.peerKey,
    hostIdentity: input.hostIdentity,
  })
}

export const connectStdio = (input: FromStdioInput): Promise<Driver> => {
  const scope = Scope.makeUnsafe()
  const stdinSink = Sink.fromWritableStream({
    evaluate: () => input.stdin,
    onError: (cause) => cause,
  })
  const stdoutStream = Stream.fromReadableStream({
    evaluate: () => input.stdout,
    onError: (cause) => cause,
  })
  return wrapScopedDriver(
    scope,
    Effect.gen(function* () {
      if (input.close) {
        const onClose = input.close
        yield* Effect.addFinalizer(() => closeSafely(async () => await onClose()))
      }
      return yield* WorkerClient.stdio(input.id, { stdin: stdinSink, stdout: stdoutStream })
    }),
  )
}

/** Unwraps a single-use opaque Promise `Driver` into its scoped Core `EnvironmentDriver.Driver`. */
export const acquireDriver = (
  driver: Driver,
): Effect.Effect<EnvironmentDriver.Driver, Workspace.ProviderError, Scope.Scope> =>
  Effect.suspend(() => {
    const entry = driverEntries.get(driver)
    if (!entry) {
      return closeSafely(() => Promise.resolve().then(() => driver.close())).pipe(
        Effect.andThen(
          Effect.fail(
            new Workspace.ProviderError({
              message: "Expected a Driver created by EnvironmentDriver or WorkerTransport",
            }),
          ),
        ),
      )
    }
    if (entry.acquired || entry.closed) {
      return Effect.fail(
        new Workspace.ProviderError({
          message: "Driver was already acquired or closed; return a fresh Driver from connect()",
        }),
      )
    }
    entry.acquired = true
    return entry.acquire()
  })

/** Adapts a Promise `WorkspaceProvider` to Core's Effect `WorkspaceProvider.Interface`. */
export const toEffectWorkspaceProvider = (provider: PromiseWorkspaceProvider): WorkspaceProvider.Interface => ({
  ...(provider.options ? { options: toEffectOptions(provider.options) } : {}),
  create: ({ workspaceID, hostIdentity }) =>
    Effect.tryPromise({
      try: (signal) =>
        provider.create({
          workspaceID,
          hostIdentity: toPromiseHostIdentity(hostIdentity),
          signal,
        }),
      catch: toProviderError,
    }),
  connect: ({ workspaceID, binding, saveBinding, hostIdentity }) =>
    Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const handle = yield* restore(
          Effect.callback<Driver, Workspace.ProviderError>((resume, signal) => {
            let pending: Promise<Driver>
            try {
              pending = provider.connect({
                workspaceID,
                binding,
                saveBinding: (next) => Effect.runPromise(saveBinding(next)),
                hostIdentity: toPromiseHostIdentity(hostIdentity),
                signal,
              })
            } catch (cause) {
              if (!signal.aborted) resume(Effect.fail(toProviderError(cause)))
              return
            }
            pending.then(
              (driver) => {
                if (signal.aborted) {
                  void Promise.resolve()
                    .then(() => driver.close())
                    .catch(() => {})
                  return
                }
                resume(Effect.succeed(driver))
              },
              (cause) => {
                if (!signal.aborted) resume(Effect.fail(toProviderError(cause)))
              },
            )
          }),
        )
        return yield* acquireDriver(handle)
      }),
    ),
  suspendForIdle: ({ workspaceID, binding, saveBinding }) =>
    Effect.tryPromise({
      try: (signal) =>
        provider.suspendForIdle({
          workspaceID,
          binding,
          saveBinding: (next) => Effect.runPromise(saveBinding(next)),
          signal,
        }),
      catch: toProviderError,
    }),
  destroy: ({ workspaceID, binding }) =>
    Effect.tryPromise({
      try: (signal) => provider.destroy({ workspaceID, binding, signal }),
      catch: toProviderError,
    }),
})
