import { NodeServices } from "@effect/platform-node"
import { describe, expect, test } from "bun:test"
import { Console, Effect, Option, Stdio } from "effect"
import { EOL } from "node:os"
import { Commands, Server } from "../src/commands/commands"
import { createDeviceClient, formatDeviceError, formatDeviceList, type DeviceInfo } from "../src/commands/handlers/device/common"
import {
  removalWarnings,
  runDeviceRemove,
  type DeviceRemoveOutput,
  type RemoveConfirmPrompt,
} from "../src/commands/handlers/device/remove"
import { Runtime } from "../src/framework/runtime"
import { isLoopback, parseServerURL } from "../src/services/service-urls"
import { renderHelp } from "./fixture/help"

describe("service URL classification", () => {
  test.each([
    { hostname: "localhost", loopback: true },
    { hostname: "localhost.", loopback: true },
    { hostname: "api.localhost.", loopback: true },
    { hostname: "127.0.0.1", loopback: true },
    { hostname: "127.example.com", loopback: false },
    { hostname: "::1", loopback: true },
    { hostname: "[::1]", loopback: true },
    { hostname: "example.com", loopback: false },
  ])("classifies $hostname as loopback: $loopback", ({ hostname, loopback }) => {
    expect(isLoopback(hostname)).toBe(loopback)
  })

  test("validates server URLs", () => {
    expect(parseServerURL("https://override.example.com:8443/")).toBe("https://override.example.com:8443")
    expect(() => parseServerURL("ftp://example.com")).toThrow()
    expect(() => parseServerURL("https://user:pass@example.com")).toThrow()
    expect(() => parseServerURL("https://example.com?a=1")).toThrow()
  })
})

describe("link commands", () => {
  test("accept the global --server flag in any position and hide the deprecated pair alias", async () => {
    const url = "http://127.0.0.1:4096"
    const cases: ReadonlyArray<readonly [ReadonlyArray<string>, string, Option.Option<string>]> = [
      [["link"], "link", Option.none()],
      [["link", "--server", url, "--name", "gpu"], "link", Option.some(url)],
      [["pair", "--server", url, "--name", "gpu"], "pair", Option.some(url)],
      [["link", "list", "--server", url], "list", Option.some(url)],
      [["--server", url, "link", "remove", "dev_1", "--yes"], "remove", Option.some(url)],
      [["link", "list"], "list", Option.none()],
    ]

    for (const [args, command, server] of cases) {
      const result = await runLink(args)
      expect(result.ran).toEqual([command])
      expect(result.servers).toEqual([server])
    }

    expect("machine" in Commands.commands).toBe(false)
    expect("device" in Commands.commands).toBe(false)
    const [rootHelp, linkHelp] = await Promise.all([renderHelp(["--help"]), renderHelp(["link", "--help"])])
    expect(rootHelp.exitCode).toBe(0)
    expect(rootHelp.stdout).toMatch(/^\s+link\s/m)
    expect(rootHelp.stdout).not.toMatch(/^\s+pair\s/m)
    expect(rootHelp.stdout).not.toMatch(/^\s+device\s/m)
    expect(linkHelp.exitCode).toBe(0)
    expect(linkHelp.stdout).toContain("--name")
    expect(linkHelp.stdout).not.toContain("--replace")
  })
})

