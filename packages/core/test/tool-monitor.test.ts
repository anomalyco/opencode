import { describe, expect, test } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { MonitorTool, capMatches, foldLines } from "@opencode/core/tool/plugin/monitor"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolDefinitions, toolIdentity, toolNodeReplacements } from "./lib/tool"

const sessionID = Session.ID.make("ses_monitor_tool_test")

// A scripted command's output and lifecycle, so the watch loop runs without the process daemon.
const script = {
  text: "alpha\nERROR one\nbeta\nERROR two\ngamma\n",
  status: "exited" as const,
}

const it = testEffect(
  Layer.mergeAll(
    AppNodeBuilder.build(LayerNode.group([Tool.node]), [
      ...toolNodeReplacements(),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    ]),
    Layer.mock(
      Shell.Service,
      ({
        create: (input: { command: string; metadata?: Record<string, unknown> }) =>
          Effect.succeed({
            id: "sh_monitor_test",
            status: script.status,
            command: input.command,
            cwd: "/project",
            shell: "bash",
            file: "/tmp/monitor-test.txt",
            metadata: input.metadata ?? {},
            time: { started: 0 },
          }),
        get: () => Effect.succeed({ id: "sh_monitor_test", status: script.status, exit: 0 }),
        output: () =>
          Effect.succeed({
            output: script.text,
            cursor: script.text.length,
            size: script.text.length,
            truncated: false,
          }),
        stop: () => Effect.succeed({}),
      }) as unknown as Shell.Interface,
    ),
    Layer.mock(
      Job.Service,
      ({
        start: (input: { id: string; run: Effect.Effect<string, unknown, never> }) =>
          input.run.pipe(Effect.map((output) => ({ id: input.id, status: "completed" as const, output }))),
      }) as unknown as Job.Interface,
    ),
    Layer.mock(
      Session.Service,
      { synthetic: () => Effect.succeed(undefined) } as unknown as Session.Interface,
    ),
    Layer.mock(
      ToolOutput.Service,
      ({
        truncate: (result: unknown) => Effect.succeed(result),
        save: (_bytes: Uint8Array, extension: string) => Effect.succeed(`/tmp/monitor-test${extension}`),
        cleanup: () => Effect.void,
      }) as unknown as ToolOutput.Interface,
    ),
  ),
)

const setup = () =>
  Effect.gen(function* () {
    yield* registerToolPlugin(MonitorTool.Plugin, { event: { subscribe: () => Stream.never } }).pipe(
      Effect.provide(permissionLayer({ assert: () => Effect.void })),
    )
    return yield* Tool.Service
  })

const call = (registry: Tool.Interface, input: Record<string, unknown>) =>
  executeTool(registry, {
    sessionID,
    ...toolIdentity,
    call: { type: "tool-call", id: "call_monitor", name: "monitor", input },
  })

describe("foldLines", () => {
  test("keeps a trailing partial line buffered and filters complete lines", () => {
    const matched: Array<string> = []
    const partial = foldLines("", "ERROR one\ndone\nERR", /ERROR/, matched)
    expect(matched).toEqual(["ERROR one"])
    expect(partial).toBe("ERR")
    const rest = foldLines(partial, "OR two\n", /ERROR/, matched)
    expect(matched).toEqual(["ERROR one", "ERROR two"])
    expect(rest).toBe("")
  })

  test("without a filter every complete line matches", () => {
    const matched: Array<string> = []
    foldLines("", "a\nb\n", undefined, matched)
    expect(matched).toEqual(["a", "b"])
  })
})

describe("capMatches", () => {
  test("passes small results through", () => {
    expect(capMatches(["a", "b"])).toEqual({ text: "a\nb", over: false })
  })

  test("caps by line count and by bytes", () => {
    const lines = Array.from({ length: 500 }, (_, index) => `line ${index}`)
    const capped = capMatches(lines)
    expect(capped.over).toBe(true)
    expect(capped.text.split("\n").length).toBeLessThanOrEqual(200)
    const wide = capMatches([`x`.repeat(20_000), `y`.repeat(20_000)])
    expect(wide.over).toBe(true)
    expect(wide.text.length).toBeLessThanOrEqual(16 * 1024)
  })
})

describe("MonitorTool", () => {
  it.effect("registers monitor on the native tool list", () =>
    Effect.gen(function* () {
      const registered = yield* toolDefinitions(yield* setup()).pipe(
        Effect.map((definitions) => definitions.map((definition) => definition.name)),
      )
      expect(registered).toContain("monitor")
    }),
  )

  it.effect("watches the command and reports the job it started", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const result = yield* call(registry, { command: "noisy-build", filter: "ERROR" })
      expect(result.status).toBe("completed")
      expect(result.output).toContain("Watching `noisy-build` as job sh_monitor_test")
      expect(result.output).toContain("cancel")
    }),
  )

  it.effect("fails on an invalid filter expression", () =>
    Effect.gen(function* () {
      const registry = yield* setup()
      const result = yield* call(registry, { command: "noisy-build", filter: "(" })
      expect(result.status).toBe("error")
    }),
  )
})