export * as ServerProcess from "./server-process"

import { NodeServices } from "@effect/platform-node"
import { Service } from "@opencode/client/effect/service"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { OPENCODE_ARTIFACT, OPENCODE_CHANNEL, OPENCODE_VERSION } from "./version"
import { AppProcess } from "@opencode/util/process"
import { randomBytes, randomUUID } from "node:crypto"
import { mkdir, open, readFile, rm, stat, utimes } from "node:fs/promises"
import path from "node:path"
import { Effect, Option, Redacted, Schema } from "effect"
import { PersistentPty } from "@opencode/schema/persistent-pty"
import { HttpServer } from "effect/http"
import { NetAddress } from "effect/net"
import { Env } from "./env"
import { PortOwner } from "./services/port-owner"
import { ServiceConfig } from "./services/service-config"
import { RetainedImage } from "./services/retained-image"
import { ServiceRegistration } from "./services/service-registration"
import { RemoteTunnel } from "./services/remote-tunnel"
import { WebUi } from "./services/web-ui"
import { databasePath } from "./database-path"

export type Mode = "default" | "service" | "stdio"

export type Options = {
  readonly mode: Mode
  readonly hostname?: string
  readonly port?: number
  readonly cors?: readonly string[]
}

// The process effect lives until server shutdown; tracing it would parent every request to one process-lifetime trace.
export const run = Effect.fnUntraced(function* (options: Options) {
  return yield* processEffect(options).pipe(
    Effect.provide(
      LayerNode.compile(LayerNode.group([Global.node, AppProcess.node]), {
        replacements: [
          Global.node.replace(
            Global.layerWith(process.env.OPENCODE_CONFIG_DIR ? { config: process.env.OPENCODE_CONFIG_DIR } : {}),
          ),
        ],
      }),
    ),
    Effect.provide(NodeServices.layer),
  )
})

