import { NodeServices } from "@effect/platform-node"
import { describe, expect, test } from "bun:test"
import { Console, Duration, Effect, Option, Stdio } from "effect"
import { EOL } from "node:os"
import { Commands, Server } from "../src/commands/commands"
import {
  createDeviceClient,
  formatDeviceError,
  formatDeviceList,
  formatDeviceUpdate,
  formatDeviceUpdateError,
  type DeviceInfo,
  type DeviceUpdateInputPayload,
  type DeviceUpdateResult,
} from "../src/commands/handlers/device/common"
import {
  removalWarnings,
  runDeviceRemove,
  type DeviceRemoveOutput,
  type RemoveConfirmPrompt,
} from "../src/commands/handlers/device/remove"
import { runDeviceUpdate, type DeviceUpdateInput } from "../src/commands/handlers/device/update"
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
      [["link", "update", "--all", "--server", url], "update", Option.some(url)],
      [["link", "update", "gpu", "--to", "0.3.0", "--force", "--wait"], "update", Option.none()],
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
          current: "dev_abc",
          data: [
            {
              id: "gpu",
              role: "worker",
              runningProcesses: 2,
              status: {
                type: "online",
                os: "linux",
                arch: "x64",
                version: "0.3.0",
                connection: { type: "blood-p2p", route: { path: "direct", rtt: 12.4 } },
              },
            },
            {
              id: "dev_abc",
              role: "desktop",
              kind: "client",
              capabilities: ["client", "worker"],
              workerId: "dax-studio",
              platform: "darwin/arm64",
              lastSeenAt: 1_700_000_000_000,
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
      if (method === "POST" && url.endsWith("/api/experimental/device/gpu/update")) {
        return Response.json({ data: { device: "gpu", version: "0.3.0", state: "downloading" } })
      }
      return new Response("not found", { status: 404 })
    }) as typeof fetch

    const client = createDeviceClient({ url: "http://127.0.0.1:4096" }, fetcher)

    const list = await client.list()
    expect(list).toHaveLength(2)
    expect(list[0]).toMatchObject({ id: "gpu", role: "worker", runningProcesses: 2 })
    expect(list[1]).toMatchObject({
      id: "dev_abc",
      role: "desktop",
      capabilities: ["client", "worker"],
      workerId: "dax-studio",
      current: true,
      platform: "darwin/arm64",
    })

    const added = await client.add({ name: "gpu" })
    expect(added.code).toBe("ABEiM0RVZneImaq7zN3u_w")

    await client.remove({ id: "dev_abc" })

    const updated = await client.update({ name: "gpu", version: "0.3.0", mode: "force" })
    expect(updated).toEqual({ device: "gpu", version: "0.3.0", state: "downloading" })

    expect(calls).toEqual([
      { method: "GET", url: "http://127.0.0.1:4096/api/experimental/device", body: undefined },
      { method: "POST", url: "http://127.0.0.1:4096/api/experimental/pair", body: { name: "gpu", workerOnly: true } },
      { method: "DELETE", url: "http://127.0.0.1:4096/api/experimental/device/dev_abc", body: undefined },
      {
        method: "POST",
        url: "http://127.0.0.1:4096/api/experimental/device/gpu/update",
        body: { version: "0.3.0", mode: "force" },
      },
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
          id: "gpu",
          role: "worker",
          runningProcesses: 2,
          status: {
            type: "online",
            os: "linux",
            arch: "x64",
            version: "0.3.0",
            connection: { type: "blood-p2p", route: { path: "direct", rtt: 12.4 } },
          },
        },
        {
          id: "laptop",
          role: "worker",
          lastSeenAt: now - 2 * 3_600_000,
          status: { type: "offline" },
        },
        {
          id: "dev_9a8b7c",
          role: "client",
          current: true,
          platform: "darwin/arm64",
          lastSeenAt: now - 5 * 60_000,
        },
        {
          id: "dev_phone",
          name: "iPhone",
          role: "client",
          lastSeenAt: now - 20_000,
        },
        {
          id: "old_abcdef",
          role: "client",
          legacy: true,
          lastSeenAt: now - 3 * 86_400_000,
        },
        {
          id: "pro",
          role: "worker",
          status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
        },
      ],
      now,
    )

    expect(formatted).toBe(
      [
        "gpu         gpu     worker        online              linux/x64  v0.3.0  blood-p2p direct 12ms  2 running processes",
        "laptop      laptop  worker        offline             last seen 2h ago",
        "dev_9a8b7c  Client  client        last seen 5m ago    darwin/arm64  (current)",
        "dev_phone   iPhone  client        last seen just now",
        "old_abcdef  Client  older client  last seen 3d ago",
        "pro         pro     worker        incompatible        worker speaks protocol 2, this server needs 3; update opencode-link on that device",
      ].join(EOL),
    )
  })

  test.each([
    [{ state: "up-to-date" }, "gpu already runs worker 0.3.0."],
    [{ state: "downloading" }, "gpu is downloading worker 0.3.0."],
    [{ state: "restarting" }, "gpu is restarting on worker 0.3.0."],
    [
      { state: "draining", runningProcesses: 1, activeForwards: 2 },
      "gpu has worker 0.3.0 ready and restarts once 1 running command and 2 port forwards finish.",
    ],
    [
      { state: "draining" },
      "gpu has worker 0.3.0 ready and restarts once 0 running commands and 0 port forwards finish.",
    ],
  ] satisfies Array<[Omit<DeviceUpdateResult, "device" | "version">, string]>)(
    "describes update %j",
    (result, line) => {
      expect(formatDeviceUpdate({ device: "gpu", version: "0.3.0", ...result })).toBe(line)
    },
  )

  test("formats actionable error messages without --replace and using devices flag", () => {
    expect(formatDeviceError({ _tag: "ForbiddenError", message: "disabled" })).toContain("OPENCODE_FLAGS=devices")
    expect(formatDeviceError({ _tag: "ForbiddenError", message: "disabled" })).toContain("experimental.devices: true")
    expect(
      formatDeviceError({ _tag: "ForbiddenError", message: "Blocked by configuration policy: pairing is denied" }),
    ).toBe("Blocked by configuration policy: pairing is denied")
    expect(formatDeviceError({ _tag: "InvalidRequestError", kind: "invalid_name", message: "bad" }, "Bad")).toContain(
      "2 to 63",
    )
    const conflict = formatDeviceError({ _tag: "ConflictError", resource: "gpu", message: "paired" }, "gpu")
    expect(conflict).not.toContain("--replace")
    expect(conflict).toContain("opencode link remove gpu")
    expect(formatDeviceError({ _tag: "DeviceNotFoundError", device: "x", message: "missing" }, "x")).toBe(
      'No device "x".',
    )
    expect(
      formatDeviceUpdateError({ _tag: "ConflictError", resource: "gpu", message: "gpu's worker did not update: busy" }),
    ).toBe("gpu's worker did not update: busy")
    expect(
      formatDeviceUpdateError({ _tag: "InvalidRequestError", kind: "invalid_version", message: "not a version" }),
    ).toBe("not a version")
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
      { id: "gpu", role: "worker", runningProcesses: 3, current: true },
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
    expect(ui.confirmed).toEqual(["Remove device gpu (gpu)?"])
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
          list: async () => [{ id: "dev_1", role: "client" }],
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
          list: async () => [{ id: "dev_1", role: "client" }],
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
          list: async () => [{ id: "gpu", role: "worker", runningProcesses: 1 }],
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

  test("removalWarnings returns empty for normal non-current device and warns for linked desktop workers", () => {
    expect(removalWarnings({ id: "dev_1", role: "client" })).toEqual([])
    expect(removalWarnings({ id: "gpu", role: "worker", runningProcesses: 0 })).toEqual([])
    const linkedWarnings = removalWarnings({
      id: "dev_desk1",
      role: "desktop",
      kind: "client",
      capabilities: ["client", "worker"],
      workerId: "dax-studio",
      runningProcesses: 2,
    })
    expect(linkedWarnings).toHaveLength(1)
    expect(linkedWarnings[0]).toContain("2 running processes")
  })
})

