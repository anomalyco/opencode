import { NodeFileSystem } from "@effect/platform-node"
import { validateRoutes } from "@opentunnel/client/effect"
import { Service, type Info } from "@opencode/client/effect/service"
import { Global } from "@opencode/util/global"
import { OPENCODE_VERSION } from "../src/version"
import { expect, test } from "bun:test"
import { Clock, Deferred, Duration, Effect, FileSystem, Queue, Schedule, Schema } from "effect"
import { NetAddress } from "effect/net"
import { TestClock } from "effect/testing"
import fs from "node:fs/promises"
import net from "node:net"
import os from "node:os"
import path from "node:path"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppProcess } from "@opencode/util/process"
import { PortOwner } from "../src/services/port-owner"
import { ServiceConfig } from "../src/services/service-config"
import { ServiceRegistration } from "../src/services/service-registration"
import { isolatedEnv, transpilerCache } from "./fixture/environment"
import { tmpdir } from "./fixture/tmpdir"
import { testEffect } from "../../core/test/lib/effect"

const it = testEffect(NodeFileSystem.layer)

test("managed service ports are stable per installation channel", () => {
  expect(ServiceConfig.defaultPort("latest", "linux")).toBe(0xc0de)
  expect(ServiceConfig.defaultPort("dev", "linux")).toBe(0xc0de)
  expect(ServiceConfig.defaultPort("beta", "linux")).toBe(0xc0de)
  expect(ServiceConfig.defaultPort("next", "linux")).toBe(0xc0de)
  expect(ServiceConfig.defaultPort("local", "linux")).toBe(0xc0df)
  expect(ServiceConfig.defaultPort("latest", "darwin")).toBe(0xc0de)
  expect(ServiceConfig.defaultPort("preview-a", "linux")).toBe(ServiceConfig.defaultPort("preview-a", "linux"))
  expect(ServiceConfig.defaultPort("preview-a", "linux")).not.toBe(ServiceConfig.defaultPort("preview-b", "linux"))
})

test("managed service ports on Windows stay below the ranges Windows and WSL reserve", () => {
  expect(ServiceConfig.defaultPort("latest", "win32")).toBe(0x70de)
  expect(ServiceConfig.defaultPort("dev", "win32")).toBe(0x70de)
  expect(ServiceConfig.defaultPort("local", "win32")).toBe(0x70df)
  const ports = Array.from({ length: 200 }, (_, index) => ({
    windows: ServiceConfig.defaultPort(`preview-${index}`, "win32"),
    linux: ServiceConfig.defaultPort(`preview-${index}`, "linux"),
  }))
  expect(ports.some((port) => port.linux >= 0x8000)).toBe(true)
  expect(ports.every((port) => port.windows >= 10_000 && port.windows < 0x8000)).toBe(true)
  expect(ports.filter((port) => port.linux < 0x8000 && port.windows !== port.linux)).toEqual([])
})

test("service disabled accepts only booleans without changing configuration on invalid input", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-disabled-config-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  const run = <A, E>(effect: Effect.Effect<A, E, Global.Service | FileSystem.FileSystem>) =>
    Effect.runPromise(effect.pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)))
  try {
    expect(await run(ServiceConfig.get("disabled"))).toBe("false")
    await expect(run(ServiceConfig.set("disabled", "yes"))).rejects.toThrow("Disabled must be true or false")
    expect(await run(ServiceConfig.read())).toEqual({})
    await run(ServiceConfig.set("disabled", "true"))
    expect(await run(ServiceConfig.read())).toEqual({ disabled: true })
    await run(ServiceConfig.unset("disabled"))
    expect(await run(ServiceConfig.read())).toEqual({})
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test.concurrent.each([
  [
    ["service", "set", "password", "not-in-log"],
    ["service", "set", "password", "<redacted>"],
  ],
  [
    ["service", "set", "env", "PROVIDER_KEY", "not-in-log"],
    ["service", "set", "env", "PROVIDER_KEY", "<redacted>"],
  ],
  // The command fails to parse, but its arguments are logged first.
  [
    ["--server", "http://127.0.0.1:9", "service", "set", "password", "not-in-log"],
    ["--server", "http://127.0.0.1:9", "service", "set", "password", "<redacted>"],
  ],
])("service set keeps the value out of the CLI log: %j", async (args, logged) => {
  await using root = await tmpdir()
  const child = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), ...args], {
    env: isolatedEnv(root.path),
    stdout: "ignore",
    stderr: "ignore",
  })
  await child.exited
  const directory = path.join(root.path, "data", "opencode", "log")
  const log = (
    await Promise.all((await fs.readdir(directory)).map((file) => Bun.file(path.join(directory, file)).text()))
  ).join("")
  expect(log).toContain(`args=${JSON.stringify(JSON.stringify(logged))}`)
  expect(log).not.toContain("not-in-log")
})