const processEffect = Effect.fnUntraced(function* (options: Options) {
  const inherited = process.env.OPENCODE_PTY_HANDOFF
  delete process.env.OPENCODE_PTY_HANDOFF
  const handoff =
    inherited === undefined
      ? undefined
      : yield* Schema.decodeUnknownEffect(Schema.fromJsonString(PersistentPty.Handoff))(inherited).pipe(
          Effect.catch(() =>
            Effect.logWarning("Ignoring invalid PTY restart handoff; persistent terminals will start fresh").pipe(
              Effect.as(undefined),
            ),
          ),
        )
  const global = yield* Global.Service
  // A sandbox may deny $HOME; the service then keeps the cwd it was launched from.
  if (options.mode === "service")
    yield* Effect.try(() => process.chdir(global.home)).pipe(
      Effect.catch((cause) => Effect.logWarning("failed to change service directory to home", { cause })),
    )
  return yield* Effect.scoped(
    Effect.gen(function* () {
      const foreground = options.mode === "default"
      const registrationFile = options.mode === "service" ? yield* ServiceConfig.registrationFile() : undefined
      const config = options.mode === "service" ? yield* ServiceConfig.read() : {}
      const hostname = options.hostname ?? config.hostname ?? "127.0.0.1"
      const port = options.port ?? config.port ?? (options.mode === "service" ? ServiceConfig.defaultPort() : undefined)
      // Windows refuses ports inside Hyper-V/WinNAT ranges with WSAEACCES, while Bun.serve reports EADDRINUSE.
      // Probe the underlying Winsock error so a kernel-refused port moves without guessing from netsh.
      const refused = port === undefined ? false : yield* PortOwner.kernelRefused(port, hostname)
      const candidates = PortOwner.fallbackPort(port, refused, registrationFile !== undefined)
      const bindPort = candidates[0] ?? port
      if (bindPort !== port)
        yield* Effect.logWarning(
          `Managed service port ${port} on ${hostname} is refused by Windows (EACCES); using port ${bindPort} instead`,
        )
      // Incumbent detection is about the registered service, not the candidate port: an OS-assigned
      // port has no URL of its own, so probe the address from the registration file instead.
      const incumbent = (selected: number | undefined) =>
        registrationFile === undefined || selected === undefined
          ? undefined
          : (selected === 0
              ? Service.read(registrationFile).pipe(
                  Effect.flatMap((info) =>
                    info === undefined
                      ? Effect.succeed(undefined)
                      : Service.incumbent({ file: registrationFile, url: info.url }),
                  ),
                )
              : Service.incumbent({ file: registrationFile, url: serviceURL(hostname, selected) })
            ).pipe(Effect.map((found) => found !== undefined))
      const findIncumbent = incumbent(bindPort)
      if (findIncumbent !== undefined && (yield* findIncumbent)) return
      // Older Desktop builds launch the service without its saved environment. This covers variables read at runtime;
      // startup-only ones such as NODE_EXTRA_CA_CERTS must already be in the spawn environment.
      Object.assign(process.env, ServiceConfig.processEnv(config.env))
      // Keep a package-manager or curl install replaceable while the service runs; Desktop updates its own copy.
      if (options.mode === "service" && process.platform === "win32" && RetainedImage.installed(global.home))
        yield* RetainedImage.retain(global.cache, "service")
      const { start } = yield* Effect.promise(() => import("@opencode/server/process"))
      const environmentPassword = yield* Env.password
      // Keep the lease credential out of the environment inherited by tools.
      if (options.mode === "stdio") {
        delete process.env.OPENCODE_PASSWORD
        delete process.env.OPENCODE_SERVER_PASSWORD
      }
      const password =
        options.mode === "service"
          ? config.password || randomBytes(32).toString("base64url")
          : environmentPassword
            ? Redacted.value(environmentPassword)
            : randomBytes(32).toString("base64url")
      if (!password) return yield* Effect.fail(new Error("Missing server password"))
      const instanceID = randomUUID()
      const transform = yield* WebUi.handler()
      const remote = { urls: [] as ReadonlyArray<string> }
      const dbPath = databasePath(global.data)
      const launch = (selected = bindPort) => Effect.gen(function* () {
        // Ephemeral `--stdio` servers (ACP and `--standalone`) and a second local server sharing the same DB
        // must not bind P2P and evict the primary server's relay login.
        let p2p = options.mode !== "stdio"
        let p2pLease: { readonly release: () => Promise<void> } | undefined
        if (p2p && dbPath !== ":memory:") {
          const lease = yield* Effect.tryPromise(() => tryAcquireP2pLock(dbPath)).pipe(
            Effect.catch((cause) =>
              Effect.logWarning("failed to acquire P2P owner lock; skipping P2P bind", { cause }).pipe(
                Effect.as(undefined),
              ),
            ),
          )
          if (lease === undefined) {
            p2p = false
            yield* Effect.logInfo("another local server already owns P2P for this database; skipping P2P bind")
          } else {
            p2pLease = lease
          }
        }
        const heldLease = p2pLease
        const releaseLease = heldLease
          ? Effect.promise(() => heldLease.release()).pipe(Effect.ignore)
          : Effect.void
        const started = yield* start(
          {
            app: {
              name: process.env.OPENCODE_CLIENT ?? OPENCODE_ARTIFACT,
              version: OPENCODE_VERSION,
              channel: OPENCODE_CHANNEL,
            },
            hostname,
            port: selected,
            cors: options.cors ?? config.cors,
            password,
            p2p,
            pty: { handoff },
            simulation: truthy(process.env.OPENCODE_SIMULATE),
            database: {
              path: dbPath,
            },
          models: {
            url: process.env.OPENCODE_MODELS_URL,
            file: process.env.OPENCODE_MODELS_PATH,
            fetch: !truthy(process.env.OPENCODE_DISABLE_MODELS_FETCH),
          },
          config: {
            directory: process.env.OPENCODE_CONFIG_DIR,
            project: !truthy(
              process.env.OPENCODE_CONFIG_PROJECT_DISABLE ?? process.env.OPENCODE_DISABLE_PROJECT_CONFIG,
            ),
            // Config reads .claude only for skills; CLAUDE.md is gated under instructions.
            claude: !(
              truthy(process.env.OPENCODE_DISABLE_CLAUDE_CODE) ||
              truthy(process.env.OPENCODE_DISABLE_CLAUDE_CODE_SKILLS)
            ),
            file: process.env.OPENCODE_CONFIG,
            content: process.env.OPENCODE_CONFIG_CONTENT,
          },
          instructions: {
            claude: !(
              truthy(process.env.OPENCODE_DISABLE_CLAUDE_CODE) ||
              truthy(process.env.OPENCODE_DISABLE_CLAUDE_CODE_PROMPT)
            ),
          },
          windows: {
            gitbash: process.env.OPENCODE_GIT_BASH_PATH,
          },
          fs: {
            filewatcher: !truthy(
              process.env.OPENCODE_FILEWATCHER_DISABLE ??
                process.env.OPENCODE_DISABLE_FILEWATCHER ??
                process.env.OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER,
            ),
            fff:
              process.env.OPENCODE_DISABLE_FFF === undefined
                ? process.platform !== "win32"
                : !truthy(process.env.OPENCODE_DISABLE_FFF),
          },
        },
        registrationFile === undefined
          ? undefined
          : {
              onListen: (address, shutdown) =>
                Effect.gen(function* () {
                  if (!config.password) yield* ServiceConfig.password(password)
                  const registrationInterval = process.env.OPENCODE_TEST_HOME
                    ? Number(process.env.OPENCODE_SERVICE_REGISTRATION_INTERVAL_MS)
                    : Number.NaN
                  return yield* ServiceRegistration.register({
                    address,
                    password,
                    id: instanceID,
                    file: registrationFile,
                    shutdown,
                    checkInterval:
                      Number.isFinite(registrationInterval) && registrationInterval > 0
                        ? registrationInterval
                        : undefined,
                  })
                }),
            },
          transform,
          () => remote.urls,
        ).pipe(Effect.onError(() => releaseLease))
        if (p2pLease) yield* Effect.addFinalizer(() => releaseLease)
        return started
      })
      const server = yield* launch().pipe(
        Effect.catch((error) => {
          if (!addressInUse(error)) return Effect.fail(error)
          const next = candidates.find((candidate) => candidate !== bindPort)
          if (next !== undefined) {
            const nextIncumbent = incumbent(next)
            return (nextIncumbent === undefined ? Effect.succeed(false) : nextIncumbent).pipe(
              Effect.flatMap((exists) =>
                exists
                  ? Effect.succeed(undefined)
                  : Effect.logWarning(
                      `Managed service port ${bindPort} on ${hostname} is in use; trying ${next === 0 ? "an OS-assigned port" : `port ${next}`}`,
                    ).pipe(Effect.andThen(launch(next))),
              ),
            )
          }
          if (findIncumbent === undefined || bindPort === 0) return Effect.fail(error)
          return Effect.gen(function* () {
            const bindTimeout = process.env.OPENCODE_TEST_HOME
              ? Number(process.env.OPENCODE_SERVICE_BIND_TIMEOUT_MS)
              : Number.NaN
            const deadline = Date.now() + (Number.isFinite(bindTimeout) && bindTimeout > 0 ? bindTimeout : 15_000)
            while (Date.now() < deadline) {
              const found = yield* findIncumbent.pipe(Effect.timeoutOption(deadline - Date.now()))
              if (Option.isSome(found) && found.value) return
              yield* Effect.sleep("100 millis")
              if (Date.now() >= deadline) break
              // Failed binds close their scope; a successful bind may take longer than this window to boot.
              const server = yield* launch().pipe(Effect.catchIf(addressInUse, () => Effect.void))
              if (server !== undefined) return server
            }
            const owner = port === undefined ? undefined : yield* PortOwner.describe(port, hostname)
            const range =
              port === undefined || owner !== undefined ? undefined : yield* PortOwner.reserved(port, hostname)
            return yield* Effect.fail(
              new Error(
                range === undefined
                  ? `Managed service port ${port} on ${hostname} is already in use by ${owner ?? "another process"}. ` +
                    PortOwner.remedy(owner)
                  : `Managed service port ${port} on ${hostname} is in a range Windows reserves (${range}). ` +
                    "Configure another port with `opencode service set port <port>` and start the service again.",
                { cause: error },
              ),
            )
          })
        }),
      )
      if (server === undefined) return
      if (registrationFile !== undefined && config.remote !== undefined && NetAddress.isInetAddress(server.address)) {
        const bound = NetAddress.formatIp(server.address.address)
        // A wildcard bind also listens on loopback, which is all the tunnel needs to reach.
        const target =
          bound === "0.0.0.0" || bound === "::"
            ? `127.0.0.1:${server.address.port}`
            : NetAddress.formatInet(server.address)
        const denied = yield* server.remoteAccessDenied
        yield* denied !== undefined
          ? Effect.logError(`${denied}; not starting the remote access tunnel`)
          : Effect.forkScoped(
              RemoteTunnel.run({
                route: config.remote.route,
                target,
                onURL: (url) => {
                  remote.urls = url === undefined ? [] : [url]
                },
              }),
            )
      }
      const url = HttpServer.formatAddress(server.address)
      console.log(options.mode === "stdio" ? JSON.stringify({ url }) : `server listening on ${url}`)
      if (foreground && !environmentPassword) console.log(`server password ${password}`)
      return yield* options.mode === "service"
        ? server.shutdown
        : options.mode === "stdio"
          ? waitForStdinClose()
          : Effect.never
    }).pipe(Effect.annotateLogs({ role: "server" })),
  )
})