describe("device client", () => {
  test("calls /api/experimental/device endpoints and decodes responses", async () => {
    const calls: Array<{ method: string; url: string; body?: unknown }> = []
    const fetcher = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url
      const method = init?.method ?? "GET"
      const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined
      calls.push({ method, url, body })

      if (method === "GET" && url.endsWith("/api/experimental/device")) {
        return Response.json({
          data: [
            {
              id: "dev_gpu",
              workerName: "gpu",
              capability: "worker",
              platform: "linux/x64",
              current: false,
              runningProcesses: 2,
              status: {
                type: "online",
                version: "0.3.0",
                connection: { type: "p2p", route: { path: "direct", rtt: 12.4 } },
              },
            },
            {
              id: "dev_abc",
              capability: "client",
              platform: "darwin/arm64",
              current: true,
              lastSeen: 1_700_000_000_000,
              status: { type: "offline" },
            },
          ],
        })
      }
      if (method === "POST" && url.endsWith("/api/experimental/pair")) {
        return Response.json({ data: { id: "pair_1", code: "ABEiM0RVZneImaq7zN3u_w", expires: 1_700_000_300_000 } })
      }
      if (method === "DELETE" && url.endsWith("/api/experimental/device/dev_abc")) {
        return new Response(null, { status: 204 })
      }
      return new Response("not found", { status: 404 })
    }) as typeof fetch

    const client = createDeviceClient({ url: "http://127.0.0.1:4096" }, fetcher)

    const list = await client.list()
    expect(list).toHaveLength(2)
    expect(list[0]).toMatchObject({
      id: "dev_gpu",
      workerName: "gpu",
      capability: "worker",
      platform: "linux/x64",
      runningProcesses: 2,
    })
    expect(list[1]).toMatchObject({
      id: "dev_abc",
      capability: "client",
      current: true,
      platform: "darwin/arm64",
    })

    const added = await client.add({ name: "gpu" })
    expect(added.code).toBe("ABEiM0RVZneImaq7zN3u_w")

    await client.remove({ id: "dev_abc" })

    expect(calls).toEqual([
      { method: "GET", url: "http://127.0.0.1:4096/api/experimental/device", body: undefined },
      { method: "POST", url: "http://127.0.0.1:4096/api/experimental/pair", body: { name: "gpu", workerOnly: true } },
      { method: "DELETE", url: "http://127.0.0.1:4096/api/experimental/device/dev_abc", body: undefined },
    ])
  })
})

describe("device output formatting", () => {
  test("formats empty and populated device lists with id, display name, role, and status/last seen", () => {
    const now = Date.UTC(2026, 11, 31, 12, 0, 0)
    expect(formatDeviceList([], now)).toBe("No devices paired.")

    const formatted = formatDeviceList(
      [
        {
          id: "dev_gpu",
          workerName: "gpu",
          capability: "worker",
          platform: "linux/x64",
          current: false,
          runningProcesses: 2,
          status: {
            type: "online",
            version: "0.3.0",
            connection: { type: "p2p", route: { path: "direct", rtt: 12.4 } },
          },
        },
        {
          id: "dev_laptop",
          workerName: "laptop",
          capability: "worker",
          current: false,
          lastSeen: now - 2 * 3_600_000,
          status: { type: "offline" },
        },
        {
          id: "dev_9a8b7c",
          capability: "client",
          current: true,
          platform: "darwin/arm64",
          lastSeen: now - 5 * 60_000,
          status: { type: "offline" },
        },
        {
          id: "dev_phone",
          name: "iPhone",
          capability: "client",
          current: false,
          lastSeen: now - 20_000,
          status: { type: "offline" },
        },
        {
          id: "old_abcdef",
          capability: "client",
          legacy: true,
          current: false,
          lastSeen: now - 3 * 86_400_000,
          status: { type: "offline" },
        },
        {
          id: "dev_pro",
          workerName: "pro",
          capability: "worker",
          current: false,
          status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
        },
      ],
      now,
    )

    expect(formatted).toBe(
      [
        "dev_gpu     gpu     worker        online        linux/x64  v0.3.0  p2p direct 12ms  2 running processes",
        "dev_laptop  laptop  worker        offline       last seen 2h ago",
        "dev_9a8b7c  Client  client        offline       darwin/arm64  last seen 5m ago  (current)",
        "dev_phone   iPhone  client        offline       last seen just now",
        "old_abcdef  Client  older client  offline       last seen 3d ago",
        "dev_pro     pro     worker        incompatible  worker speaks protocol 2, this server needs 3; update opencode-link on that device",
      ].join(EOL),
    )
  })


  test("formats actionable error messages without --replace and using devices flag", () => {
    expect(formatDeviceError({ _tag: "ForbiddenError", message: "disabled" })).toContain("OPENCODE_FLAGS=devices")
    expect(formatDeviceError({ _tag: "ForbiddenError", message: "disabled" })).toContain("experimental.devices: true")
    expect(
      formatDeviceError({ _tag: "ForbiddenError", message: "Blocked by configuration policy: pairing is denied" }),
    ).toBe("Blocked by configuration policy: pairing is denied")
    expect(formatDeviceError({ _tag: "InvalidRequestError", kind: "invalid_name", message: "bad" }, "Bad")).toContain(
      "2 to 63",
    )
    const pending = formatDeviceError(
      { _tag: "ConflictError", resource: "gpu", message: 'Device "gpu" already has a pending pairing invitation.' },
      "gpu",
    )
    expect(pending).toBe('Device "gpu" already has a pending pairing invitation.')
    expect(pending).not.toContain("opencode link remove")
    const fallback = formatDeviceError({ _tag: "ConflictError", resource: "gpu", message: "" }, "gpu")
    expect(fallback).not.toContain("--replace")
    expect(fallback).toContain("opencode link remove gpu")
    expect(
      formatDeviceList([
        {
          id: "dev_studio",
          name: "Mac Studio",
          workerName: "studio",
          capability: "worker",
          current: false,
          status: { type: "online" },
        },
      ]),
    ).toBe("dev_studio  Mac Studio (studio)  worker  online")
    expect(formatDeviceError({ _tag: "DeviceNotFoundError", device: "x", message: "missing" }, "x")).toBe(
      'No device "x".',
    )
  })
})

