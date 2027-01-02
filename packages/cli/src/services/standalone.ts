import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Deferred, Duration, Effect, Schema, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { randomBytes } from "node:crypto"
import { ShutdownDeadline } from "../shutdown-deadline"
import { selfCommand } from "../util/process"

const Ready = Schema.Struct({ url: Schema.String })
const decodeReady = Schema.decodeUnknownPromise(Schema.fromJsonString(Ready))

type Options = {
  readonly command?: ReadonlyArray<string>
  /** How long to wait for the server's ready line before giving up. */
  readonly readyTimeout?: Duration.Input
}

const startupDirectory = process.cwd()

function command(password: string, options: Options) {
  const [executable, ...args] = options.command ?? [...selfCommand(), "serve"]
  if (!executable) throw new Error("Failed to resolve standalone server command")
  // CrossSpawnSpawner strips inherited OTEL_* from child processes; keep them for OpenCode's own server.
  const otel = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.toUpperCase().startsWith("OTEL_")))
  return ChildProcess.make(executable, [...args, "--stdio", "--port", "0"], {
    cwd: startupDirectory,
    // Explicit entry wins over anything inherited, so a user-exported
    // OPENCODE_PASSWORD cannot shadow the child's lease credential.
    env: { ...otel, OPENCODE_PASSWORD: password },
    extendEnv: true,
    // The server treats EOF on this pipe as the end of its ownership lease.
    // The OS closes it even when the TUI is killed before Effect finalizers run.
    stdin: "pipe",
    stderr: process.env.OPENCODE_PRINT_LOGS === "1" ? "inherit" : "ignore",
    killSignal: "SIGTERM",
    forceKillAfter: "3 seconds",
  })
}

const makeEndpoint = Effect.fn("cli.standalone.endpoint")(
  function* (options: Options) {
    const password = randomBytes(32).toString("base64url")
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    const proc = yield* spawner.spawn(command(password, options))
    const readyLine = yield* Deferred.make<string, Error>()
    // Keep draining stdout after readiness so later server writes cannot hit EPIPE.
    yield* proc.stdout.pipe(
      Stream.decodeText(),
      Stream.splitLines,
      Stream.runForEach((line) => Deferred.succeed(readyLine, line)),
      Effect.ensuring(Deferred.fail(readyLine, new Error("Standalone server exited before reporting readiness"))),
      Effect.forkScoped,
    )
    // A child that stalls without exiting would otherwise leave the caller waiting forever.
    const timeout = Duration.fromInputUnsafe(options.readyTimeout ?? "60 seconds")
    const output = yield* Deferred.await(readyLine).pipe(
      Effect.timeoutOrElse({
        duration: timeout,
        orElse: () =>
          Effect.fail(
            new Error(
              `Standalone server did not report readiness within ${Duration.format(timeout)}; ` +
                "set OPENCODE_PRINT_LOGS=1 to see its logs",
            ),
          ),
      }),
    )
    const ready = yield* Effect.tryPromise(() => decodeReady(output))
    // A stalled startup must still terminate at the readiness timeout.
    yield* Effect.addFinalizer(() =>
      Effect.gen(function* () {
        if (!(yield* proc.isRunning)) return
        // Release the stdin lease before the process finalizer can force-kill the server on Windows.
        yield* Stream.run(Stream.empty, proc.stdin)
        yield* proc.exitCode
      }).pipe(
        Effect.interruptible,
        Effect.timeout(ShutdownDeadline.DEADLINE),
        Effect.catch((error) =>
          Effect.logWarning("Standalone server did not finish cooperative shutdown; terminating it", { cause: error }),
        ),
      ),
    )
    return {
      url: ready.url,
      auth: { type: "basic" as const, username: "opencode", password },
      pid: proc.pid,
      exited: proc.exitCode,
    }
  },
  Effect.provide(LayerNode.compile(CrossSpawnSpawner.node)),
)

export function start(options: Options = {}) {
  return makeEndpoint(options)
}

export * as Standalone from "./standalone"