// Enabling remote creates a real tunnel, so only the paths that stay local are covered here.
test("service remote accepts only booleans and persists across set and unset", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-remote-config-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  const run = <A, E>(effect: Effect.Effect<A, E, Global.Service | FileSystem.FileSystem>) =>
    Effect.runPromise(effect.pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)))
  try {
    expect(await run(ServiceConfig.get("remote"))).toBe("false")
    await expect(run(ServiceConfig.set("remote", "on"))).rejects.toThrow("Remote must be true or false")
    expect(await run(ServiceConfig.read())).toEqual({})
    await run(ServiceConfig.set("remote", "false"))
    expect(await run(ServiceConfig.read())).toEqual({})
    expect(await run(ServiceConfig.get("remote"))).toBe("false")
    await run(ServiceConfig.unset("remote"))
    expect(await run(ServiceConfig.read())).toEqual({})
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("remote access route is random, stable once created, hidden, and forgotten when remote is turned off", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-remote-route-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  const run = <A, E>(effect: Effect.Effect<A, E, Global.Service | FileSystem.FileSystem>) =>
    Effect.runPromise(effect.pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)))
  try {
    const route = await run(ServiceConfig.remote())
    // The SDK rejects invalid route names, which would keep the service from ever attaching.
    expect(() => validateRoutes({ [route]: "127.0.0.1:4096" })).not.toThrow()
    expect(route).toMatch(/^[0-9a-f]{16}$/)
    expect(await run(ServiceConfig.read())).toEqual({ remote: { route } })
    expect(await run(ServiceConfig.remote())).toBe(route)
    expect(await run(ServiceConfig.get("remote"))).toBe("true")
    expect(await run(ServiceConfig.get())).not.toContain(route)

    await run(ServiceConfig.set("remote", "false"))
    expect(await run(ServiceConfig.read())).toEqual({ remoteAccepted: true })
    expect(await run(ServiceConfig.get("remote"))).toBe("false")
    expect(await run(ServiceConfig.remote())).not.toBe(route)

    await run(ServiceConfig.unset("remote"))
    expect(await run(ServiceConfig.read())).toEqual({ remoteAccepted: true })
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("reading a config with remote access stored as a boolean repairs it in place and keeps other settings", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-remote-legacy-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  const run = <A, E>(effect: Effect.Effect<A, E, Global.Service | FileSystem.FileSystem>) =>
    Effect.runPromise(effect.pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)))
  const file = path.join(root, "config", ServiceConfig.filename())
  try {
    await fs.mkdir(path.dirname(file), { recursive: true })

    await Bun.write(file, JSON.stringify({ remote: true, password: "kept", env: { A: "1" } }))
    const enabled = await run(ServiceConfig.read())
    const route = enabled.remote?.route ?? ""
    expect(route).toMatch(/^[0-9a-f]{16}$/)
    expect(enabled).toEqual({ remote: { route }, password: "kept", env: { A: "1" } })
    expect(await Bun.file(file).json()).toEqual(enabled)
    expect(await run(ServiceConfig.read())).toEqual(enabled)

    await Bun.write(file, JSON.stringify({ remote: false, password: "kept" }))
    expect(await run(ServiceConfig.read())).toEqual({ password: "kept" })
    expect(await Bun.file(file).json()).toEqual({ password: "kept" })

    const current = JSON.stringify({ remote: { route: "0123456789abcdef" }, password: "kept" })
    await Bun.write(file, current)
    expect(await run(ServiceConfig.read())).toEqual({ remote: { route: "0123456789abcdef" }, password: "kept" })
    expect(await Bun.file(file).text()).toBe(current)
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("local channel stores service config with the local service filename", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-"))
  try {
    await Effect.runPromise(
      ServiceConfig.set("hostname", "127.0.0.2").pipe(
        Effect.provide(Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })),
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(await Bun.file(path.join(root, "config", "service-local.json")).json()).toEqual({
      hostname: "127.0.0.2",
    })
    expect(await Bun.file(path.join(root, "config", "service.json")).exists()).toBe(false)
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("service config manages environment variables", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-env-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  try {
    await Effect.runPromise(
      ServiceConfig.set("env", "OPENCODE_SERVICE_ENV_TEST", "configured").pipe(
        Effect.provide(layer),
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(
      await Effect.runPromise(
        ServiceConfig.get("env", "OPENCODE_SERVICE_ENV_TEST").pipe(
          Effect.provide(layer),
          Effect.provide(NodeFileSystem.layer),
        ),
      ),
    ).toBe("configured")
    expect(
      (
        await Effect.runPromise(
          ServiceConfig.options().pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)),
        )
      ).env,
    ).toEqual({ OPENCODE_SERVICE_ENV_TEST: "configured" })

    await Effect.runPromise(
      ServiceConfig.unset("env", "OPENCODE_SERVICE_ENV_TEST").pipe(
        Effect.provide(layer),
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(await Bun.file(path.join(root, "config", "service-local.json")).json()).toEqual({})
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("saved service environment cannot move the registration's state directory", async () => {
  expect(ServiceConfig.processEnv(undefined)).toBeUndefined()
  expect(ServiceConfig.processEnv({ XDG_STATE_HOME: "/custom/state", XDG_DATA_HOME: "/custom/data", A: "1" })).toEqual({
    XDG_DATA_HOME: "/custom/data",
    A: "1",
  })

  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-env-state-"))
  const layer = Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })
  try {
    await fs.mkdir(path.join(root, "config"), { recursive: true })
    await Bun.write(
      path.join(root, "config", ServiceConfig.filename()),
      JSON.stringify({ env: { XDG_STATE_HOME: path.join(root, "elsewhere"), A: "1" } }),
    )
    const options = await Effect.runPromise(
      ServiceConfig.options().pipe(Effect.provide(layer), Effect.provide(NodeFileSystem.layer)),
    )
    expect(options.env).toEqual({ A: "1" })
    expect(options.file).toBe(path.join(root, "state", ServiceConfig.filename()))
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test.skipIf(process.platform !== "win32" && !Bun.which("lsof"))("port owner names the listening process", async () => {
  using listener = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() })
  using wildcard = Bun.serve({ hostname: "0.0.0.0", port: 0, fetch: () => new Response() })
  // `netstat` and `tasklist` can exceed the 1 s default on loaded Windows CI runners.
  const describe = (port: number | undefined, hostname?: string) =>
    Effect.runPromise(
      PortOwner.describe(port ?? 0, hostname, process.platform === "win32" ? "10 seconds" : undefined).pipe(
        Effect.provide(LayerNode.compile(AppProcess.node)),
      ),
    )
  expect(await describe(listener.port)).toStartWith(`PID ${process.pid} (`)
  expect(await describe(listener.port, "127.0.0.1")).toStartWith(`PID ${process.pid} (`)
  expect(await describe(listener.port, "localhost")).toStartWith(`PID ${process.pid} (`)
  expect(await describe(listener.port, "127.0.0.2")).toBeUndefined()
  expect(await describe(wildcard.port, "127.0.0.2")).toStartWith(`PID ${process.pid} (`)
})

test.skipIf(process.platform === "win32")("port owner gives up on a lookup that ignores SIGTERM", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-port-owner-stuck-"))
  const PATH = process.env.PATH
  try {
    // The lookup would outlast the test, so only giving up at the 200ms budget lets the test finish.
    await Bun.write(path.join(root, "lsof"), "#!/bin/sh\ntrap '' TERM\nsleep 600\n")
    await fs.chmod(path.join(root, "lsof"), 0o755)
    process.env.PATH = `${root}${path.delimiter}${PATH}`
    const owner = await Effect.runPromise(
      PortOwner.describe(1, undefined, "200 millis").pipe(Effect.provide(LayerNode.compile(AppProcess.node))),
    )
    expect(owner).toBeUndefined()
  } finally {
    process.env.PATH = PATH
    await fs.rm(root, { recursive: true, force: true })
  }
})

// Windows refuses a bind inside one of its excluded port ranges with EACCES. It often excludes these HTTP.sys ports.
const reservedPort =
  process.platform === "win32"
    ? (
        await Promise.all(
          [5357, 5985, 47001].map(
            (port) =>
              new Promise<number | undefined>((resolve) => {
                const server = net.createServer()
                server.once("error", (error: NodeJS.ErrnoException) =>
                  resolve(error.code === "EACCES" ? port : undefined),
                )
                server.listen(port, "127.0.0.1", () => server.close(() => resolve(undefined)))
              }),
          ),
        )
      ).find((port) => port !== undefined)
    : undefined

test.skipIf(reservedPort === undefined)("port owner names the range Windows reserves a port in", async () => {
  const port = reservedPort ?? 0
  const run = <A>(effect: Effect.Effect<A, never, AppProcess.Service>) =>
    Effect.runPromise(effect.pipe(Effect.provide(LayerNode.compile(AppProcess.node))))
  // `netsh` can exceed the 1 s default on loaded Windows CI runners.
  const range = await run(PortOwner.reserved(port, "127.0.0.1", "10 seconds"))
  expect(range).toBeDefined()
  const [start, end = start] = (range ?? "").split("-").map(Number)
  expect(start).toBeLessThanOrEqual(port)
  expect(end).toBeGreaterThanOrEqual(port)
  using listener = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() })
  expect(await run(PortOwner.reserved(listener.port ?? 0, "127.0.0.1", "10 seconds"))).toBeUndefined()
})

test("reserved port selection falls back below the Windows reserved pool only for managed services", () => {
  const netsh = "Start Port    End Port\n-----------   --------\n     54990       55089\n     50000       50059     *\n"
  expect(PortOwner.reservedRange(netsh, 55000)).toBe("54990-55089")
  expect(PortOwner.reservedRange(netsh, 50001)).toBe("50000-50059")
  expect(PortOwner.reservedRange(netsh, 4096)).toBeUndefined()
  expect(PortOwner.fallbackPort(55000, true, true)).toEqual([0x76d8, 0])
  expect(PortOwner.fallbackPort(55000, true, false)).toEqual([])
  expect(PortOwner.fallbackPort(55000, false, true)).toEqual([])
  expect(PortOwner.fallbackPort(undefined, true, true)).toEqual([])
  expect(PortOwner.fallbackPort(0x70de, true, true)).toEqual([0])
})

test("kernel probe is Windows-only and never throws", async () => {
  expect(await Effect.runPromise(PortOwner.kernelRefused(80, "127.0.0.1", "linux"))).toBe(false)
  expect(await Effect.runPromise(PortOwner.kernelRefused(80, "127.0.0.1", "darwin"))).toBe(false)
})

test.skipIf(reservedPort === undefined)("kernel probe detects Windows-refused ports without a listener", async () => {
  expect(await Effect.runPromise(PortOwner.kernelRefused(reservedPort ?? 0, "127.0.0.1"))).toBe(true)
  expect(await Effect.runPromise(PortOwner.kernelRefused(await availablePort(), "127.0.0.1"))).toBe(false)
})

test.skipIf(reservedPort === undefined)(
  "managed service moves to an unreserved port when the configured port is Windows-reserved",
  async () => {
    const port = reservedPort ?? 0
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-reserved-"))
    await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
    const config = path.join(root, "config", "opencode", "service-local.json")
    await fs.writeFile(config, JSON.stringify({ port }))
    const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
      env: serviceEnv(root),
      stderr: "pipe",
      stdout: "ignore",
    })
    try {
      const info = await Promise.race([
        waitForInfo(path.join(root, "state", "opencode", "service-local.json")),
        owner.exited.then(() => Promise.reject(new Error("service exited before registering"))),
      ])
      const bound = Number(new URL(info.url).port)
      expect(bound).not.toBe(port)
      expect(bound).toBeGreaterThanOrEqual(0x7000)
      expect(bound).toBeLessThan(0x8000)
      await waitForReady(info)
      expect(JSON.parse(await fs.readFile(config, "utf8")).port).toBe(port)
    } finally {
      owner.kill("SIGTERM")
      await owner.exited
      await fs.rm(root, { recursive: true, force: true })
    }
  },
  30_000,
)

test.skipIf(reservedPort === undefined)(
  "managed service falls through to an OS-assigned port when the fallback candidate is held",
  async () => {
    const port = reservedPort ?? 0
    const candidate = 0x7000 | (port & 0xfff)
    using blocker = Bun.serve({ hostname: "127.0.0.1", port: candidate, fetch: () => new Response() })
    expect(blocker.port).toBe(candidate)
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-reserved-"))
    await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
    const config = path.join(root, "config", "opencode", "service-local.json")
    await fs.writeFile(config, JSON.stringify({ port }))
    const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
      env: serviceEnv(root),
      stderr: "pipe",
      stdout: "ignore",
    })
    try {
      const info = await Promise.race([
        waitForInfo(path.join(root, "state", "opencode", "service-local.json")),
        owner.exited.then(() => Promise.reject(new Error("service exited before registering"))),
      ])
      const bound = Number(new URL(info.url).port)
      expect(bound).not.toBe(port)
      expect(bound).not.toBe(candidate)
      await waitForReady(info)
      expect(JSON.parse(await fs.readFile(config, "utf8")).port).toBe(port)
    } finally {
      owner.kill("SIGTERM")
      await owner.exited
      await fs.rm(root, { recursive: true, force: true })
    }
  },
  30_000,
)