describe("device update", () => {
  test("updates one worker, draining by default", async () => {
    const result = await update({ name: "gpu" }, { update: () => ({ version: "0.2.0", state: "downloading" }) })
    expect(result.updates).toEqual([{ name: "gpu", mode: "drain" }])
    expect(result.stdout).toEqual(["gpu is downloading worker 0.2.0."])
    expect(result.stderr).toEqual([])
    expect(result.failed).toBe(false)
  })

  test("passes --to as the version and --force as the mode", async () => {
    const result = await update(
      { name: "gpu", to: "0.3.0", force: true },
      { update: () => ({ version: "0.3.0", state: "restarting" }) },
    )
    expect(result.updates).toEqual([{ name: "gpu", version: "0.3.0", mode: "force" }])
    expect(result.stdout).toEqual(["gpu is restarting on worker 0.3.0."])
  })

  test("--all includes linked desktop devices with worker capability", async () => {
    const result = await update(
      { all: true },
      {
        lists: [
          [
            { id: "dev_phone", role: "client", capabilities: ["client"], status: { type: "online" } },
            {
              id: "dev_desk1",
              role: "desktop",
              kind: "client",
              capabilities: ["client", "worker"],
              workerId: "dax-studio",
              status: { type: "online", os: "darwin", arch: "arm64", version: "0.2.0" },
            },
          ],
        ],
        update: () => ({ version: "0.3.0", state: "downloading" }),
      },
    )
    expect(result.updates).toEqual([{ name: "dev_desk1", mode: "drain" }])
    expect(result.stdout).toEqual(["dev_desk1 is downloading worker 0.3.0."])
    expect(result.failed).toBe(false)
  })

  test("needs exactly one of a name and --all", async () => {
    expect(await failure({})).toBe("Pass a device name, or --all to update every online worker.")
    expect(await failure({ name: "gpu", all: true })).toBe("Pass a device name or --all, not both.")
  })

  test("--all updates only online workers, ignores clients, notes non-online workers, and reports failures", async () => {
    const result = await update(
      { all: true },
      {
        lists: [
          [
            online("gpu", "0.1.0"),
            online("cpu", "0.1.0"),
            { id: "dev_client", role: "client" },
            { id: "old_client", role: "client", legacy: true },
            { id: "laptop", role: "worker", status: { type: "offline" } },
            { id: "fresh", role: "worker", status: { type: "unpaired" } },
            {
              id: "pro",
              role: "worker",
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
            },
          ],
        ],
        update: (req) => {
          if (req.name === "cpu")
            throw { _tag: "ServiceUnavailableError", service: "cpu", message: "cpu did not answer" }
          return { version: "0.2.0", state: "draining", runningProcesses: 2, activeForwards: 0 }
        },
      },
    )
    expect(result.updates.map((req) => req.name).sort()).toEqual(["cpu", "gpu"])
    expect(result.stdout).toEqual([
      "Skipping laptop: offline.",
      "Skipping fresh: unpaired.",
      "Skipping pro: incompatible, worker speaks protocol 2, this server needs 3; update opencode-link on that device.",
      "gpu has worker 0.2.0 ready and restarts once 2 running commands and 0 port forwards finish.",
    ])
    expect(result.stderr).toEqual(["cpu did not answer"])
    expect(result.failed).toBe(true)
  })

  test("--wait polls until the worker is back on the new version", async () => {
    const result = await update(
      { name: "gpu", to: "0.3.0", wait: true },
      {
        lists: [
          [online("gpu", "0.2.0")],
          [{ id: "gpu", role: "worker", status: { type: "offline" } }],
          [online("gpu", "0.3.0")],
        ],
        update: () => ({ version: "0.3.0", state: "downloading" }),
      },
    )
    expect(result.lists).toBe(3)
    expect(result.stdout).toEqual(["gpu is downloading worker 0.3.0.", "gpu is online on worker 0.3.0."])
    expect(result.failed).toBe(false)
  })
})

