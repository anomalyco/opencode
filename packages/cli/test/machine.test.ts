import { NodeServices } from "@effect/platform-node"
import type {
  ExperimentalMachineUpdateInput,
  MachineInfo,
  MachineInvite,
  MachineStatus,
  MachineUpdateResult,
} from "@opencode/client/promise"
import { describe, expect, test } from "bun:test"
import { Console, Duration, Effect, Option, Stdio } from "effect"
import { EOL } from "node:os"
import { Commands, Server } from "../src/commands/commands"
import {
  formatMachineAdd,
  formatMachineError,
  formatMachineList,
  formatMachineUpdate,
  formatMachineUpdateError,
  machineReach,
} from "../src/commands/handlers/machine/common"
import { runMachineUpdate, type MachineUpdateInput } from "../src/commands/handlers/machine/update"
import { Runtime } from "../src/framework/runtime"
import { isLoopback, parseServerURL, serverURLs } from "../src/services/service-urls"

describe("machine reach", () => {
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

  test("puts reachable addresses first and loopback addresses last, converting http(s) to ws(s)", () => {
    expect(
      machineReach([
        "http://127.0.0.1:4096",
        "http://localhost:4096",
        "http://10.0.0.8:4096",
        "https://example.com",
        "http://[::1]:4096",
        "https://example.com/",
        "https://gpu.example.com:8443",
      ]),
    ).toEqual([
      { type: "url", url: "ws://10.0.0.8:4096/api/experimental/machine/link" },
      { type: "url", url: "wss://example.com/api/experimental/machine/link" },
      { type: "url", url: "wss://gpu.example.com:8443/api/experimental/machine/link" },
      { type: "url", url: "ws://127.0.0.1:4096/api/experimental/machine/link" },
      { type: "url", url: "ws://localhost:4096/api/experimental/machine/link" },
      { type: "url", url: "ws://[::1]:4096/api/experimental/machine/link" },
    ])
  })

  test("--url replaces server URLs with that single validated address", async () => {
    const client = {
      server: {
        info: async () => ({
          urls: ["http://127.0.0.1:4096", "https://example.com"],
        }),
      },
    }

    const override = parseServerURL("https://override.example.com:8443/")
    expect(override).toBe("https://override.example.com:8443")
    expect(machineReach(await Effect.runPromise(serverURLs(client, Option.some(override))))).toEqual([
      { type: "url", url: "wss://override.example.com:8443/api/experimental/machine/link" },
    ])
    expect(machineReach(await Effect.runPromise(serverURLs(client, Option.none())))).toEqual([
      { type: "url", url: "wss://example.com/api/experimental/machine/link" },
      { type: "url", url: "ws://127.0.0.1:4096/api/experimental/machine/link" },
    ])
    expect(() => parseServerURL("ftp://example.com")).toThrow()
    expect(() => parseServerURL("https://user:pass@example.com")).toThrow()
    expect(() => parseServerURL("https://example.com?a=1")).toThrow()
  })
})

describe("machine commands", () => {
  test("accept the global --server flag in any position", async () => {
    const url = "http://127.0.0.1:4096"
    const cases: ReadonlyArray<readonly [ReadonlyArray<string>, string, Option.Option<string>]> = [
      [["machine", "list", "--server", url], "list", Option.some(url)],
      [["machine", "--server", url, "add", "gpu"], "add", Option.some(url)],
      [["--server", url, "machine", "remove", "gpu"], "remove", Option.some(url)],
      [["machine", "list"], "list", Option.none()],
      [["machine", "update", "--all", "--server", url], "update", Option.some(url)],
      [["machine", "update", "gpu", "--to", "0.3.0", "--force", "--wait"], "update", Option.none()],
    ]

    for (const [args, command, server] of cases) {
      const result = await runMachine(args)
      expect(result.ran).toEqual([command])
      expect(result.servers).toEqual([server])
    }
  })
})