test.skipIf(process.platform !== "win32")("port owner remedy names the OpenCode process to end on Windows", () => {
  expect(PortOwner.remedy("PID 20788 (opencode-cli.exe)")).toContain("taskkill /PID 20788 /F")
  expect(PortOwner.remedy("PID 20788 (opencode-cli.exe)")).toStartWith("It is likely an OpenCode process")
  expect(PortOwner.remedy("PID 20788 (bun.exe)")).toStartWith("If it is an OpenCode process")
  expect(PortOwner.remedy("PID 20788 (bun.exe)")).toContain("taskkill /PID 20788 /F")
  expect(PortOwner.remedy("PID 20788")).toStartWith("If it is an OpenCode process")
  expect(PortOwner.remedy("PID 20788")).toContain("taskkill /PID 20788 /F")
  expect(PortOwner.remedy(undefined)).toContain("opencode-cli.exe or bun.exe in Task Manager")
  expect(PortOwner.remedy("PID 4 (System)")).toBe(
    "Configure another port with `opencode service set port <port>` and start the service again.",
  )
  for (const owner of [undefined, "PID 20788", "PID 20788 (opencode-cli.exe)", "PID 20788 (bun.exe)"])
    expect(PortOwner.remedy(owner)).toContain("opencode service set port <port>")
})