function online(id: string, version: string): DeviceInfo {
  return { id, role: "worker", status: { type: "online", os: "linux", arch: "x64", version } }
}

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

function updateInput(options: { name?: string; all?: boolean; to?: string; force?: boolean; wait?: boolean }) {
  return {
    name: Option.fromUndefinedOr(options.name),
    all: options.all ?? false,
    to: Option.fromUndefinedOr(options.to),
    force: options.force ?? false,
    wait: options.wait ?? false,
  } satisfies DeviceUpdateInput
}

async function update(
  options: Parameters<typeof updateInput>[0],
  fake: {
    readonly lists?: ReadonlyArray<ReadonlyArray<DeviceInfo>>
    readonly update?: (input: DeviceUpdateInputPayload) => Omit<DeviceUpdateResult, "device">
  },
) {
  const stdout: Array<string> = []
  const stderr: Array<string> = []
  const updates: Array<DeviceUpdateInputPayload> = []
  const lists = fake.lists ?? []
  const calls = { lists: 0 }
  const client = {
    list: async () => lists[Math.min(calls.lists++, lists.length - 1)] ?? [],
    update: async (request: DeviceUpdateInputPayload) => {
      updates.push(request)
      const answer = fake.update?.(request)
      if (!answer) throw new Error("unexpected update")
      return { device: request.name, ...answer }
    },
  }
  const failed = await Effect.runPromise(
    runDeviceUpdate(
      client,
      updateInput(options),
      { stdout: (line) => stdout.push(line), stderr: (line) => stderr.push(line) },
      { interval: Duration.zero, attempts: 3 },
    ),
  )
  return { failed, stdout, stderr, updates, lists: calls.lists }
}

async function failure(options: Parameters<typeof updateInput>[0]) {
  const error = await Effect.runPromise(
    runDeviceUpdate(
      { list: async () => [], update: async () => Promise.reject(new Error("unused")) },
      updateInput(options),
      { stdout: () => {}, stderr: () => {} },
    ).pipe(Effect.flip),
  )
  return error instanceof Error ? error.message : String(error)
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
      [link, Commands.commands.pair, link.commands.list, link.commands.remove, link.commands.update].map((node) => ({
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