describe("machine output formatting", () => {
  test("prints only the join string when stdout is not a terminal, and full details on a terminal", () => {
    const reach = [{ type: "url" as const, url: "wss://example.com/api/experimental/machine/link" }]
    const now = Date.UTC(2026, 0, 1, 12, 0, 0)
    const expires = now + 5 * 60_000

    expect(formatMachineAdd({ name: "gpu", join: "ocjoin_example", expires, reach, tty: false, now })).toBe(
      "ocjoin_example" + EOL,
    )

    const tty = formatMachineAdd({ name: "gpu", join: "ocjoin_example", expires, reach, tty: true, now })
    const lines = tty.trimEnd().split(EOL)
    expect(lines[0]).toBe("Machine: gpu")
    expect(lines[1]).toContain("Expires in 5 minutes")
    expect(lines).toContain("ocjoin_example")
    expect(lines).toContain("  wss://example.com/api/experimental/machine/link")
    expect(lines).toContain("Works from computers that can reach one of these addresses.")
  })

  test.each([
    {
      reach: [{ type: "url", url: "ws://localhost:4096" }, { type: "iroh" }],
      sentence: "Works from any network.",
    },
    {
      reach: [{ type: "url", url: "wss://example.com" }],
      sentence: "Works from computers that can reach one of these addresses.",
    },
    {
      reach: ["localhost", "127.0.0.1", "[::1]"].map((host) => ({ type: "url", url: `ws://${host}:4096` })),
      sentence: "Only works on this computer. Pass --url with an address other computers can reach.",
    },
  ] satisfies Array<{ reach: MachineInvite["reach"]; sentence: string }>)(
    "explains invite reach: $sentence",
    ({ reach, sentence }) => {
      const input = { name: "gpu", join: "ocjoin_example", expires: 300_000, now: 0, reach }
      const output = formatMachineAdd({ ...input, tty: true })
      expect(output).toContain(`${sentence}${EOL}Addresses:${EOL}`)
      for (const entry of reach) expect(output).toContain(`  ${entry.type === "iroh" ? "iroh" : entry.url}${EOL}`)
      expect(formatMachineAdd({ ...input, tty: false })).toBe(`ocjoin_example${EOL}`)
    },
  )

  test.each([
    [{ type: "websocket" }, "websocket"],
    [{ type: "iroh" }, "iroh"],
    [{ type: "iroh", route: { path: "direct", rtt: 81.6 } }, "iroh direct 82ms"],
    [{ type: "iroh", route: { path: "relayed", rtt: 123 } }, "iroh relayed 123ms"],
    [{ type: "iroh", route: { path: "direct", rtt: 0 } }, "iroh direct 0ms"],
  ] satisfies Array<[Extract<MachineStatus, { type: "online" }>["connection"], string]>)(
    "prints connection %j",
    (connection, label) => {
      expect(formatMachineList([{ id: "gpu", status: { type: "online", os: "linux", arch: "x64", connection } }])).toBe(
        `gpu  online  linux/x64  ${label}`,
      )
    },
  )

  test("formats empty and populated machine lists", () => {
    expect(formatMachineList([])).toBe("No machines added.")
    expect(
      formatMachineList([
        { id: "gpu", status: { type: "online", os: "linux", arch: "x64" } },
        { id: "laptop", status: { type: "offline" } },
        { id: "worker", status: { type: "unpaired" } },
        { id: "pro", status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } } },
      ]),
    ).toBe(
      [
        "gpu     online        linux/x64",
        "laptop  offline",
        "worker  unpaired",
        "pro     incompatible  worker speaks protocol 2, this server needs 3; update opencode-worker on that machine",
      ].join(EOL),
    )
  })

  test("prints an online machine's worker version", () => {
    expect(
      formatMachineList([
        {
          id: "gpu",
          status: { type: "online", os: "linux", arch: "x64", version: "0.2.0", connection: { type: "websocket" } },
        },
        { id: "mac", status: { type: "online", os: "darwin", arch: "arm64", version: "0.3.0" } },
        { id: "old", status: { type: "online", os: "linux", arch: "x64" } },
      ]),
    ).toBe(
      ["gpu  online  linux/x64  v0.2.0  websocket", "mac  online  darwin/arm64  v0.3.0", "old  online  linux/x64"].join(
        EOL,
      ),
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
  ] satisfies Array<[Omit<MachineUpdateResult, "machine" | "version">, string]>)(
    "describes update %j",
    (result, line) => {
      expect(formatMachineUpdate({ machine: "gpu", version: "0.3.0", ...result })).toBe(line)
    },
  )

  test("formats update errors with the server's own words", () => {
    expect(
      formatMachineUpdateError({
        _tag: "ConflictError",
        resource: "gpu",
        message: "gpu's worker did not update: busy",
      }),
    ).toBe("gpu's worker did not update: busy")
    expect(
      formatMachineUpdateError({ _tag: "ServiceUnavailableError", service: "gpu", message: "gpu is offline" }),
    ).toBe("gpu is offline")
    expect(
      formatMachineUpdateError({ _tag: "InvalidRequestError", kind: "invalid_version", message: "not a version" }),
    ).toBe("not a version")
    expect(formatMachineUpdateError({ _tag: "MachineNotFoundError", machine: "x", message: "missing" }, "x")).toBe(
      'No machine named "x".',
    )
    expect(formatMachineUpdateError({ _tag: "ForbiddenError", message: "disabled" })).toContain(
      "OPENCODE_FLAGS=machines",
    )
  })

  test("formats actionable error messages", () => {
    expect(formatMachineError({ _tag: "ForbiddenError", message: "disabled" })).toContain("OPENCODE_FLAGS=machines")
    expect(formatMachineError({ _tag: "ForbiddenError", message: "disabled" })).toContain("experimental.machines: true")
    expect(formatMachineError({ _tag: "InvalidRequestError", kind: "invalid_name", message: "bad" }, "Bad")).toContain(
      "2 to 63",
    )
    const conflict = formatMachineError({ _tag: "ConflictError", resource: "gpu", message: "paired" }, "gpu")
    expect(conflict).toContain("--replace")
    expect(conflict).toContain("stops being able to connect")
    expect(formatMachineError({ _tag: "MachineNotFoundError", machine: "x", message: "missing" }, "x")).toBe(
      'No machine named "x".',
    )
  })
})