test("port owner is unknown for a free port", async () => {
  const free = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() })
  const port = free.port ?? 0
  free.stop(true)
  expect(
    await Effect.runPromise(PortOwner.describe(port).pipe(Effect.provide(LayerNode.compile(AppProcess.node)))),
  ).toBeUndefined()
})

test("service filenames share release channels and identify preview channels", () => {
  expect(ServiceConfig.filename("latest")).toBe("service.json")
  expect(ServiceConfig.filename("dev")).toBe("service.json")
  expect(ServiceConfig.filename("beta")).toBe("service.json")
  expect(ServiceConfig.filename("next")).toBe("service.json")
  expect(ServiceConfig.filename("local")).toBe("service-local.json")
  expect(ServiceConfig.filename("preview-a")).toBe("service-preview-a.json")
  expect(ServiceConfig.filename("preview/a")).toBe("service-preview-a.json")
  expect(ServiceConfig.versionBelongsToChannel("0.0.0-preview-a-1234", "preview-a")).toBe(true)
  expect(ServiceConfig.versionBelongsToChannel("0.0.0-preview-a-1234.2", "preview-a")).toBe(true)
  expect(ServiceConfig.versionBelongsToChannel("0.0.0-preview-a-other-1234", "preview-a")).toBe(false)
  expect(ServiceConfig.versionBelongsToChannel("1.2.3", "preview-a")).toBe(false)
})