describe("device remove", () => {
  test("--yes bypasses confirmation and removes directly", async () => {
    const removed: Array<string> = []
    let listed = 0
    const stdout: Array<string> = []
    const res = await Effect.runPromise(
      runDeviceRemove(
        {
          list: async () => {
            listed++
            return []
          },
          remove: async ({ id }) => {
            removed.push(id)
          },
        },
        { id: "gpu", yes: true },
        fakePrompt({ interactive: false }).prompt,
        fakeOutput(stdout),
      ),
    )
    expect(res).toBe(true)
    expect(listed).toBe(0)
    expect(removed).toEqual(["gpu"])
    expect(stdout).toEqual(["Removed device gpu."])
  })

  test("warns interactively when removing a worker with running processes or the current device", async () => {
    const removed: Array<string> = []
    const ui = fakePrompt({ interactive: true, answer: true })
    const stdout: Array<string> = []
    const devices: ReadonlyArray<DeviceInfo> = [
      { id: "dev_gpu", workerName: "gpu", capability: "worker", runningProcesses: 3, current: true, status: { type: "online" } },
    ]
    const res = await Effect.runPromise(
      runDeviceRemove(
        {
          list: async () => devices,
          remove: async ({ id }) => {
            removed.push(id)
          },
        },
        { id: "gpu", yes: false },
        ui.prompt,
        fakeOutput(stdout),
      ),
    )
    expect(res).toBe(true)
    expect(ui.warnings).toHaveLength(2)
    expect(ui.warnings[0]).toContain("current device")
    expect(ui.warnings[1]).toContain("3 running processes")
    expect(ui.confirmed).toEqual(["Remove device gpu (dev_gpu)?"])
    expect(removed).toEqual(["gpu"])
    expect(stdout).toEqual(["Removed device gpu."])
  })

  test("declining or cancelling does not remove the device", async () => {
    const removed: Array<string> = []
    const declining = fakePrompt({ interactive: true, answer: false })
    const exitCodes: Array<number> = []
    const declined = await Effect.runPromise(
      runDeviceRemove(
        {
          list: async () => [{ id: "dev_1", capability: "client", current: false, status: { type: "offline" } }],
          remove: async ({ id }) => {
            removed.push(id)
          },
        },
        { id: "dev_1", yes: false },
        declining.prompt,
        fakeOutput([], [], exitCodes),
      ),
    )
    expect(declined).toBe(false)
    expect(removed).toEqual([])
    expect(exitCodes).toEqual([])

    const cancelling = fakePrompt({ interactive: true, answer: Symbol("clack:cancel") })
    const cancelled = await Effect.runPromise(
      runDeviceRemove(
        {
          list: async () => [{ id: "dev_1", capability: "client", current: false, status: { type: "offline" } }],
          remove: async ({ id }) => {
            removed.push(id)
          },
        },
        { id: "dev_1", yes: false },
        cancelling.prompt,
        fakeOutput([], [], exitCodes),
      ),
    )
    expect(cancelled).toBe(false)
    expect(removed).toEqual([])
    expect(exitCodes).toEqual([130])
  })

  test("without a terminal and without --yes fails without removing and includes warnings", async () => {
    const removed: Array<string> = []
    const stderr: Array<string> = []
    const exitCodes: Array<number> = []
    const res = await Effect.runPromise(
      runDeviceRemove(
        {
          list: async () => [{ id: "gpu", capability: "worker", runningProcesses: 1, current: false, status: { type: "online" } }],
          remove: async ({ id }) => {
            removed.push(id)
          },
        },
        { id: "gpu", yes: false },
        fakePrompt({ interactive: false }).prompt,
        fakeOutput([], stderr, exitCodes),
      ),
    )
    expect(res).toBe(false)
    expect(removed).toEqual([])
    expect(exitCodes).toEqual([1])
    expect(stderr.some((line) => line.includes("1 running process"))).toBe(true)
    expect(stderr.some((line) => line.includes("--yes"))).toBe(true)
  })

  test("removalWarnings returns empty for normal non-current device and warns for busy workers", () => {
    expect(removalWarnings({ id: "dev_1", capability: "client", current: false, status: { type: "offline" } })).toEqual([])
    expect(
      removalWarnings({ id: "dev_gpu", workerName: "gpu", capability: "worker", runningProcesses: 0, current: false, status: { type: "online" } }),
    ).toEqual([])
    const workerWarnings = removalWarnings({
      id: "dev_desk1",
      workerName: "studio",
      capability: "worker",
      runningProcesses: 2,
      current: false,
      status: { type: "online" },
    })
    expect(workerWarnings).toEqual(['Worker "studio" has 2 running processes that will be stopped immediately.'])
  })
})