describe("machine update", () => {
  test("updates one machine, draining by default", async () => {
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

  test("reports a refusal and fails", async () => {
    const result = await update(
      { name: "gpu", to: "0.3.0" },
      {
        update: () => {
          throw { _tag: "ConflictError", resource: "gpu", message: "gpu's worker did not update: no update source" }
        },
      },
    )
    expect(result.stdout).toEqual([])
    expect(result.stderr).toEqual(["gpu's worker did not update: no update source"])
    expect(result.failed).toBe(true)
  })

  test("needs exactly one of a name and --all", async () => {
    expect(await failure({})).toBe("Pass a machine name, or --all to update every online machine.")
    expect(await failure({ name: "gpu", all: true })).toBe("Pass a machine name or --all, not both.")
  })

  test("--all updates every online machine, notes the rest, and fails when any update fails", async () => {
    const result = await update(
      { all: true },
      {
        lists: [
          [
            online("gpu", "0.1.0"),
            online("cpu", "0.1.0"),
            { id: "laptop", status: { type: "offline" } },
            { id: "fresh", status: { type: "unpaired" } },
            {
              id: "pro",
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
            },
          ],
        ],
        update: (input) => {
          if (input.name === "cpu")
            throw { _tag: "ServiceUnavailableError", service: "cpu", message: "cpu did not answer" }
          return { version: "0.2.0", state: "draining", runningProcesses: 2, activeForwards: 0 }
        },
      },
    )
    expect(result.updates.map((input) => input.name).sort()).toEqual(["cpu", "gpu"])
    expect(result.stdout).toEqual([
      "Skipping laptop: offline.",
      "Skipping fresh: unpaired.",
      "Skipping pro: incompatible, worker speaks protocol 2, this server needs 3; update opencode-worker on that machine.",
      "gpu has worker 0.2.0 ready and restarts once 2 running commands and 0 port forwards finish.",
    ])
    expect(result.stderr).toEqual(["cpu did not answer"])
    expect(result.failed).toBe(true)
  })

  test("--all with no online machine updates nothing", async () => {
    const result = await update({ all: true }, { lists: [[{ id: "laptop", status: { type: "offline" } }]] })
    expect(result.updates).toEqual([])
    expect(result.stdout).toEqual(["Skipping laptop: offline.", "No online machines to update."])
    expect(result.failed).toBe(false)
  })

  test("--wait polls until the machine is back on the new version", async () => {
    const result = await update(
      { name: "gpu", to: "0.3.0", wait: true },
      {
        lists: [[online("gpu", "0.2.0")], [{ id: "gpu", status: { type: "offline" } }], [online("gpu", "0.3.0")]],
        update: () => ({ version: "0.3.0", state: "downloading" }),
      },
    )
    expect(result.lists).toBe(3)
    expect(result.stdout).toEqual(["gpu is downloading worker 0.3.0.", "gpu is online on worker 0.3.0."])
    expect(result.failed).toBe(false)
  })

  test("--wait does not poll for a machine already up to date", async () => {
    const result = await update(
      { name: "gpu", wait: true },
      { lists: [], update: () => ({ version: "0.2.0", state: "up-to-date" }) },
    )
    expect(result.lists).toBe(0)
    expect(result.stdout).toEqual(["gpu already runs worker 0.2.0."])
    expect(result.failed).toBe(false)
  })

  test("--wait times out and fails when the machine does not come back on the version", async () => {
    const result = await update(
      { name: "gpu", to: "0.3.0", wait: true },
      { lists: [[online("gpu", "0.2.0")]], update: () => ({ version: "0.3.0", state: "downloading" }) },
    )
    expect(result.lists).toBe(3)
    expect(result.stderr).toEqual(["Timed out after 0s waiting for gpu to come back on worker 0.3.0; it runs 0.2.0."])
    expect(result.failed).toBe(true)
  })

  test("--wait fails when the machine comes back incompatible", async () => {
    const result = await update(
      { name: "gpu", wait: true },
      {
        lists: [[{ id: "gpu", status: { type: "incompatible", reason: { type: "protocol-error" } } }]],
        update: () => ({ version: "0.3.0", state: "restarting" }),
      },
    )
    expect(result.lists).toBe(1)
    expect(result.stderr).toEqual([
      "gpu came back incompatible: worker sent a first message this server can't read; update opencode-worker on that machine.",
    ])
    expect(result.failed).toBe(true)
  })
})

function online(id: string, version: string): MachineInfo {
  return { id, status: { type: "online", os: "linux", arch: "x64", version } }
}

function input(options: { name?: string; all?: boolean; to?: string; force?: boolean; wait?: boolean }) {
  return {
    name: Option.fromUndefinedOr(options.name),
    all: options.all ?? false,
    to: Option.fromUndefinedOr(options.to),
    force: options.force ?? false,
    wait: options.wait ?? false,
  } satisfies MachineUpdateInput
}

/**
 * Runs `machine update` against a client whose `list` answers each of `lists` in turn, repeating the last, and whose
 * `update` answers with `update`. Polls without sleeping, three times at most.
 */
async function update(
  options: Parameters<typeof input>[0],
  fake: {
    readonly lists?: ReadonlyArray<ReadonlyArray<MachineInfo>>
    readonly update?: (input: ExperimentalMachineUpdateInput) => Omit<MachineUpdateResult, "machine">
  },
) {
  const stdout: Array<string> = []
  const stderr: Array<string> = []
  const updates: Array<ExperimentalMachineUpdateInput> = []
  const lists = fake.lists ?? []
  const calls = { lists: 0 }
  const client = {
    experimental: {
      machine: {
        list: async () => lists[Math.min(calls.lists++, lists.length - 1)] ?? [],
        update: async (request: ExperimentalMachineUpdateInput) => {
          updates.push(request)
          const answer = fake.update?.(request)
          if (!answer) throw new Error("unexpected update")
          return { machine: request.name, ...answer }
        },
      },
    },
  }
  const failed = await Effect.runPromise(
    runMachineUpdate(
      client,
      input(options),
      { stdout: (line) => stdout.push(line), stderr: (line) => stderr.push(line) },
      { interval: Duration.zero, attempts: 3 },
    ),
  )
  return { failed, stdout, stderr, updates, lists: calls.lists }
}

async function failure(options: Parameters<typeof input>[0]) {
  const error = await Effect.runPromise(
    runMachineUpdate(
      { experimental: { machine: { list: async () => [], update: async () => Promise.reject(new Error("unused")) } } },
      input(options),
      { stdout: () => {}, stderr: () => {} },
    ).pipe(Effect.flip),
  )
  return error instanceof Error ? error.message : String(error)
}

async function runMachine(args: ReadonlyArray<string>) {
  const ran: Array<string> = []
  const servers: Array<Option.Option<string>> = []
  const load = (name: string) => async () => ({
    default: () =>
      Effect.gen(function* () {
        ran.push(name)
        servers.push(yield* Effect.serviceOption(Server).pipe(Effect.map(Option.flatten)))
      }),
  })
  const machine = Commands.commands.machine.commands
  await Effect.runPromise(
    Runtime.run(
      Commands,
      [machine.add, machine.list, machine.remove, machine.update].map((node) => ({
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