test("service config migrates from the hashed channel filename", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-config-migration-"))
  const legacy = path.join(root, ServiceConfig.legacyFilename("preview-a")!)
  const target = path.join(root, ServiceConfig.filename("preview-a"))
  try {
    await fs.writeFile(legacy, JSON.stringify({ hostname: "127.0.0.2", port: 4098 }))
    await Effect.runPromise(ServiceConfig.migrateConfig(legacy, target).pipe(Effect.provide(NodeFileSystem.layer)))
    expect(await Bun.file(target).json()).toEqual({ hostname: "127.0.0.2", port: 4098 })

    await fs.writeFile(target, JSON.stringify({ port: 4099 }))
    await Effect.runPromise(ServiceConfig.migrateConfig(legacy, target).pipe(Effect.provide(NodeFileSystem.layer)))
    expect(await Bun.file(target).json()).toEqual({ port: 4099 })
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test("preview registration migration never moves stable discovery", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-migration-"))
  const legacy = path.join(root, "service.json")
  const target = path.join(root, ServiceConfig.filename("preview-a"))
  try {
    await fs.writeFile(
      legacy,
      JSON.stringify({ id: "old-preview", version: "0.0.0-preview-a-1234", url: "http://localhost:4096", pid: 1 }),
    )
    await Effect.runPromise(
      ServiceConfig.migrateRegistration(legacy, target, "preview-a", "0.0.0-preview-a-5678").pipe(
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(await Bun.file(legacy).exists()).toBe(true)
    expect(await Bun.file(target).json()).toMatchObject({ id: "old-preview" })

    await fs.rm(target)
    await fs.writeFile(legacy, JSON.stringify({ id: "stable", version: "1.2.3", url: "http://localhost:4096", pid: 1 }))
    await Effect.runPromise(
      ServiceConfig.migrateRegistration(legacy, target, "preview-a", "0.0.0-preview-a-5678").pipe(
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(await Bun.file(legacy).exists()).toBe(true)
    expect(await Bun.file(target).exists()).toBe(false)

    await fs.writeFile(
      legacy,
      JSON.stringify({ id: "old-preview", version: "0.0.0-preview-a-1234", url: "http://localhost:4096", pid: 1 }),
    )
    await fs.writeFile(target, JSON.stringify({ id: "current-preview" }))
    await Effect.runPromise(
      ServiceConfig.migrateRegistration(legacy, target, "preview-a", "0.0.0-preview-a-5678").pipe(
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(await Bun.file(legacy).exists()).toBe(true)
    expect(await Bun.file(target).json()).toMatchObject({ id: "current-preview" })
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

it.effect("deleting a managed service registration stops its owner", () =>
  Effect.gen(function* () {
    const service = yield* registered()
    yield* service.fileSystem.remove(service.file)
    yield* service.stops
    yield* service.cleanup
    expect(yield* service.fileSystem.exists(service.file)).toBe(false)
  }),
)

it.effect("corrupting a managed service registration stops its owner", () =>
  Effect.gen(function* () {
    const service = yield* registered()
    yield* service.fileSystem.writeFileString(service.file, "not-json")
    yield* service.stops
    yield* service.cleanup
    expect(yield* service.fileSystem.readFileString(service.file)).toBe("not-json")
  }),
)

it.effect("replacing a managed service registration stops its owner and preserves the foreign owner", () =>
  Effect.gen(function* () {
    const service = yield* registered()
    const foreign = JSON.stringify({ id: "foreign-owner", url: "http://127.0.0.1:4322", pid: process.pid })
    yield* service.fileSystem.writeFileString(service.file, foreign)
    yield* service.stops
    yield* service.cleanup
    expect(yield* service.fileSystem.readFileString(service.file)).toBe(foreign)
  }),
)

// Real process: a server whose boot failed must still be watching its registration.
test.concurrent("deleting a failed service registration stops its owner", async () => {
  const service = await startManagedService("opencode-service-failed-delete-", true)
  try {
    await waitForFailed(service.info)
    await fs.rm(service.registration)
    expect(await waitForExit(service.owner)).toBe(true)
    await expectPortAvailable(service.port)
  } finally {
    await stopManagedService(service)
  }
}, 30_000)

test.concurrent("concurrent service processes elect one server", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-election-"))
  const env = serviceEnv(root)
  const command = [process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"]
  const registration = path.join(root, "state", "opencode", "service-local.json")
  const port = await availablePort()
  const config = path.join(root, "config", "opencode", "service-local.json")
  await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
  await fs.writeFile(config, JSON.stringify({ port }))
  const processes = Array.from({ length: 4 }, () => Bun.spawn(command, { env, stderr: "pipe", stdout: "pipe" }))

  try {
    const info = await waitForInfo(registration)
    const winner = processes.find((process) => process.pid === info.pid)
    const losers = processes.filter((process) => process.pid !== info.pid)
    const exited = await Promise.all(
      losers.map((process) => process.exited.then(() => true)),
    )

    expect(exited).toEqual(losers.map(() => true))
    const errors = await Promise.all(
      losers.map(
        async (process) => (await new Response(process.stdout).text()) + (await new Response(process.stderr).text()),
      ),
    )
    expect(
      losers.map((process) => process.exitCode),
      errors.filter(Boolean).join("\n"),
    ).toEqual(losers.map(() => 0))
    expect(winner?.exitCode).toBe(null)
    expect(new URL(info.url).port).toBe(String(port))
    expect((await Bun.file(config).json()).password).toBe(info.password)
    expect(await Bun.file(registration + ".lock").exists()).toBe(false)
    expect(await waitForReady(info)).toMatchObject({
      version: info.version,
      pid: info.pid,
      hostname: os.hostname(),
      urls: [info.url],
      // The server reports the canonical tmp directory; Windows os.tmpdir() can be an 8.3 short name.
      paths: { tmp: await fs.realpath(path.join(os.tmpdir(), "opencode")) },
      capabilities: { persistentPty: true },
    })
    const contender = Bun.spawn(command, { env, stderr: "pipe", stdout: "ignore" })
    try {
      await contender.exited
      expect(contender.exitCode).toBe(0)
      expect((await waitForInfo(registration)).id).toBe(info.id)
    } finally {
      contender.kill("SIGTERM")
      await contender.exited
    }
    await Effect.runPromise(Service.stop({ file: registration }).pipe(Effect.provide(NodeFileSystem.layer)))
    await winner?.exited
    expect(await Bun.file(registration).exists()).toBe(false)
  } finally {
    processes.forEach((process) => process.kill("SIGTERM"))
    await Promise.all(processes.map((process) => process.exited))
    await fs.rm(root, { recursive: true, force: true })
  }
}, 120_000)

test.concurrent("a policy that turns off remote access refuses it before the CLI changes anything", async () => {
  const content = JSON.stringify({ policies: [{ action: "experimental.server.pair", resource: "*", effect: "deny" }] })
  const service = await startManagedService("opencode-service-remote-policy-", false, content)
  try {
    for (const args of [
      ["pair", "--remote", "--yes"],
      ["service", "set", "remote", "true"],
    ]) {
      const child = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), ...args], {
        env: serviceEnv(service.root, content),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      })
      const [stdout, stderr, exitCode] = await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ])
      expect(exitCode).not.toBe(0)
      expect(stdout + stderr).toContain("Blocked by configuration policy: remote access is turned off")
    }
    const config = JSON.parse(
      await fs.readFile(path.join(service.root, "config", "opencode", "service-local.json"), "utf8"),
    )
    expect(config.remote).toBeUndefined()
    expect(config.remoteAccepted).toBeUndefined()
  } finally {
    await stopManagedService(service)
  }
}, 45_000)

test.concurrent("configured managed service port overrides the channel default", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-port-"))
  const port = await availablePort()
  const env = serviceEnv(root)
  const registration = path.join(root, "state", "opencode", "service-local.json")
  const config = path.join(root, "config", "opencode", "service-local.json")
  await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
  await fs.writeFile(config, JSON.stringify({ port, password: "" }))
  const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
    env,
    stderr: "pipe",
    stdout: "ignore",
  })
  try {
    const info = await waitForInfo(registration)
    expect(new URL(info.url).port).toBe(String(port))
    expect(info.password).not.toBe("")
    expect((await Bun.file(config).json()).password).toBe(info.password)
    await Effect.runPromise(Service.stop({ file: registration }).pipe(Effect.provide(NodeFileSystem.layer)))
    await owner.exited
  } finally {
    owner.kill("SIGTERM")
    await owner.exited
    await fs.rm(root, { recursive: true, force: true })
  }
}, 30_000)

test.concurrent.each([
  { args: [], origins: ["http://192.0.2.10:3001", "https://configured.example.com"] },
  {
    args: ["--cors", "http://192.0.2.20:3001", "--cors", "https://override.example.com"],
    origins: ["http://192.0.2.20:3001", "https://override.example.com"],
  },
])(
  "managed service applies CORS configuration with flag overrides: $args",
  async ({ args, origins }) => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-cors-"))
    const config = path.join(root, "config", ServiceConfig.filename())
    const registration = path.join(root, "state", "opencode", ServiceConfig.filename())
    const cors = ["http://192.0.2.10:3001", "https://configured.example.com"]
    await fs.mkdir(path.dirname(config), { recursive: true })
    await fs.writeFile(config, JSON.stringify({ cors }))
    const owner = Bun.spawn(
      [process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service", "--port", "0", ...args],
      { env: isolatedEnv(root), stderr: "pipe", stdout: "ignore" },
    )
    try {
      const info = await waitForInfo(registration)
      await Promise.all(
        [...new Set([...cors, ...origins, "https://unlisted.example.com"])].map(async (origin) => {
          const response = await fetch(new URL("/api/info", info.url), {
            method: "OPTIONS",
            headers: { Origin: origin, "Access-Control-Request-Method": "GET" },
          })
          expect(response.headers.get("access-control-allow-origin")).toBe(
            origins.some((value) => value === origin) ? origin : null,
          )
        }),
      )
      expect((await Bun.file(config).json()).cors).toEqual(cors)
    } finally {
      owner.kill("SIGTERM")
      await owner.exited
      await fs.rm(root, { recursive: true, force: true })
    }
  },
  30_000,
)

// Not concurrent, like the next test: each waits for its contender's first probes, which come only after a cold CLI
// start, and the other service processes this file starts together slowed that start past 20s on a 4-vCPU Windows runner.
test("the original managed service contender binds when the occupied port is released", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-bind-retry-"))
  const recognizing = Promise.withResolvers<void>()
  const requests: string[] = []
  using listener = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      requests.push(new URL(request.url).pathname)
      if (requests.length === 2) recognizing.resolve()
      return Response.json({ unrelated: true })
    },
  })
  const port = listener.port
  if (port === undefined) throw new Error("Server did not bind a port")
  const registration = path.join(root, "state", "opencode", "service-local.json")
  await fs.mkdir(path.join(root, "config"), { recursive: true })
  await fs.mkdir(path.dirname(registration), { recursive: true })
  await fs.writeFile(path.join(root, "config", "service-local.json"), JSON.stringify({ port }))
  await fs.writeFile(
    registration,
    JSON.stringify({
      id: "stale",
      version: OPENCODE_VERSION,
      url: "http://127.0.0.1:1",
      pid: 2_147_483_647,
      password: "stale",
    }),
  )
  const contender = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
    env: isolatedEnv(root),
    stderr: "pipe",
    stdout: "pipe",
  })
  const stderr = new Response(contender.stderr).text()
  try {
    // The first probe is preflight; the second only happens after start() fails to bind.
    await recognizing.promise
    expect(requests).toEqual(["/api/info", "/api/info"])
    await listener.stop(true)

    // Polling the registration here would hold the stale file open while the contender renames its own over it,
    // which Windows refuses with EPERM.
    const ready = await listening(contender.stdout)
    expect(ready, ready ? undefined : await stderr).toBe(true)
    expect((await waitForInfo(registration)).pid).toBe(contender.pid)
    const endpoint = await Effect.runPromise(
      Service.discover({ file: registration }).pipe(
        Effect.filterOrFail((value) => value !== undefined),
        Effect.retry({ times: 400, schedule: Schedule.spaced("50 millis") }),
        Effect.provide(NodeFileSystem.layer),
      ),
    )
    expect(new URL(endpoint.url).port).toBe(String(port))
    expect(
      await fetch(new URL("/api/info", endpoint.url), { headers: Service.headers(endpoint) }).then((response) =>
        response.json(),
      ),
    ).toMatchObject({ pid: contender.pid, version: OPENCODE_VERSION, urls: [endpoint.url] })
    expect(contender.exitCode).toBe(null)
    await Effect.runPromise(Service.stop({ file: registration }).pipe(Effect.provide(NodeFileSystem.layer)))
    expect(await waitForExit(contender)).toBe(true)
    expect(await Bun.file(registration).exists()).toBe(false)
    await expectPortAvailable(port)
  } finally {
    contender.kill("SIGTERM")
    await contender.exited
    await fs.rm(root, { recursive: true, force: true })
  }
}, 45_000)