function isPidAlive(pid: number): boolean {
  if (!Number.isSafeInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return typeof error === "object" && error !== null && "code" in error && error.code === "EPERM"
  }
}

const P2P_LOCK_STALE_MS = 30_000
const P2P_LOCK_HEARTBEAT_MS = 10_000
const decodeP2pLock = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ pid: Schema.Int, token: Schema.String })),
)

async function tryAcquireP2pLock(
  dbPath: string,
): Promise<{ readonly release: () => Promise<void> } | undefined> {
  // Keep the lock next to the database so separate state dirs sharing one DB still coordinate,
  // and stopping the managed service leaves `global.state` empty.
  await mkdir(path.dirname(dbPath), { recursive: true })
  const lockPath = `${dbPath}.p2p.lock`
  const token = randomUUID()
  const payload = JSON.stringify({ pid: process.pid, token })

  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const handle = await open(lockPath, "wx", 0o600)
      try {
        await handle.writeFile(payload, "utf8")
      } finally {
        await handle.close()
      }
      const heartbeat = setInterval(() => {
        const now = new Date()
        void utimes(lockPath, now, now).catch(() => undefined)
      }, P2P_LOCK_HEARTBEAT_MS)
      heartbeat.unref()
      return {
        release: async () => {
          clearInterval(heartbeat)
          const current = await readFile(lockPath, "utf8").catch(() => undefined)
          if (current === payload) await rm(lockPath, { force: true }).catch(() => undefined)
        },
      }
    } catch (error) {
      if (typeof error !== "object" || error === null || !("code" in error) || error.code !== "EEXIST") {
        throw error
      }
      const [existing, info] = await Promise.all([
        readFile(lockPath, "utf8").catch(() => undefined),
        stat(lockPath).catch(() => undefined),
      ])
      if (existing === undefined) continue
      const parsed = decodeP2pLock(existing)
      // Ignore our own PID (e.g. a container restarting as PID 1) and reclaim locks whose heartbeat went stale
      // after a crash or reboot recycled the PID to an unrelated process.
      const fresh = info !== undefined && Date.now() - info.mtimeMs <= P2P_LOCK_STALE_MS
      if (Option.isSome(parsed) && parsed.value.pid !== process.pid && isPidAlive(parsed.value.pid) && fresh) {
        return undefined
      }
      await rm(lockPath, { force: true }).catch(() => undefined)
    }
  }
  return undefined
}

function serviceURL(hostname: string, port: number) {
  return `http://${hostname.includes(":") ? `[${hostname}]` : hostname}:${port}`
}

function truthy(value?: string) {
  return value === "1" || value?.toLowerCase() === "true"
}

function addressInUse(error: unknown): boolean {
  if (typeof error !== "object" || error === null) return false
  if ("code" in error && error.code === "EADDRINUSE") return true
  return "cause" in error && addressInUse(error.cause)
}

function waitForStdinClose() {
  return Effect.callback<void>((resume) => {
    const close = () => resume(Effect.void)
    process.stdin.once("end", close)
    process.stdin.once("close", close)
    process.stdin.resume()
    if (process.stdin.readableEnded || process.stdin.destroyed) close()
    return Effect.sync(() => {
      process.stdin.off("end", close)
      process.stdin.off("close", close)
      process.stdin.pause()
    })
  })
}
