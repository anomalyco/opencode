export * as ServerProcess from "./server-process"

import { NodeServices } from "@effect/platform-node"
import { Service } from "@opencode/client/effect/service"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { OPENCODE_ARTIFACT, OPENCODE_CHANNEL, OPENCODE_VERSION } from "./version"
import { AppProcess } from "@opencode/util/process"
import { randomBytes, randomUUID } from "node:crypto"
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
      const configuredPort = options.port ?? config.port
      // An explicitly configured port (flag or `service set port`) is used exactly as before. With
      // none configured, the managed service derives per-user candidates instead of one shared port.
      const automatic = options.mode === "service" && configuredPort === undefined
      const candidates = automatic ? ServiceConfig.portCandidates() : undefined
      const port = configuredPort ?? (options.mode === "service" ? ServiceConfig.defaultPort() : undefined)
      const incumbentAt = (candidate: number) =>
        registrationFile === undefined
          ? Effect.succeed(undefined)
          : Service.incumbent({ file: registrationFile, url: serviceURL(hostname, candidate) })
      if (!automatic && port !== undefined && (yield* incumbentAt(port)) !== undefined) return
      // Desktop can launch the service directly without injecting its saved environment.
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
      const launch = (candidate: number | undefined) =>
        start(
          {
            app: {
              name: process.env.OPENCODE_CLIENT ?? OPENCODE_ARTIFACT,
              version: OPENCODE_VERSION,
              channel: OPENCODE_CHANNEL,
            },
            hostname,
            port: candidate,
            cors: options.cors ?? config.cors,
            password,
            pty: { handoff },
            simulation: truthy(process.env.OPENCODE_SIMULATE),
            database: {
              path: databasePath(global.data),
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
                process.env.OPENCODE_FILEWATCHER_DISABLE ?? process.env.OPENCODE_DISABLE_FILEWATCHER,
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
                    return yield* ServiceRegistration.register({
                      address,
                      password,
                      id: instanceID,
                      file: registrationFile,
                      shutdown,
                    })
                  }),
              },
          transform,
          () => remote.urls,
        )
      // With no configured port, walk this user's deterministic candidates. A failed bind is the
      // authoritative signal that a candidate is taken (by another user or a foreign process), so
      // startup moves on to the next one and registers the port that actually bound. A same-user
      // incumbent recognized at any candidate ends startup quietly instead of duplicating it.
      const startAutomatic = Effect.gen(function* () {
        const ports = candidates ?? []
        let lastError: unknown
        for (const candidate of ports) {
          if ((yield* incumbentAt(candidate)) !== undefined) return undefined
          const attempted = yield* launch(candidate).pipe(
            Effect.catchIf(addressInUse, (error) =>
              Effect.sync(() => {
                lastError = error
              }).pipe(Effect.as(undefined)),
            ),
          )
          if (attempted !== undefined) return attempted
          const deadline = Date.now() + automaticIncumbentGrace
          while (Date.now() < deadline) {
            if ((yield* incumbentAt(candidate)) !== undefined) return undefined
            yield* Effect.sleep("100 millis")
          }
        }
        return yield* Effect.fail(
          new Error(
            `Managed service could not bind any automatic port (tried ${ports.join(", ")} on ${hostname}). ` +
              "Configure a fixed port with `opencode service set port <port>` and start the service again.",
            { cause: lastError },
          ),
        )
      })
      const server =
        candidates === undefined
          ? yield* launch(port).pipe(
              Effect.catch((error) => {
                if (registrationFile === undefined || port === undefined || !addressInUse(error))
                  return Effect.fail(error)
                const findIncumbent = incumbentAt(port)
                return Effect.gen(function* () {
                  const deadline = Date.now() + 15_000
                  while (Date.now() < deadline) {
                    const found = yield* findIncumbent.pipe(Effect.timeoutOption(deadline - Date.now()))
                    if (Option.isSome(found) && found.value !== undefined) return
                    yield* Effect.sleep("100 millis")
                    if (Date.now() >= deadline) break
                    // Failed binds close their scope; a successful bind may take longer than this window to boot.
                    const server = yield* launch(port).pipe(Effect.catchIf(addressInUse, () => Effect.void))
                    if (server !== undefined) return server
                  }
                  const owner = port === undefined ? undefined : yield* PortOwner.describe(port, hostname)
                  return yield* Effect.fail(
                    new Error(
                      `Managed service port ${port} on ${hostname} is already in use by ${owner ?? "another process"}. ` +
                        "Configure another port with `opencode service set port <port>` and start the service again.",
                      { cause: error },
                    ),
                  )
                })
              }),
            )
          : yield* startAutomatic
      if (server === undefined) return
      if (registrationFile !== undefined && config.remote !== undefined && NetAddress.isInetAddress(server.address)) {
        const bound = NetAddress.formatIp(server.address.address)
        // A wildcard bind also listens on loopback, which is all the tunnel needs to reach.
        const target =
          bound === "0.0.0.0" || bound === "::"
            ? `127.0.0.1:${server.address.port}`
            : NetAddress.formatInet(server.address)
        yield* Effect.forkScoped(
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

// How long a failed automatic bind waits for a same-user incumbent to appear in the registration
// file before trying the next candidate. Registration follows the bind immediately, so a short
// grace covers the simultaneous-launch race without delaying the common collision with another
// user's service; the registration watch remains the backstop against a transient duplicate.
const automaticIncumbentGrace = 1_000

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