test("port contender recognizes an incumbent registered during the bind race", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-bind-race-"))
  const recognizing = Promise.withResolvers<void>()
  const requests = { count: 0 }
  using listener = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch() {
      requests.count += 1
      // Probe 1 is preflight, probe 2 is the first bind-retry check, and probe 3 confirms a full retry cycle.
      if (requests.count === 3) recognizing.resolve()
      return Response.json(
        { version: OPENCODE_VERSION, pid: process.pid, urls: [], paths: { tmp: "/tmp/opencode" } },
        { status: 503 },
      )
    },
  })
  const registration = path.join(root, "state", "opencode", "service-local.json")
  const config = path.join(root, "config", "opencode", "service-local.json")
  await fs.mkdir(path.dirname(config), { recursive: true })
  await fs.writeFile(config, JSON.stringify({ port: listener.port }))
  await fs.mkdir(path.dirname(registration), { recursive: true })
  await fs.writeFile(
    registration,
    JSON.stringify({
      id: "stale",
      version: OPENCODE_VERSION,
      url: "http://127.0.0.1:1",
      pid: 2_147_483_647,
      password: "stale",
    }),
  )
  const contender = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
    env: serviceEnv(root),
    stderr: "pipe",
    stdout: "ignore",
  })
  const stderr = new Response(contender.stderr).text()

  try {
    await recognizing.promise
    const info = {
      id: "incumbent",
      version: OPENCODE_VERSION,
      url: `http://127.0.0.1:${listener.port}`,
      pid: process.pid,
      password: "incumbent",
    }
    await fs.writeFile(registration, JSON.stringify(info))

    const exitCode = await contender.exited
    expect(exitCode, exitCode === 0 ? undefined : await stderr).toBe(0)
    expect(await Bun.file(registration).json()).toEqual(info)
  } finally {
    contender.kill("SIGTERM")
    await contender.exited
    await fs.rm(root, { recursive: true, force: true })
  }
}, 45_000)