function fakePrompt(input: { readonly interactive: boolean; readonly answer?: boolean | symbol }) {
  const warnings: Array<string> = []
  const confirmed: Array<string> = []
  const prompt: RemoveConfirmPrompt = {
    interactive: () => input.interactive,
    warn: (message) => warnings.push(message),
    info: () => {},
    cancel: () => {},
    confirm: async (message) => {
      confirmed.push(message)
      return input.answer ?? false
    },
  }
  return { prompt, warnings, confirmed }
}

function fakeOutput(
  stdout: Array<string> = [],
  stderr: Array<string> = [],
  exitCodes: Array<number> = [],
): DeviceRemoveOutput {
  return {
    stdout: (line) => stdout.push(line),
    stderr: (line) => stderr.push(line),
    setExitCode: (code) => exitCodes.push(code),
  }
}


async function runLink(args: ReadonlyArray<string>) {
  const ran: Array<string> = []
  const servers: Array<Option.Option<string>> = []
  const load = (name: string) => async () => ({
    default: () =>
      Effect.gen(function* () {
        ran.push(name)
        servers.push(yield* Effect.serviceOption(Server).pipe(Effect.map(Option.flatten)))
      }),
  })
  const link = Commands.commands.link
  await Effect.runPromise(
    Runtime.run(
      Commands,
      [link, Commands.commands.pair, link.commands.list, link.commands.remove].map((node) => ({
        spec: node.spec,
        load: load(node.name),
      })),
      { version: "test" },
    ).pipe(
      Effect.provideService(Console.Console, Object.assign(Object.create(console), { log: () => {}, error: () => {} })),
      Effect.provide(Stdio.layerTest({ args: Effect.succeed(args) })),
      Effect.provide(NodeServices.layer),
    ),
  )
  return { ran, servers }
}