test.concurrent("service registration replaces a stale owner with the bound address", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-stale-"))
  const registration = path.join(root, "state", "opencode", "service-local.json")
  await fs.mkdir(path.dirname(registration), { recursive: true })
  await fs.writeFile(
    registration,
    JSON.stringify({ id: "dead", version: "dead", url: "http://127.0.0.1:4321", pid: 2_147_483_647 }),
  )
  try {
    const cleanup = await Effect.runPromise(
      ServiceRegistration.register({
        address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 4321),
        password: "secret",
        id: "owner",
        file: registration,
        shutdown: Effect.never,
      }).pipe(Effect.scoped, Effect.provide(NodeFileSystem.layer)),
    )
    expect(await Bun.file(registration).json()).toEqual({
      id: "owner",
      version: OPENCODE_VERSION,
      url: "http://127.0.0.1:4321",
      pid: process.pid,
      password: "secret",
    })
    await Effect.runPromise(cleanup.pipe(Effect.provide(NodeFileSystem.layer)))
    expect(await Bun.file(registration).exists()).toBe(false)
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})

test.concurrent("a failed service stays registered and owns the selected port until stopped", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-failed-"))
  const port = await availablePort()
  const database = path.join(root, "database")
  await fs.mkdir(database)
  await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
  await fs.writeFile(path.join(root, "config", "opencode", "service-local.json"), JSON.stringify({ port }))
  const env = { ...serviceEnv(root), OPENCODE_DB: database }
  const command = [process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"]
  const registration = path.join(root, "state", "opencode", "service-local.json")
  const owner = Bun.spawn(command, { env, stderr: "pipe", stdout: "ignore" })

  try {
    const info = await waitForInfo(registration)
    await waitForFailed(info)
    expect(owner.exitCode).toBe(null)

    const contender = Bun.spawn(command, { env, stderr: "pipe", stdout: "ignore" })
    await contender.exited
    expect(contender.exitCode).toBe(0)
    expect((await waitForInfo(registration)).id).toBe(info.id)
    expect(owner.exitCode).toBe(null)

    await Effect.runPromise(Service.stop({ file: registration }).pipe(Effect.provide(NodeFileSystem.layer)))
    await owner.exited
    expect(await Bun.file(registration).exists()).toBe(false)
  } finally {
    owner.kill("SIGTERM")
    await owner.exited
    await fs.rm(root, { recursive: true, force: true })
  }
}, 30_000)

// The child writes and serves these over real files and sockets, so the waits check again after each event-loop turn.
// A state that never comes hangs until the test timeout.
const turn = () => new Promise((resolve) => setImmediate(resolve))

// Only for a registration that does not exist yet: each check fails to open it until it appears. Polling one the
// service will rename over holds it open, and Windows then refuses the rename with EPERM.
async function waitForInfo(file: string) {
  while (true) {
    const value = await Bun.file(file)
      .json()
      .catch(() => undefined)
    if (value !== undefined) return Schema.decodeUnknownPromise(Service.Info)(value)
    await turn()
  }
}

// A service prints this once it has registered and booted; false if it exits first. The stream is left open rather
// than cancelled, so a later write by the child cannot fail on a closed pipe.
async function listening(stdout: ReadableStream<Uint8Array>) {
  const reader = stdout.getReader()
  const decoder = new TextDecoder()
  let text = ""
  while (!text.includes("server listening on ")) {
    const chunk = await reader.read()
    if (chunk.done) return false
    text += decoder.decode(chunk.value, { stream: true })
  }
  return true
}

// The registration is written once the port is bound, before the server has booted. Until then /api/info answers
// 503 with only the version, pid, URLs and tmp path, so read the full info once it answers 200.
async function waitForReady(info: Info) {
  while (true) {
    const response = await fetch(new URL("/api/info", info.url), {
      headers: { authorization: "Basic " + btoa(`opencode:${info.password}`) },
    }).catch(() => undefined)
    if (response?.status === 200) return response.json()
    await turn()
  }
}

async function waitForFailed(info: Info) {
  while (true) {
    const status = await fetch(new URL("/api/info", info.url), {
      headers: { authorization: "Basic " + btoa(`opencode:${info.password}`) },
    })
      .then((response) => response.status)
      .catch(() => undefined)
    if (status === 500) return
    await turn()
  }
}

async function availablePort() {
  const server = Bun.serve({ port: 0, fetch: () => new Response() })
  const port = server.port
  await server.stop(true)
  if (port === undefined) throw new Error("Server did not bind a port")
  return port
}

/**
 * A registration watched in-process. The watch runs on a clock that reports each sleep it starts, which it does once a
 * check has read the file for real, so `stops` moves the test clock to the next check only when the watch waits for it.
 */
const registered = Effect.fnUntraced(function* () {
  const fileSystem = yield* FileSystem.FileSystem
  const file = path.join(yield* fileSystem.makeTempDirectoryScoped(), "service-local.json")
  const stopped = yield* Deferred.make<void>()
  const clock = yield* Clock.Clock
  const sleeps = yield* Queue.unbounded<Duration.Duration>()
  const watched: Clock.Clock = {
    ...clock,
    sleep: (duration) => Queue.offer(sleeps, duration).pipe(Effect.andThen(clock.sleep(duration))),
  }
  const cleanup = yield* ServiceRegistration.register({
    address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 4321),
    password: "secret",
    id: "owner",
    file,
    shutdown: Deferred.succeed(stopped, undefined).pipe(Effect.asVoid),
  }).pipe(Effect.provideService(Clock.Clock, watched))
  // The watch's immediate first check reads the intact file, so the damage is found by a scheduled check.
  yield* Queue.take(sleeps)
  const stops = Effect.raceFirst(
    Deferred.await(stopped),
    TestClock.adjust("5 seconds").pipe(Effect.andThen(Queue.take(sleeps)), Effect.forever),
  )
  return { fileSystem, file, stops, cleanup }
})

function serviceEnv(root: string, content = "{}") {
  return {
    ...process.env,
    BUN_RUNTIME_TRANSPILER_CACHE_PATH: transpilerCache,
    HOME: root,
    OPENCODE_CONFIG_CONTENT: content,
    OPENCODE_CONFIG_DIR: undefined,
    OPENCODE_DB: path.join(root, "opencode.db"),
    OPENCODE_DISABLE_FILEWATCHER: "true",
    OPENCODE_DISABLE_MODELS_FETCH: "true",
    OPENCODE_SERVICE_REGISTRATION_INTERVAL_MS: "100",
    OPENCODE_TEST_HOME: root,
    XDG_CACHE_HOME: path.join(root, "cache"),
    XDG_CONFIG_HOME: path.join(root, "config"),
    XDG_DATA_HOME: path.join(root, "data"),
    XDG_STATE_HOME: path.join(root, "state"),
  }
}

async function startManagedService(prefix: string, failBoot = false, content = "{}") {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), prefix))
  const port = await availablePort()
  const registration = path.join(root, "state", "opencode", "service-local.json")
  await fs.mkdir(path.join(root, "config", "opencode"), { recursive: true })
  if (failBoot) await fs.mkdir(path.join(root, "database"))
  await fs.writeFile(path.join(root, "config", "opencode", "service-local.json"), JSON.stringify({ port }))
  const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "../src/index.ts"), "serve", "--service"], {
    env: failBoot ? { ...serviceEnv(root), OPENCODE_DB: path.join(root, "database") } : serviceEnv(root, content),
    stderr: "pipe",
    stdout: "ignore",
  })
  const info = await waitForInfo(registration).catch(async (cause) => {
    owner.kill("SIGTERM")
    await owner.exited
    await fs.rm(root, { recursive: true, force: true })
    throw cause
  })
  return { root, port, registration, owner, info }
}

async function stopManagedService(service: Awaited<ReturnType<typeof startManagedService>>) {
  service.owner.kill("SIGTERM")
  await service.owner.exited
  await fs.rm(service.root, { recursive: true, force: true })
}

function waitForExit(process: Bun.Subprocess) {
  return process.exited.then(() => true)
}

async function expectPortAvailable(port: number) {
  const server = Bun.serve({ hostname: "127.0.0.1", port, fetch: () => new Response() })
  await server.stop(true)
}
