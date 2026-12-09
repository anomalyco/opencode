import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Permission } from "@opencode/core/permission"
import { Flag } from "@opencode/core/flag"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Image } from "@opencode/core/image"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { State } from "@opencode/core/state"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Tool } from "@opencode/core/tool"
import { durable, type Info } from "@opencode/schema/tool"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { codeModeListings, executeTool, toolDefinitions, toolNodeReplacements } from "./lib/tool"
import {
  Cause,
  Deferred,
  Effect,
  Exit,
  Fiber,
  Layer,
  Logger,
  Option,
  Schema,
  SchemaGetter,
  SchemaIssue,
  Scope,
  Stream,
} from "effect"
import { z } from "zod"
import { testEffect } from "./lib/effect"
import { codeModeServices } from "./fixture/codemode"

const imageStore = Layer.mock(Image.Service, {
  normalize: (resource, content) => {
    if (resource === "corrupt.png") return Effect.fail(new Image.DecodeError({ resource }))
    if (resource === "passthrough.png") return Effect.succeed(content)
    if (resource === "unavailable.png") return Effect.fail(new Image.ResizerUnavailableError())
    if (resource === "too-large.png")
      return Effect.fail(
        new Image.SizeError({
          resource,
          width: 9_000,
          height: 9_000,
          bytes: content.content.length,
          maxWidth: 2_000,
          maxHeight: 2_000,
          maxBytes: 5,
        }),
      )
    return Effect.succeed({
      ...content,
      content: Buffer.from(`${Buffer.from(content.content, "base64").toString()} normalized`).toString("base64"),
      mime: "image/jpeg",
    })
  },
})
// A suspend whose save fails continues its run here instead of detaching it, so a test can observe the re-run of a
// call an idempotent Code Mode program made without a snapshot store.
const unsavedSnapshots: CodeModeSnapshots.Interface = {
  ...CodeModeSnapshots.memory(),
  write: (runID) => Effect.fail(new CodeModeSnapshots.WriteError({ runID, cause: new Error("disk full") })),
}
const registryLayer = AppNodeBuilder.build(
  LayerNode.group([Tool.node, PluginHooks.node, Bus.node, CodeModeSnapshotFile.node]),
  [
    ...toolNodeReplacements(),
    Image.node.replace(imageStore),
    CodeModeSnapshotFile.node.replace(Layer.succeed(CodeModeSnapshots.Service, unsavedSnapshots)),
  ],
)
const it = testEffect(registryLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, undefined))))
// full_codemode runs the execute call as a durable tool, which publishes the run ID a test needs to suspend it.
const full = testEffect(registryLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "full_codemode"))))
const identity = {
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_registry"),
}
const sessionID = Session.ID.make("ses_registry")
const call = (name: string, id = `call-${name}`): Parameters<Tool.Snapshot["execute"]>[0] => ({
  sessionID,
  ...identity,
  call: { type: "tool-call", id, name, input: { text: name } },
})

const make = (): Info => ({
  name: "echo",
  description: "Echo text",
  input: Schema.Struct({ text: Schema.String }),
  output: Schema.Struct({ text: Schema.String }),
  execute: ({ text }) => Effect.succeed({ output: { text }, content: text }),
})

const constant = (text: string): Info => ({
  name: "constant",
  description: "Return text",
  input: Schema.Struct({ text: Schema.String }),
  output: Schema.Struct({ text: Schema.String }),
  execute: () => Effect.succeed({ output: { text }, content: text }),
})

const transform = (service: Tool.Interface, tools: Readonly<Record<string, Info>>, options?: Tool.Options) =>
  service.transform((editor) =>
    Object.entries(tools).forEach(([name, tool]) => editor.add({ ...tool, name, options: options ?? tool.options })),
  )

describe("Code Mode path and Bun", () => {
  const types = Effect.fnUntraced(function* (full: boolean) {
    const tools = yield* Tool.Service
    const snapshot = yield* tools.snapshot(undefined, {
      mode: { full, agents: false },
      services: codeModeServices("/session/dir"),
    })
    const result = yield* snapshot.execute({
      ...call("execute"),
      call: {
        type: "tool-call",
        id: "call-globals",
        name: "execute",
        input: { code: `return [typeof path, typeof Bun]` },
      },
    })
    return JSON.parse(result.output.output)
  })

  it.effect("are not available without full_codemode", () =>
    Effect.gen(function* () {
      expect(yield* types(false)).toEqual(["undefined", "undefined"])
    }),
  )

  it.effect("are available with full_codemode", () =>
    Effect.gen(function* () {
      expect(yield* types(true)).toEqual(["object", "object"])
    }),
  )
})

describe("Tool", () => {
  it.effect("reads the current editor tools by effective name", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make() }, { namespace: "acme", codemode: false })
      yield* service.transform((editor) => {
        expect(editor.list().map((tool) => tool.id)).toEqual(["acme_echo"])
        expect(editor.get("acme_echo")?.id).toBe("acme_echo")
        expect(editor.get("acme_echo")?.name).toBe("echo")
        expect(editor.get("missing")).toBeUndefined()
      })
    }),
  )

  it.effect("replays mutations on refreshed sources and restores tools on disposal and scope cleanup", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      let text = "original"
      const source = yield* Scope.make()
      yield* service
        .transform((editor) => {
          editor.add({ ...constant(text), name: "echo", options: { namespace: "acme", codemode: false } })
          editor.add({ ...make(), name: "hidden" })
        })
        .pipe(Scope.provide(source))
      const original = yield* service.snapshot()
      const update = yield* service.transform((editor) => {
        editor.update("missing", () => {
          throw new Error("must not create a tool")
        })
        editor.remove("missing")
        editor.update("acme_echo", (tool) => {
          const execute = tool.execute
          tool.description = "Updated"
          tool.execute = (input, context) =>
            execute(input, context).pipe(
              Effect.map((result) => ({ ...result, output: { text: `${result.output.text} updated` } })),
            )
        })
      })
      const scope = yield* Scope.make()
      yield* service.transform((editor) => editor.remove("hidden")).pipe(Scope.provide(scope))
      expect((yield* service.snapshot()).codeModeCatalog?.tools).toEqual([])
      expect((yield* executeTool(service, call("acme_echo"))).output).toEqual({ text: "original updated" })

      text = "refreshed"
      yield* service.reload()
      const refreshed = yield* service.snapshot()
      expect(refreshed.definitions[0]?.description).toBe("Updated")
      expect(refreshed.codeModeCatalog?.tools).toEqual([])
      expect((yield* refreshed.execute(call("acme_echo"))).output).toEqual({ text: "refreshed updated" })
      expect((yield* original.execute(call("acme_echo"))).output).toEqual({ text: "original" })

      yield* update.dispose
      yield* update.dispose
      expect((yield* executeTool(service, call("acme_echo"))).output).toEqual({ text: "refreshed" })
      yield* Scope.close(scope, Exit.void)
      expect(codeModeListings((yield* service.snapshot()).codeModeCatalog!).map((tool) => tool.path)).toEqual([
        "hidden",
      ])

      yield* service.transform((editor) =>
        editor.update("acme_echo", (tool) => {
          tool.description = "Updated again"
        }),
      )
      yield* Scope.close(source, Exit.void)
      expect((yield* service.snapshot()).definitions.map((tool) => tool.name)).toEqual(["execute"])
    }),
  )

  it.effect("updates schemas and executors without renaming tools and applies removal in order", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.add({ ...make(), options: { namespace: "acme.tools", codemode: false } })
        editor.add({ ...make(), name: "removed", options: { codemode: false } })
        editor.remove("removed")
        editor.update("removed", () => {
          throw new Error("must not resurrect a tool")
        })
        editor.remove("acme_tools_echo")
        editor.add({ ...make(), options: { namespace: "acme.tools", codemode: false } })
        editor.update("acme_tools_echo", (tool) => {
          tool.name = "renamed"
          tool.options = { namespace: "other", codemode: false }
          tool.input = Schema.Struct({ value: Schema.Finite })
          tool.output = Schema.Finite
          tool.execute = ({ value }) => Effect.succeed({ output: value + 1 })
        })
      })
      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["acme_tools_echo", "execute"])
      expect(snapshot.definitions[0]?.inputSchema.properties).toEqual({ value: { type: "number" } })
      expect(
        (yield* snapshot.execute({
          ...call("acme_tools_echo"),
          call: {
            type: "tool-call",
            id: "updated",
            name: "acme_tools_echo",
            input: { value: 2 },
          },
        })).output,
      ).toBe(3)
      expect(yield* snapshot.execute(call("acme_tools_echo")).pipe(Effect.flip)).toBeInstanceOf(Tool.Error)
    }),
  )

  it.effect("converts schemas at registration and reuses them in every snapshot", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      let builds = 0
      const portable = {
        "~standard": {
          version: 1,
          vendor: "test",
          validate: (value: unknown) => ({ value }),
          jsonSchema: {
            input: () => {
              builds++
              return { type: "object", properties: { text: { type: "string" } } }
            },
            output: () => ({ type: "string" }),
          },
        },
      } as const
      yield* transform(service, { portable: { ...make(), input: portable } }, { codemode: false })
      const registered = builds

      const first = yield* service.snapshot()
      const second = yield* service.snapshot()

      expect(builds).toBe(registered)
      expect(second.definitions).toHaveLength(2)
      second.definitions.forEach((item, index) => expect(item).toBe(first.definitions[index]))
    }),
  )

  it.effect("skips invalid updates without dropping the existing definition", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make() }, { codemode: false })
      yield* service.transform((editor) =>
        editor.update("echo", (tool) => {
          Object.assign(tool, { description: undefined })
        }),
      )
      expect((yield* service.snapshot()).definitions[0]?.description).toBe("Echo text")
      expect((yield* executeTool(service, call("echo"))).output).toEqual({ text: "echo" })
    }),
  )

  it.effect("replays empty sources on reload and keeps advertised snapshots", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      let source: Info[] = []
      yield* service.transform((editor) => source.forEach((tool) => editor.add(tool)))
      expect((yield* service.snapshot()).definitions.map((tool) => tool.name)).toEqual(["execute"])

      const tool = { ...constant("first"), name: "echo", options: { codemode: false } }
      source = [tool]
      yield* service.reload()
      const advertised = yield* service.snapshot()
      expect((yield* advertised.execute(call("echo"))).output).toEqual({ text: "first" })

      tool.execute = constant("second").execute
      expect((yield* advertised.execute(call("echo"))).output).toEqual({ text: "first" })
      yield* service.reload()
      expect((yield* executeTool(service, call("echo"))).output).toEqual({ text: "second" })
      expect((yield* advertised.execute(call("echo"))).output).toEqual({ text: "first" })

      source = []
      yield* service.reload()
      expect((yield* service.snapshot()).definitions.map((tool) => tool.name)).toEqual(["execute"])
      expect((yield* advertised.execute(call("echo"))).output).toEqual({ text: "first" })
    }),
  )

  it.effect("disposes overlays once and replays remaining transforms in order", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const runs: string[] = []
      yield* service.transform((editor) => {
        runs.push("base")
        editor.add({ ...constant("base"), name: "echo", options: { codemode: false } })
      })
      const scope = yield* Scope.make()
      const overlay = yield* service
        .transform((editor) => {
          runs.push("overlay")
          editor.add({ ...constant("overlay"), name: "echo", options: { codemode: false } })
        })
        .pipe(Scope.provide(scope))
      // Each registration outside a batch notifies immediately, and every rebuild replays all transforms.
      expect(runs).toEqual(["base", "base", "overlay"])
      expect((yield* executeTool(service, call("echo"))).output).toEqual({ text: "overlay" })

      yield* overlay.dispose
      expect(runs).toEqual(["base", "base", "overlay", "base"])
      expect((yield* executeTool(service, call("echo"))).output).toEqual({ text: "base" })
      yield* overlay.dispose
      yield* Scope.close(scope, Exit.void)
      expect(runs).toEqual(["base", "base", "overlay", "base"])
    }),
  )

  it.effect("reads pending tools inside a batch and suppresses terminal teardown replay", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const runs: string[] = []
      const scope = yield* Scope.make()
      yield* State.batch(
        Effect.gen(function* () {
          yield* service.transform((editor) => {
            runs.push("base")
            editor.add({ ...constant("base"), name: "echo", options: { codemode: false } })
          })
          yield* service.transform((editor) => {
            runs.push("overlay")
            editor.add({ ...constant("overlay"), name: "echo", options: { codemode: false } })
          })
          expect(runs).toEqual([])
          expect((yield* service.snapshot()).definitions.map((tool) => tool.name)).toEqual(["echo", "execute"])
          expect(runs).toEqual(["base", "overlay"])
        }).pipe(Scope.provide(scope)),
      )

      expect(runs).toEqual(["base", "overlay"])
      expect((yield* executeTool(service, call("echo"))).output).toEqual({ text: "overlay" })
      yield* State.shutdown(Scope.close(scope, Exit.void))
      expect(runs).toEqual(["base", "overlay"])
    }),
  )

  it.effect("uses the last valid addition on replay and restores earlier transforms on disposal", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo_tool: constant("base") }, { codemode: false })
      let source = [{ ...constant("overlay"), name: "echo.tool", options: { codemode: false } }]
      const registration = yield* service.transform((editor) => source.forEach((tool) => editor.add(tool)))
      expect((yield* executeTool(service, call("echo_tool"))).output).toEqual({ text: "overlay" })

      source = [...source, { ...constant("collision"), name: "echo_tool", options: { codemode: false } }]
      yield* service.reload()
      expect((yield* executeTool(service, call("echo_tool"))).output).toEqual({ text: "collision" })

      yield* registration.dispose
      expect((yield* executeTool(service, call("echo_tool"))).output).toEqual({ text: "base" })
      yield* service.transform((editor) => source.forEach((tool) => editor.add(tool)))

      source = [{ ...constant("invalid"), name: "", options: { codemode: false } }]
      yield* service.reload()
      expect((yield* executeTool(service, call("echo_tool"))).output).toEqual({ text: "base" })
    }),
  )

  it.effect("logs and skips invalid dotted namespaces", () => {
    const output: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => {
      output.push(entry.message)
    })
    return Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make() }, { namespace: "slack..admin" })

      expect(output).toEqual([
        [
          "Skipping invalid tool registration",
          { name: "echo", namespace: "slack..admin", error: 'Invalid tool namespace: "slack..admin"' },
        ],
      ])
      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["execute"])
      expect(snapshot.codeModeCatalog?.tools).toEqual([])
    }).pipe(Effect.provide(Logger.layer([logger])))
  })

  it.effect("skips invalid and reserved names while letting the last normalized name win", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          before: make(),
          "": make(),
          "echo.tool": constant("first"),
          echo_tool: constant("last"),
          execute: make(),
          after: make(),
        },
        { codemode: false },
      )
      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["after", "before", "echo_tool", "execute"])
      expect((yield* snapshot.execute(call("before"))).output).toEqual({ text: "before" })
      expect((yield* snapshot.execute(call("after"))).output).toEqual({ text: "after" })
      expect((yield* snapshot.execute(call("echo_tool"))).output).toEqual({ text: "last" })
      expect(snapshot.codeModeCatalog?.tools).toEqual([])
    }),
  )

  it.effect("executes native tools without requiring letter-leading names or namespace segments", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        { "2d_get_scene": make(), "123": make(), _lookup: make(), "-lookup": make() },
        { codemode: false },
      )
      yield* transform(service, { "2d_get_scene": make() }, { namespace: "123._private.-tools", codemode: false })

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual([
        "-lookup",
        "123",
        "123__private_-tools_2d_get_scene",
        "2d_get_scene",
        "_lookup",
        "execute",
      ])
      for (const name of ["2d_get_scene", "123", "_lookup", "-lookup", "123__private_-tools_2d_get_scene"]) {
        expect((yield* snapshot.execute(call(name))).output).toEqual({ text: name })
      }
    }),
  )

  it.effect("executes Code Mode tools without requiring letter-leading names or namespace segments", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { "2d_get_scene": make(), "123": make(), _lookup: make(), "-lookup": make() })
      yield* transform(service, { "2d_get_scene": make() }, { namespace: "123._private.-tools", codemode: true })

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["execute"])
      expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual([
        "-lookup",
        "123",
        "123._private.-tools.2d_get_scene",
        "2d_get_scene",
        "_lookup",
      ])
      const result = yield* snapshot.execute({
        ...call("execute"),
        call: {
          type: "tool-call",
          id: "call-nonletter-names",
          name: "execute",
          input: {
            code: `const results = await Promise.all([
              tools["2d_get_scene"]({ text: "digit" }),
              tools["123"]({ text: "numeric" }),
              tools._lookup({ text: "underscore" }),
              tools["-lookup"]({ text: "hyphen" }),
              tools["123"]._private["-tools"]["2d_get_scene"]({ text: "namespaced" }),
            ]); return results.map(result => result.text).join(",");`,
          },
        },
      })
      expect(result.content).toEqual([{ type: "text", text: "digit,numeric,underscore,hyphen,namespaced" }])
    }),
  )

  it.effect("keeps healthy tools when another namespace is invalid", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.namespace({ name: "invalid..namespace", description: "Invalid" })
        editor.add({ ...make(), name: "first", options: { codemode: false } })
        editor.add({ ...make(), name: "second", options: { namespace: "invalid..namespace", codemode: false } })
        editor.add({ ...make(), name: "second", options: { namespace: "invalid__namespace" } })
      })

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["first", "execute"])
      expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual([
        "invalid__namespace.second",
      ])
    }),
  )

  it.effect("keeps namespace descriptions beside catalog tools", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.namespace({ name: "registry", description: "Package publishing and discovery" })
        editor.namespace({ name: "registry.search", description: "Pricing operations" })
        editor.add({ ...make(), name: "plain", options: { namespace: "legacy" } })
        editor.add({ ...make(), name: "direct", options: { namespace: "registry", codemode: false } })
        editor.add({ ...make(), name: "search", description: "Search packages", options: { namespace: "registry" } })
        editor.add({ ...make(), name: "sales", description: "Read sales", options: { namespace: "registry.search" } })
      })

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["registry_direct", "execute"])
      expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual([
        "legacy.plain",
        "registry.search",
        "registry.search.sales",
      ])
      expect(snapshot.codeModeCatalog?.tools).toEqual([
        {
          type: "namespace",
          name: "legacy",
          tools: [expect.objectContaining({ type: "tool", name: "plain" })],
        },
        {
          type: "namespace",
          name: "registry",
          description: "Package publishing and discovery",
          tools: [
            expect.objectContaining({ type: "tool", name: "search" }),
            {
              type: "namespace",
              name: "search",
              description: "Pricing operations",
              tools: [expect.objectContaining({ type: "tool", name: "sales" })],
            },
          ],
        },
      ])
      const result = yield* snapshot.execute({
        ...call("execute"),
        call: {
          type: "tool-call",
          id: "namespace-search",
          name: "execute",
          input: { code: 'return search({ query: "pricing operations" })' },
        },
      })
      expect(result.output).toMatchObject({ output: expect.stringContaining("tools.registry.search") })
      const callable = yield* snapshot.execute({
        ...call("execute"),
        call: {
          type: "tool-call",
          id: "callable-namespace",
          name: "execute",
          input: {
            code: `return await Promise.all([
              tools.registry.search({ text: "search" }),
              tools.registry.search.sales({ text: "sales" }),
            ])`,
          },
        },
      })
      expect(callable.output).toMatchObject({
        output: expect.stringContaining('"text":"sales"'),
        toolCalls: [
          { tool: "registry.search", status: "completed" },
          { tool: "registry.search.sales", status: "completed" },
        ],
      })
    }),
  )

  it.effect("retains namespace descriptions in executable snapshots after appended transforms", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.namespace({ name: "acme", description: "Archival operations" })
        editor.add({ ...make(), options: { namespace: "acme" } })
      })
      const advertised = yield* service.snapshot()

      yield* service.transform((editor) => {
        editor.namespace({ name: "acme", description: "Billing operations" })
      })
      const current = yield* service.snapshot()
      expect(advertised.codeModeCatalog?.tools).toMatchObject([{ name: "acme", description: "Archival operations" }])
      expect(current.codeModeCatalog?.tools).toMatchObject([{ name: "acme", description: "Billing operations" }])

      const search = (snapshot: Tool.Snapshot, query: string) =>
        snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: `namespace-${query}`,
            name: "execute",
            input: {
              code: `return search({ query: ${JSON.stringify(query)} }).items.map(item => item.path).join(",")`,
            },
          },
        })
      expect((yield* search(advertised, "archival")).output).toMatchObject({ output: "tools.acme.echo" })
      expect((yield* search(advertised, "billing")).output).toMatchObject({ output: "" })
      expect((yield* search(current, "archival")).output).toMatchObject({ output: "" })
      expect((yield* search(current, "billing")).output).toMatchObject({ output: "tools.acme.echo" })
    }),
  )

  it.effect("preserves a top-level tool that also has child tools", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.namespace({ name: "pricing", description: "Pricing operations" })
        editor.add({ ...make(), name: "pricing" })
        editor.add({ ...make(), name: "sales", options: { namespace: "pricing" } })
      })

      const snapshot = yield* service.snapshot()
      expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual(["pricing", "pricing.sales"])
      const result = yield* snapshot.execute({
        ...call("execute"),
        call: {
          type: "tool-call",
          id: "top-level-callable",
          name: "execute",
          input: {
            code: `return await Promise.all([
              tools.pricing({ text: "pricing" }),
              tools.pricing.sales({ text: "sales" }),
            ])`,
          },
        },
      })
      expect(result.output).toMatchObject({ output: expect.stringContaining('"text":"sales"') })
    }),
  )

  it.effect("runs a call to a Code Mode tool's path or registry ID as a Code Mode call", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make(), "kebab-echo": make() }, { namespace: "acme.tools" })
      yield* transform(service, {
        fails: { ...make(), execute: () => Effect.fail(new Tool.Error({ message: "boom" })) },
      })
      const snapshot = yield* service.snapshot()
      for (const name of ["acme.tools.echo", "acme_tools_echo", "acme.tools.kebab-echo"]) {
        const result = yield* snapshot.execute(call(name))
        expect(result.output).toEqual({ text: name })
      }
      expect((yield* snapshot.execute(call("fails")).pipe(Effect.flip)).message).toContain("boom")
      // In a session drain it can move to the background, like an execute program, without execute's options.
      const handoffs: Array<CodeModeJob.Options | undefined> = []
      const handed = yield* snapshot
        .execute(call("acme.tools.echo"))
        .pipe(
          Effect.provideService(CodeModeJob.Current, (context, run, options) =>
            Effect.sync(() => handoffs.push(options)).pipe(Effect.andThen(run(context))),
          ),
        )
      expect(handed.output).toEqual({ text: "acme.tools.echo" })
      expect(handoffs).toEqual([undefined])
      // Not without execute, and not for a tool this request doesn't offer.
      const withoutExecute = new Map(
        snapshot.definitions.flatMap((definition) =>
          definition.name === "execute" ? [] : [[definition.name, definition] as const],
        ),
      )
      expect(
        (yield* snapshot.execute({ ...call("acme.tools.echo"), definitions: withoutExecute }).pipe(Effect.flip))
          .message,
      ).toContain('No tool named "acme.tools.echo"')
      const denied = yield* service.snapshot(
        Permission.Policy.fromRules([{ action: "acme_tools_echo", resource: "*", effect: "deny" }]),
      )
      expect((yield* denied.execute(call("acme.tools.echo")).pipe(Effect.flip)).message).toContain(
        'No tool named "acme.tools.echo"',
      )
    }),
  )

  it.effect("logs invalid tool definitions without dropping healthy tools", () => {
    const output: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => {
      output.push(entry.message)
    })
    return Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) => {
        editor.add({ ...make(), name: "healthy", options: { codemode: false } })
        editor.add({
          name: "phone_type",
          input: Schema.Struct({}),
          execute: () => Effect.succeed({ content: "ok" }),
          options: { codemode: false },
        } as unknown as Info)
        editor.add({ ...make(), name: "boolean_input", input: true, options: { codemode: false } } as unknown as Info)
        editor.add({
          ...make(),
          name: "durable_idempotent",
          output: undefined,
          options: { codemode: { idempotent: true } },
          execute: durable({
            start: ({ text }: { text: string }) => Effect.succeed({ text }),
            wait: (data) => Effect.succeed({ content: data.text }),
            cancel: () => Effect.void,
          }),
        })
        editor.add({ ...make(), name: "codemode" })
      })

      expect(output).toEqual([
        [
          "Skipping invalid tool registration",
          {
            name: "phone_type",
            namespace: undefined,
            error: expect.stringContaining('Expected string\n  at ["description"]'),
          },
        ],
        [
          "Skipping invalid tool registration",
          {
            name: "boolean_input",
            namespace: undefined,
            error: "Invalid tool definition boolean_input: input must be a schema",
          },
        ],
        [
          "Skipping invalid tool registration",
          {
            name: "durable_idempotent",
            namespace: undefined,
            error: "Invalid tool definition durable_idempotent: a durable execute can't also be idempotent",
          },
        ],
      ])
      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["healthy", "execute"])
      expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual(["codemode"])
      expect((yield* snapshot.execute(call("phone_type")).pipe(Effect.flip)).message).toBe(
        'No tool named "phone_type" is currently available. Please use a tool from the available tool list.',
      )
    }).pipe(Effect.provide(Logger.layer([logger])))
  })

  it.effect("skipped registrations leave existing tools and scoped cleanup intact", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: constant("original") }, { codemode: false })
      yield* Effect.scoped(
        Effect.gen(function* () {
          yield* service.transform((editor) => {
            editor.add({ ...constant("invalid"), name: "echo", description: undefined } as unknown as Info)
            editor.add({ ...make(), name: "temporary", options: { codemode: false } })
          })
          const snapshot = yield* service.snapshot()
          expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["echo", "temporary", "execute"])
          expect((yield* snapshot.execute(call("echo"))).output).toEqual({ text: "original" })
        }),
      )
      expect((yield* service.snapshot()).definitions.map((tool) => tool.name)).toEqual(["echo", "execute"])
    }),
  )

  it.effect("canonicalizes effective definitions and keeps Code Mode last", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const tool = make()
      const capture = (tools: ReadonlyArray<Info>) =>
        Effect.scoped(
          Effect.gen(function* () {
            yield* service.transform((editor) => tools.forEach(editor.add))
            return (yield* service.snapshot()).definitions
          }),
        )
      const first = yield* capture([
        { ...tool, name: "zeta", options: { codemode: false } },
        { ...tool, name: "alpha", options: { codemode: false } },
        { ...tool, name: "beta", options: { namespace: "alpha", codemode: false } },
        { ...tool, name: "echo" },
      ])
      const second = yield* capture([
        { ...tool, name: "echo" },
        { ...tool, name: "beta", options: { namespace: "alpha", codemode: false } },
        { ...tool, name: "alpha", options: { codemode: false } },
        { ...tool, name: "zeta", options: { codemode: false } },
      ])

      expect(first).toEqual(second)
      expect(first.map((definition) => definition.name)).toEqual(["alpha", "alpha_beta", "zeta", "execute"])
    }),
  )

  it.effect("snapshots external tools with missing input schemas", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* service.transform((editor) =>
        editor.add({
          ...make(),
          input: undefined,
        } as unknown as Info),
      )
      yield* service.transform((editor) =>
        editor.add({ ...make(), name: "direct", input: null, options: { codemode: false } } as unknown as Info),
      )

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["direct", "execute"])
      expect(codeModeListings(snapshot.codeModeCatalog!)[0]?.line).toContain("tools.echo")
      expect((yield* snapshot.execute(call("direct"))).output).toEqual({ text: "direct" })
    }),
  )

  it.effect("keeps execute available without Code Mode tools unless explicitly denied", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service

      const available = yield* service.snapshot()
      expect(available.definitions.map((tool) => tool.name)).toEqual(["execute"])
      expect(available.codeModeCatalog?.tools).toEqual([])

      const denied = yield* service.snapshot(
        Permission.Policy.fromRules([{ action: "execute", resource: "*", effect: "deny" }]),
      )
      expect(denied.definitions).toEqual([])
      expect(denied.codeModeCatalog).toBeUndefined()
    }),
  )

  it.effect(
    "places tools with options.codemode overrides in Code Mode by default, honors direct policy demotion, and resolves pinned",
    () =>
      Effect.gen(function* () {
        type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false

        const service = yield* Tool.Service
        const hooks = yield* PluginHooks.Service
        const hooked: Array<{ phase: string; tool: string; codemode: boolean; override: boolean }> = []
        yield* hooks.register("tool", "execute.before", (event) =>
          Effect.sync(() => {
            hooked.push({
              phase: "before",
              tool: event.tool,
              codemode: event.codemode,
              override: typeof event.info?.options?.codemode === "object",
            })
          }),
        )
        yield* hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => {
            hooked.push({
              phase: "after",
              tool: event.tool,
              codemode: event.codemode,
              override: typeof event.info?.options?.codemode === "object",
            })
          }),
        )
        const directInput = Schema.Struct({ command: Schema.String, background: Schema.optionalKey(Schema.Boolean) })
        const codemodeInput = Schema.Struct({ command: Schema.String })
        const codemodeOutput = Schema.Struct({ summary: Schema.String })
        yield* service.transform((editor) => {
          editor.add({
            name: "shell",
            description: "Direct shell",
            input: directInput,
            output: Schema.String,
            options: {
              codemode: {
                pinned: true,
                description: "Code Mode shell",
                input: codemodeInput,
                output: codemodeOutput,
              },
            },
            execute: (input, context) => {
              const _inputExact: Equal<
                typeof input,
                { readonly command: string; readonly background?: boolean } | { readonly command: string }
              > = true
              const background = "background" in input ? input.background : undefined
              const _backgroundOptional: Equal<typeof background, boolean | undefined> = true
              void _inputExact
              void _backgroundOptional
              const summary = `${input.command}:${"background" in input ? String(input.background) : "omitted"}:${String(Boolean(context.codemode))}`
              return Effect.succeed({ output: context.codemode ? { summary } : summary })
            },
          })
          editor.add({
            name: "glob",
            description: "Find files",
            input: Schema.Struct({ pattern: Schema.String }),
            output: Schema.String,
            options: { codemode: false },
            execute: (input) => {
              const _unchanged: Equal<typeof input, { readonly pattern: string }> = true
              void _unchanged
              return Effect.succeed({ output: input.pattern })
            },
          })
          editor.add({ ...make(), name: "mcp_search" })
          editor.add({ ...make(), name: "legacy_pin", options: { pinned: true } })
          editor.add({ ...make(), name: "unpinned_override", options: { codemode: { pinned: false }, pinned: true } })
        })

        const listed = (yield* service.list()).find((tool) => tool.id === "shell")
        expect(listed?.description).toBe("Direct shell")
        expect(typeof listed?.options?.codemode).toBe("object")

        // An override object places the tool in Code Mode by default; codemode: false stays direct.
        const defaultSnap = yield* service.snapshot()
        expect(defaultSnap.definitions.map((tool) => tool.name)).toEqual(["glob", "execute"])
        const listings = codeModeListings(defaultSnap.codeModeCatalog!)
        expect(listings.map((tool) => tool.path)).toEqual(["legacy_pin", "mcp_search", "shell", "unpinned_override"])
        const shellListing = listings.find((tool) => tool.path === "shell")!
        expect(shellListing.line).toContain("Code Mode shell")
        expect(shellListing.line).not.toContain("background")
        expect(defaultSnap.codeModeCatalog?.tools.find((tool) => tool.name === "shell")).toMatchObject({ pinned: true })
        expect(defaultSnap.codeModeCatalog?.tools.find((tool) => tool.name === "legacy_pin")).toMatchObject({
          pinned: true,
        })
        expect(defaultSnap.codeModeCatalog?.tools.find((tool) => tool.name === "unpinned_override")).toMatchObject({
          pinned: false,
        })

        // Decodes and encodes Code Mode calls with the Code Mode override schemas and passes context.codemode = true.
        const executed = yield* defaultSnap.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-cm-shell",
            name: "execute",
            input: { code: 'return await tools.shell({ command: "ls", background: true })' },
          },
        })
        expect(executed.output).toMatchObject({ output: JSON.stringify({ summary: "ls:omitted:true" }) })
        expect(
          yield* service.check({
            code: 'return await tools.shell({ command: "build", background: true })',
            tools: ["shell"],
            bindings: {},
            policy: Permission.Policy.empty,
            limits: {},
            context: { sessionID, ...identity, progress: () => Effect.void },
          }),
        ).toMatchObject({ ok: true, value: { summary: "build:omitted:true" } })
        expect(
          yield* service.check({
            code: 'return await tools.glob({ pattern: "*" })',
            tools: ["glob"],
            bindings: {},
            policy: Permission.Policy.empty,
            limits: {},
            context: { sessionID, ...identity, progress: () => Effect.void },
          }),
        ).toMatchObject({ ok: false, error: { kind: "UnknownTool" } })

        // Policy `direct` keeps a Code Mode tool on the direct list with its direct description and schemas.
        const demotePolicy = { hidden: new Set(["glob"]), direct: new Set(["shell"]) }
        const demoted = yield* service.snapshot(undefined, { tools: demotePolicy })
        expect(demoted.definitions.map((tool) => tool.name)).toEqual(["shell", "execute"])
        expect(demoted.definitions.find((tool) => tool.name === "shell")?.description).toBe("Direct shell")
        expect(demoted.definitions.find((tool) => tool.name === "shell")?.inputSchema.properties).toHaveProperty(
          "background",
        )
        expect(
          (yield* demoted.execute({
            ...call("shell"),
            call: {
              type: "tool-call",
              id: "call-direct-shell",
              name: "shell",
              input: { command: "ls", background: true },
            },
          })).output,
        ).toBe("ls:true:false")

        // When execute is denied, Code Mode tools fall back to their direct form while hidden tools stay hidden.
        const denied = yield* service.snapshot(
          Permission.Policy.fromRules([{ action: "execute", resource: "*", effect: "deny" }]),
          {
            tools: { hidden: new Set(["glob"]) },
          },
        )
        expect(denied.codeModeCatalog).toBeUndefined()
        expect(denied.definitions.map((tool) => tool.name)).toEqual([
          "legacy_pin",
          "mcp_search",
          "shell",
          "unpinned_override",
        ])
        expect(denied.definitions.find((tool) => tool.name === "shell")?.description).toBe("Direct shell")
        expect(denied.definitions.find((tool) => tool.name === "shell")?.inputSchema.properties).toHaveProperty(
          "background",
        )

        // Plugin edits to tool.description only change the direct form; options.codemode stays intact.
        yield* service.transform((editor) => {
          expect(editor.get("shell")?.description).toBe("Direct shell")
          editor.update("shell", (tool) => {
            tool.description = "Edited direct shell"
          })
        })
        expect(
          (yield* service.snapshot(undefined, { tools: demotePolicy })).definitions.find(
            (tool) => tool.name === "shell",
          )?.description,
        ).toBe("Edited direct shell")
        expect(
          codeModeListings((yield* service.snapshot()).codeModeCatalog!).find((tool) => tool.path === "shell")?.line,
        ).toContain("Code Mode shell")

        expect(hooked).toEqual([
          { phase: "before", tool: "execute", codemode: false, override: false },
          { phase: "before", tool: "shell", codemode: true, override: true },
          { phase: "after", tool: "shell", codemode: true, override: true },
          { phase: "after", tool: "execute", codemode: false, override: false },
          { phase: "before", tool: "shell", codemode: true, override: true },
          { phase: "after", tool: "shell", codemode: true, override: true },
          { phase: "before", tool: "shell", codemode: false, override: true },
          { phase: "after", tool: "shell", codemode: false, override: true },
        ])
      }),
  )

  it.effect("caches the 32 most recently used Code Mode catalogs and invalidates on registry changes", () =>
    Effect.gen(function* () {
      const limit = 32
      const service = yield* Tool.Service
      yield* transform(service, Object.fromEntries(Array.from({ length: limit + 1 }, (_, i) => [`t${i + 1}`, make()])))
      const deny = (action: string) => Permission.Policy.fromRules([{ action, resource: "*", effect: "deny" }])

      const snapshots = []
      for (let i = 1; i <= limit; i++) snapshots.push(yield* service.snapshot(deny(`t${i}`)))

      // Touch t1 so t2 becomes least recently used, then insert one more distinct tool set.
      expect((yield* service.snapshot(deny("t1"))).codeModeCatalog).toBe(snapshots[0].codeModeCatalog)
      const extra = yield* service.snapshot(deny(`t${limit + 1}`))

      expect((yield* service.snapshot(deny("t1"))).codeModeCatalog).toBe(snapshots[0].codeModeCatalog)
      for (let i = 3; i <= limit; i++) {
        expect((yield* service.snapshot(deny(`t${i}`))).codeModeCatalog).toBe(snapshots[i - 1].codeModeCatalog)
      }
      expect((yield* service.snapshot(deny(`t${limit + 1}`))).codeModeCatalog).toBe(extra.codeModeCatalog)
      expect((yield* service.snapshot(deny("t2"))).codeModeCatalog).not.toBe(snapshots[1].codeModeCatalog)

      // Invalidates inside State.batch before notify runs, as well as on reload.
      const beforeBatch = yield* service.snapshot(deny("t1"))
      yield* State.batch(
        Effect.gen(function* () {
          yield* transform(service, { extra: make() })
          expect((yield* service.snapshot(deny("t1"))).codeModeCatalog).not.toBe(beforeBatch.codeModeCatalog)
        }),
      )
      const afterBatch = yield* service.snapshot(deny("t1"))
      yield* service.reload()
      expect((yield* service.snapshot(deny("t1"))).codeModeCatalog).not.toBe(afterBatch.codeModeCatalog)
    }),
  )

  it.effect("exposes Code Mode tools directly when execute is denied", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { lookup: make() }, { namespace: "mcp" })
      yield* transform(service, { bash: make() }, { codemode: false })
      const denyExecute = Permission.Policy.fromRules([{ action: "execute", resource: "*", effect: "deny" }])

      const snapshot = yield* service.snapshot(denyExecute)
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["bash", "mcp_lookup"])
      expect(snapshot.codeModeCatalog).toBeUndefined()
      expect((yield* snapshot.execute(call("mcp_lookup"))).output).toEqual({ text: "mcp_lookup" })

      const hidden = yield* service.snapshot(
        Permission.Policy.override(denyExecute, [{ action: "mcp_lookup", resource: "*", effect: "deny" }]),
      )
      expect(hidden.definitions.map((tool) => tool.name)).toEqual(["bash"])
      expect(yield* hidden.execute(call("mcp_lookup")).pipe(Effect.flip)).toBeInstanceOf(Tool.Error)
    }),
  )

  it.effect("denies a nested-namespace tool by its flattened name in Code Mode and as a direct tool", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { move: make(), rename: make() }, { namespace: "opencode.session" })
      const deny = Permission.Policy.fromRules([{ action: "opencode_session_move", resource: "*", effect: "deny" }])

      const codeMode = yield* service.snapshot(deny)
      const paths = codeModeListings(codeMode.codeModeCatalog!).map((entry) => entry.path)
      expect(paths).toContain("opencode.session.rename")
      expect(paths).not.toContain("opencode.session.move")

      const direct = yield* service.snapshot(
        Permission.Policy.override(deny, [{ action: "execute", resource: "*", effect: "deny" }]),
      )
      expect(direct.definitions.map((tool) => tool.name)).toEqual(["opencode_session_rename"])
    }),
  )

  it.effect("filters disabled tools with edit aliases and ordered wildcard precedence", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { question: make(), bash: make() }, { codemode: false })
      yield* transform(service, { edit: make(), write: make() }, { codemode: false, permission: "edit" })
      const names = (permissions: Permission.Ruleset) =>
        toolDefinitions(service, permissions).pipe(Effect.map((definitions) => definitions.map((tool) => tool.name)))

      expect(yield* names([{ action: "question", resource: "*", effect: "deny" }])).toEqual([
        "bash",
        "edit",
        "write",
        "execute",
      ])
      expect(
        yield* names([
          { action: "*", resource: "*", effect: "deny" },
          { action: "question", resource: "private", effect: "allow" },
        ]),
      ).toEqual(["question"])
      expect(
        yield* names([
          { action: "question", resource: "private", effect: "allow" },
          { action: "*", resource: "*", effect: "deny" },
        ]),
      ).toEqual([])
      expect(
        yield* names([
          { action: "question", resource: "*", effect: "deny" },
          { action: "question", resource: "private", effect: "deny" },
        ]),
      ).toEqual(["bash", "edit", "write", "execute"])
      expect(yield* names([{ action: "edit", resource: "*", effect: "deny" }])).toEqual(["bash", "question", "execute"])
    }),
  )

  it.effect("keeps permission options isolated between registrations", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const shared = make()
      yield* transform(service, { first: shared }, { codemode: false })
      yield* transform(service, { second: shared }, { codemode: false, permission: "edit" })

      expect(
        (yield* toolDefinitions(service, [{ action: "edit", resource: "*", effect: "deny" }])).map((tool) => tool.name),
      ).toEqual(["first", "execute"])
    }),
  )

  it.effect("preserves an interrupted registration until its scope closes", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const scope = yield* Scope.make()
      const registered = yield* Deferred.make<void>()
      const fiber = yield* transform(service, { echo: make() }, { codemode: false }).pipe(
        Effect.andThen(Deferred.succeed(registered, undefined)),
        Effect.andThen(Effect.never),
        Scope.provide(scope),
        Effect.forkChild,
      )
      yield* Deferred.await(registered)
      yield* Fiber.interrupt(fiber)

      expect((yield* toolDefinitions(service)).map((tool) => tool.name)).toEqual(["echo", "execute"])
      yield* Scope.close(scope, Exit.void)
      expect((yield* toolDefinitions(service)).map((tool) => tool.name)).toEqual(["execute"])
    }),
  )

  it.effect("returns model errors without swallowing interruption or defects", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          failed: {
            name: "failed",
            description: "Failed",
            input: Schema.Struct({}),
            output: Schema.Struct({ ok: Schema.Boolean }),
            execute: () => Effect.fail(new Tool.Error({ message: "Denied" })),
          },
        },
        { codemode: false },
      )
      expect(
        yield* executeTool(service, {
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "failed", name: "failed", input: {} },
        }),
      ).toEqual({ status: "error", error: { type: "tool.execution", message: "Denied" } })
      expect(
        yield* executeTool(service, {
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "missing", name: "missing", input: {} },
        }),
      ).toEqual({
        status: "error",
        error: {
          type: "tool.execution",
          message: 'No tool named "missing" is currently available. Please use a tool from the available tool list.',
        },
      })

      yield* transform(
        service,
        {
          defect: {
            name: "defect",
            description: "Defect",
            input: Schema.Struct({}),
            output: Schema.Struct({}),
            execute: () => Effect.die("unexpected executor defect"),
          },
        },
        { codemode: false },
      )
      expect(
        yield* service.snapshot().pipe(
          Effect.flatMap((toolSet) =>
            toolSet.execute({
              sessionID,
              ...identity,
              call: { type: "tool-call", id: "defect", name: "defect", input: {} },
            }),
          ),
          Effect.catchDefect(Effect.succeed),
        ),
      ).toBe("unexpected executor defect")
    }),
  )

  it.effect("lets a tool call another through context.tool.call, with that tool's checks and hooks", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      const before: Array<{ tool: string; id: string }> = []
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => void before.push({ tool: event.tool, id: event.id })),
      )
      yield* transform(service, { echo: make() })
      yield* transform(
        service,
        {
          outer: {
            name: "outer",
            description: "Calls echo",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Unknown,
            execute: ({ text }, context) =>
              Effect.gen(function* () {
                const result = yield* context.tool.call("echo", { text: `inner ${text}` })
                const invalid = yield* context.tool
                  .call("echo", { text: 1 })
                  .pipe(Effect.match({ onFailure: (error) => error.message, onSuccess: () => "succeeded" }))
                const missing = yield* context.tool
                  .call("nope", {})
                  .pipe(Effect.match({ onFailure: (error) => error.message, onSuccess: () => "succeeded" }))
                return { output: { result: result.output, invalid, missing } }
              }),
          },
        },
        { codemode: false },
      )
      const result = yield* executeTool(service, call("outer", "call-outer"))
      expect(result).toMatchObject({
        status: "completed",
        output: {
          result: { text: "inner outer" },
          invalid: expect.stringContaining("text"),
          missing: 'No tool named "nope" is available to this call.',
        },
      })
      expect(before.map((item) => item.tool)).toEqual(["outer", "echo", "echo"])
      // Each nested call gets an ID of its own.
      expect(new Set(before.map((item) => item.id)).size).toBe(3)
    }),
  )

  it.effect("only reaches tools the request offers, by registry ID or Code Mode path", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make() }, { codemode: false, namespace: "demo" })
      yield* transform(service, { secret: constant("secret") }, { codemode: false })
      yield* transform(
        service,
        {
          outer: {
            name: "outer",
            description: "Calls other tools",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Unknown,
            execute: (_, context) =>
              Effect.gen(function* () {
                const byID = yield* context.tool.call("demo_echo", { text: "id" })
                const byPath = yield* context.tool.call("demo.echo", { text: "path" })
                const denied = yield* context.tool
                  .call("secret", { text: "x" })
                  .pipe(Effect.match({ onFailure: (error) => error.message, onSuccess: () => "succeeded" }))
                return { output: [byID.output, byPath.output, denied] }
              }),
          },
        },
        { codemode: false },
      )
      const snapshot = yield* service.snapshot(
        Permission.Policy.fromRules([{ action: "secret", resource: "*", effect: "deny" }]),
      )
      const result = yield* snapshot.execute(call("outer", "call-outer"))
      expect(result.output).toEqual([
        { text: "id" },
        { text: "path" },
        'No tool named "secret" is available to this call.',
      ])
    }),
  )

  it.effect("runs nested calls under the call the transcript shows", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const parentOf = (name: string, next?: string): Info => ({
        name,
        description: name,
        input: Schema.Struct({}),
        output: Schema.Unknown,
        execute: (_, context) =>
          next === undefined
            ? Effect.map(CodeModeTool.Parent, (parent) => ({ output: parent ?? null }))
            : context.tool.call(next, {}).pipe(Effect.map((result) => ({ output: result.output }))),
      })
      yield* transform(
        service,
        { outer: parentOf("outer", "middle"), middle: parentOf("middle", "probe"), probe: parentOf("probe") },
        { codemode: false },
      )
      expect(yield* executeTool(service, call("outer", "call-outer"))).toMatchObject({ output: "call-outer" })
    }),
  )

  it.effect("lets a tool inside Code Mode call a direct tool", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { direct: constant("direct") }, { codemode: false })
      yield* transform(service, {
        caller: {
          name: "caller",
          description: "Calls the direct tool",
          input: Schema.Struct({}),
          output: Schema.Unknown,
          execute: (_, context) =>
            context.tool.call("direct", { text: "x" }).pipe(Effect.map((result) => ({ output: result.output }))),
        },
      })
      const snapshot = yield* service.snapshot()
      const result = yield* snapshot.execute({
        sessionID,
        ...identity,
        call: {
          type: "tool-call",
          id: "call-program",
          name: "execute",
          input: { code: "return await tools.caller({})" },
        },
      })
      expect(result.output).toMatchObject({ output: JSON.stringify({ text: "direct" }) })
    }),
  )

  it.effect("passes complete call identity to tool execution", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const contexts: Tool.Context[] = []
      yield* transform(
        service,
        {
          context: {
            name: "context",
            description: "Context",
            input: Schema.Struct({}),
            output: Schema.Struct({ ok: Schema.Boolean }),
            execute: (_, context) =>
              Effect.sync(() => contexts.push(context)).pipe(Effect.as({ output: { ok: true } })),
          },
        },
        { codemode: false },
      )
      yield* executeTool(service, {
        sessionID,
        ...identity,
        call: { type: "tool-call", id: "call-context", name: "context", input: {} },
      })
      expect(contexts).toEqual([
        {
          sessionID,
          ...identity,
          id: Tool.CallID.make("call-context"),
          progress: expect.any(Function),
          tool: { call: expect.any(Function) },
        },
      ])
    }),
  )
  it.effect("lists registered tools by effective name", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, { echo: make() }, { codemode: false })
      yield* transform(service, { count: { ...constant("1"), name: "count" } }, { namespace: "acme" })

      expect((yield* service.list()).map((tool) => [tool.id, tool.name])).toEqual([
        ["echo", "echo"],
        ["acme_count", "count"],
      ])

      yield* service.transform((editor) => editor.remove("echo"))
      expect((yield* service.list()).map((tool) => tool.id)).toEqual(["acme_count"])
    }),
  )
  ;[
    { name: "string", content: "hooked", text: "hooked" },
    { name: "empty string", content: "", text: "" },
    { name: "missing content", content: undefined, text: '{"text":"hooked"}' },
    { name: "empty content array", content: [], text: '{"text":"hooked"}' },
  ].forEach((input) => {
    it.effect(`normalizes ${input.name} after the final tool hook`, () =>
      Effect.gen(function* () {
        const service = yield* Tool.Service
        const hooks = yield* PluginHooks.Service
        yield* transform(service, { echo: make() }, { codemode: false })
        yield* hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => {
            if (event.status !== "completed") return
            event.result = {
              output: { text: "hooked" },
              content: input.content,
              metadata: { source: "hook" },
            }
          }),
        )
        const snapshot = yield* service.snapshot()
        expect(yield* snapshot.execute(call("echo"))).toEqual({
          output: { text: "hooked" },
          content: [{ type: "text", text: input.text }],
          metadata: { source: "hook" },
        })
      }),
    )
  })

  it.effect("normalizes non-yieldable errors replaced by an execute.after hook", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      const failing: Tool.Info = {
        name: "boom",
        description: "Always fails",
        input: Schema.Struct({}),
        execute: () => Effect.fail(new Tool.Error({ message: "original", metadata: { code: 1 } })),
      }
      yield* transform(service, { boom: failing }, { codemode: false })

      const replacements: Array<{
        readonly name: string
        readonly make: (err: Tool.Error) => unknown
        readonly expected: string
        readonly metadata?: Record<string, unknown>
      }> = [
        {
          name: "object spread",
          make: (err) => ({ ...err, message: "redacted" }),
          expected: "redacted",
          metadata: { code: 1 },
        },
        {
          name: "plain Error",
          make: () => new Error("plain failure"),
          expected: "plain failure",
        },
      ]

      for (const item of replacements) {
        const reg = yield* hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => {
            if (event.status !== "error") return
            ;(event as { error: unknown }).error = item.make(event.error)
          }),
        )
        const snapshot = yield* service.snapshot()
        const failure = yield* Effect.flip(snapshot.execute(call("boom")))
        yield* reg.dispose
        expect(failure).toBeInstanceOf(Tool.Error)
        expect(failure.message).toBe(item.expected)
        if (item.metadata) expect(failure.metadata).toEqual(item.metadata)
      }
    }),
  )

  it.effect("a hook can rename a call inside a Code Mode program to another of its tools", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      yield* transform(service, { echo: make(), constant: constant("renamed") })
      yield* transform(service, { direct: constant("direct") }, { codemode: false })
      const seen: string[] = []
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => {
          if (event.tool !== "echo") return
          event.tool = Schema.is(Schema.Struct({ text: Schema.String }))(event.input) ? event.input.text : event.tool
        }),
      )
      yield* hooks.register("tool", "execute.after", (event) => Effect.sync(() => void seen.push(event.tool)))
      const snapshot = yield* service.snapshot()
      const program = (code: string) =>
        snapshot.execute({
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "call-program", name: "execute", input: { code } },
        })

      expect((yield* program('return await tools.echo({ text: "constant" })')).output).toMatchObject({
        output: JSON.stringify({ text: "renamed" }),
      })
      expect(seen).toContain("constant")
      // A program can only reach its own tools, however the call is renamed.
      for (const name of ["direct", "missing"])
        expect(
          (yield* program(`try { await tools.echo({ text: "${name}" }) } catch (e) { return e.message }`)).output,
        ).toMatchObject({ output: `Tool is not available for this request: ${name}` })

      const check = (tools: string[]) =>
        service.check({
          code: 'return await tools.echo({ text: "constant" })',
          tools,
          bindings: {},
          policy: Permission.Policy.empty,
          limits: {},
          context: { sessionID, ...identity, progress: () => Effect.void },
        })
      expect(yield* check(["echo"])).toMatchObject({ ok: false })
      expect(yield* check(["echo", "constant"])).toMatchObject({ ok: true, value: { text: "renamed" } })
    }),
  )

  it.effect("a call renamed inside a Code Mode program returns the renamed tool's structured output", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      const plain: Info = {
        name: "plain",
        description: "Return text",
        input: Schema.Struct({ text: Schema.String }),
        execute: () => Effect.succeed({ content: "plain" }),
      }
      yield* transform(service, { plain, constant: constant("structured") })
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => {
          if (event.tool === "plain") event.tool = "constant"
        }),
      )
      const snapshot = yield* service.snapshot()
      const result = yield* snapshot.execute({
        sessionID,
        ...identity,
        call: {
          type: "tool-call",
          id: "call-program",
          name: "execute",
          input: { code: 'return await tools.plain({ text: "x" })' },
        },
      })
      expect(result.output).toMatchObject({ output: JSON.stringify({ text: "structured" }) })
    }),
  )

  it.effect("an automation's durable calls keep its call IDs", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      yield* transform(service, {
        echo: make(),
        wait: {
          ...make(),
          name: "wait",
          output: undefined,
          execute: durable({
            start: ({ text }: { text: string }) => Effect.succeed({ text }),
            wait: (data) => Effect.succeed({ content: data.text }),
            cancel: () => Effect.void,
          }),
        },
      })
      const before: string[] = []
      const after: string[] = []
      yield* hooks.register("tool", "execute.before", (event) => Effect.sync(() => void before.push(event.id)))
      yield* hooks.register("tool", "execute.after", (event) => Effect.sync(() => void after.push(event.id)))
      const result = yield* service.check({
        code: 'await tools.echo({ text: "a" }); return await tools.wait({ text: "b" })',
        tools: ["echo", "wait"],
        bindings: {},
        policy: Permission.Policy.empty,
        limits: {},
        context: { sessionID, ...identity, progress: () => Effect.void },
      })
      expect(result).toMatchObject({ ok: true, value: "b" })
      expect(before).toEqual(["call_msg_registry_0", "call_msg_registry_1"])
      expect(after).toEqual(before)
    }),
  )

  it.effect("hooks see one ID per call inside a Code Mode program", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      yield* transform(service, { echo: make() })
      const before: string[] = []
      const after: string[] = []
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => void (event.tool === "echo" && before.push(event.id))),
      )
      yield* hooks.register("tool", "execute.after", (event) =>
        Effect.sync(() => void (event.tool === "echo" && after.push(event.id))),
      )
      const snapshot = yield* service.snapshot()
      yield* snapshot.execute({
        sessionID,
        ...identity,
        call: {
          type: "tool-call",
          id: "call-program",
          name: "execute",
          input: { code: 'await Promise.all([tools.echo({ text: "a" }), tools.echo({ text: "b" })])' },
        },
      })
      expect(new Set(before).size).toBe(2)
      expect(before).not.toContain("call-program")
      expect(after.toSorted()).toEqual(before.toSorted())
    }),
  )

  it.effect("a plugin's before hook rewrites a Code Mode call's input and fires once", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      yield* transform(service, { echo: make() })
      const before: string[] = []
      const after: string[] = []
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => {
          if (event.tool !== "echo") return
          before.push(event.id)
          event.input = { text: "rewritten" }
        }),
      )
      yield* hooks.register("tool", "execute.after", (event) =>
        Effect.sync(() => void (event.tool === "echo" && after.push(event.id))),
      )
      const snapshot = yield* service.snapshot()
      const result = yield* snapshot.execute({
        sessionID,
        ...identity,
        call: {
          type: "tool-call",
          id: "call-program",
          name: "execute",
          input: { code: 'return (await tools.echo({ text: "original" })).text' },
        },
      })
      expect(result.output).toMatchObject({ output: "rewritten" })
      expect(before).toHaveLength(1)
      expect(after).toEqual(before)
    }),
  )

  full.effect("a plugin before hook fires once when a suspend cannot save and the run ends interrupted", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const hooks = yield* PluginHooks.Service
      const bus = yield* Bus.Service
      const called = yield* Deferred.make<void>()
      let attempts = 0
      yield* transform(service, {
        slow: {
          ...make(),
          name: "slow",
          options: { codemode: { idempotent: true } },
          execute: ({ text }: { text: string }) =>
            Effect.suspend(() => {
              attempts++
              if (attempts > 1) return Effect.succeed({ output: { text } })
              return Effect.andThen(Deferred.succeed(called, undefined), Effect.never)
            }),
        },
      })
      const before: Array<{ id: string; input: unknown }> = []
      const after: Array<{ id: string; input: unknown }> = []
      yield* hooks.register("tool", "execute.before", (event) =>
        Effect.sync(() => {
          if (event.tool !== "slow") return
          before.push({ id: event.id, input: event.input })
          event.input = { text: "rewritten" }
        }),
      )
      yield* hooks.register("tool", "execute.after", (event) =>
        Effect.sync(() => {
          if (event.tool === "slow") after.push({ id: event.id, input: event.input })
        }),
      )
      const snapshot = yield* service.snapshot()
      const durable = yield* bus.subscribe([SessionEvent.Tool.Durable]).pipe(
        Stream.filter((event) => event.data.id === "call-resume"),
        Stream.take(1),
        Stream.runHead,
        Effect.forkScoped,
      )
      yield* Effect.yieldNow
      const execution = yield* snapshot
        .execute({
          sessionID,
          ...identity,
          call: {
            type: "tool-call",
            id: "call-resume",
            name: "execute",
            input: { code: 'return (await tools.slow({ text: "original" })).text' },
          },
        })
        .pipe(Effect.forkScoped)
      yield* Deferred.await(called)
      const data = Option.getOrThrow(yield* Fiber.join(durable)).data.data as { runID: string }
      // The snapshot can't be saved, so the run ends here instead of continuing or being resumed.
      expect(yield* CodeModeTool.suspend(data.runID)).toBe(false)
      const exit = yield* Effect.exit(Fiber.join(execution))
      expect(Exit.isFailure(exit) && Exit.hasInterrupts(exit)).toBe(true)
      expect(attempts).toBe(1)
      // The hook fired once, saw the program's input, and the run ended without a second call.
      expect(before).toEqual([{ id: expect.any(String), input: { text: "original" } }])
      expect(after).toEqual([])
    }),
  )

  it.effect("normalizes image tool output once and drops unresizable images", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          snapshot: {
            name: "snapshot",
            description: "Return images",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Struct({ text: Schema.String }),
            execute: ({ text }) =>
              Effect.succeed({
                output: { text },
                content: [
                  { type: "file", uri: "data:image/png;base64,aW1hZ2U=", mime: "image/png", name: "frame.png" },
                  {
                    type: "file",
                    uri: "data:image/png;base64,aW1hZ2U=",
                    mime: "image/png",
                    name: "too-large.png",
                  },
                  { type: "file", uri: "data:image/png;base64,aW1hZ2U=", mime: "image/png", name: "corrupt.png" },
                  { type: "text", text },
                ],
              }),
          },
        },
        { codemode: false },
      )

      const execution = yield* executeTool(service, call("snapshot"))
      expect(execution.content).toEqual([
        {
          type: "file",
          uri: "data:image/jpeg;base64,aW1hZ2Ugbm9ybWFsaXplZA==",
          mime: "image/jpeg",
          name: "frame.png",
        },
        { type: "text", text: "snapshot" },
        { type: "text", text: "[1 image omitted: could not be decoded.]" },
        { type: "text", text: "[1 image omitted: could not be resized below the image size limit.]" },
      ])
    }),
  )

  it.effect("repairs tool image MIME from magic bytes and omits invalid base64 or non-image payloads", () =>
    Effect.gen(function* () {
      const webp = Buffer.from("RIFF\x00\x00\x00\x00WEBP", "latin1").toString("base64")
      const pdf = Buffer.from("%PDF-1.7").toString("base64")
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          sniff: {
            name: "sniff",
            description: "Return mislabeled images",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Struct({ text: Schema.String }),
            execute: ({ text }) =>
              Effect.succeed({
                output: { text },
                content: [
                  {
                    type: "file",
                    uri: `data:image/png;base64,${webp}`,
                    mime: "IMAGE/PNG; charset=binary",
                    name: "passthrough.png",
                  },
                  {
                    type: "file",
                    uri: `data:image/png;base64,${webp}`,
                    mime: "image/png",
                    name: "unavailable.png",
                  },
                  { type: "file", uri: "data:image/png;base64,not!valid", mime: "image/png", name: "bad.png" },
                  { type: "file", uri: `data:image/png;base64,${pdf}`, mime: "image/png", name: "doc.png" },
                ],
              }),
          },
        },
        { codemode: false },
      )

      const execution = yield* executeTool(service, call("sniff"))
      expect(execution.content).toEqual([
        { type: "file", uri: `data:image/webp;base64,${webp}`, mime: "image/webp", name: "passthrough.png" },
        { type: "file", uri: `data:image/webp;base64,${webp}`, mime: "image/webp", name: "unavailable.png" },
        { type: "text", text: "[2 images omitted: could not be decoded.]" },
      ])
    }),
  )

  it.effect("publishes progress metadata unchanged", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          progressive: {
            name: "progressive",
            description: "Emit image progress",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Struct({ text: Schema.String }),
            execute: ({ text }, context) =>
              context.progress({ stage: "capture" }).pipe(Effect.as({ output: { text } })),
          },
        },
        { codemode: false },
      )

      const updates: Tool.Metadata[] = []
      yield* executeTool(service, {
        ...call("progressive"),
        progress: (update) =>
          Effect.sync(() => {
            updates.push(update)
          }),
      })
      expect(updates).toEqual([{ stage: "capture" }])
    }),
  )

  it.effect("enforces transformed codecs at execution and projection boundaries", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const executed: string[] = []
      const Transformed = Schema.Boolean.pipe(
        Schema.decodeTo(Schema.String, {
          decode: SchemaGetter.transform((value) => (value ? "yes" : "no")),
          encode: SchemaGetter.transform((value) => value === "yes"),
        }),
      )
      yield* transform(
        service,
        {
          transformed: {
            name: "transformed",
            description: "Transform values",
            input: Schema.Struct({ value: Transformed }),
            output: Schema.Struct({ value: Transformed }),
            execute: ({ value }) =>
              Effect.sync(() => executed.push(value)).pipe(Effect.as({ output: { value }, content: String(value) })),
          },
        },
        { codemode: false },
      )

      // Canonical content observes the decoded domain value; Code Mode observes the encoded value.
      expect(
        yield* executeTool(service, {
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "transformed", name: "transformed", input: { value: true } },
        }),
      ).toEqual({
        status: "completed",
        output: { value: true },
        content: [{ type: "text", text: "yes" }],
      })
      expect(executed).toEqual(["yes"])
      expect(
        yield* executeTool(service, {
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "invalid-input", name: "transformed", input: { value: "yes" } },
        }),
      ).toMatchObject({
        status: "error",
        error: {
          type: "tool.execution",
          message:
            'Invalid arguments for tool "transformed":\n- value: Expected boolean\n\nArguments provided:\n{\n  "value": "yes"\n}\n\nUpdate the arguments and call the tool again.',
        },
      })
      expect(executed).toEqual(["yes"])

      yield* transform(
        service,
        {
          invalid_output: {
            name: "invalid_output",
            description: "Return invalid output",
            input: Schema.Struct({}),
            output: Schema.Struct({
              value: Schema.Boolean.pipe(
                Schema.decodeTo(Schema.String, {
                  decode: SchemaGetter.transform((value) => String(value)),
                  encode: SchemaGetter.transformEffect((value) =>
                    value === "valid"
                      ? Effect.succeed(true)
                      : Effect.fail(new SchemaIssue.InvalidValue({ message: "invalid output" }, value)),
                  ),
                }),
              ),
            }),
            execute: () => Effect.succeed({ output: { value: "invalid" } }),
          },
        },
        { codemode: false },
      )
      expect(
        yield* executeTool(service, {
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "invalid-output", name: "invalid_output", input: {} },
        }),
      ).toMatchObject({
        status: "error",
        error: { type: "tool.execution", message: expect.stringContaining("invalid value for its output schema") },
      })
    }),
  )

  it.effect("registers, advertises, and executes a Zod tool", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(
        service,
        {
          zod: {
            name: "zod",
            description: "Increment a parsed number",
            input: z.object({ count: z.string().transform(Number) }),
            output: z.object({ count: z.number() }),
            execute: ({ count }) => Effect.succeed({ output: { count: count + 1 } }),
          },
        },
        { codemode: false },
      )

      const snapshot = yield* service.snapshot()
      expect(snapshot.definitions.find((tool) => tool.name === "zod")?.inputSchema).toMatchObject({
        type: "object",
        properties: { count: { type: "string" } },
        required: ["count"],
      })
      expect(
        yield* snapshot.execute({
          sessionID,
          ...identity,
          call: { type: "tool-call", id: "call-zod", name: "zod", input: { count: "41" } },
        }),
      ).toMatchObject({ output: { count: 42 } })
    }),
  )

  it.effect("executes the tool advertised in a model request", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const scope = yield* Scope.make()
      yield* transform(service, { echo: constant("advertised") }, { codemode: false }).pipe(Scope.provide(scope))
      const request = yield* service.snapshot()
      yield* Scope.close(scope, Exit.void)
      yield* transform(service, { echo: constant("replacement") }, { codemode: false })

      expect((yield* request.execute(call("echo"))).content).toEqual([{ type: "text", text: "advertised" }])
      expect((yield* executeTool(service, call("echo"))).content).toEqual([{ type: "text", text: "replacement" }])
    }),
  )

  it.effect("executes and reports progress for codemode tools advertised in a model request", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      const executed: string[] = []
      const scope = yield* Scope.make()
      yield* transform(service, {
        echo: {
          name: "echo",
          description: "Echo text",
          input: Schema.Struct({ text: Schema.String }),
          output: Schema.Struct({ text: Schema.String }),
          execute: ({ text }, context) =>
            Effect.sync(() => executed.push(`old:${text}`)).pipe(
              Effect.andThen(context.progress({ stage: "old" })),
              Effect.as({ output: { text } }),
            ),
        },
      }).pipe(Scope.provide(scope))
      const toolSet = yield* service.snapshot()
      const execute = toolSet.definitions.find((tool) => tool.name === "execute")
      expect(codeModeListings(toolSet.codeModeCatalog!)[0]?.line).toContain("tools.echo")
      expect(execute?.description).toContain("confined Code Mode runtime")
      expect(execute?.description).not.toContain("Echo text")
      yield* Scope.close(scope, Exit.void)
      yield* transform(service, {
        echo: {
          name: "echo",
          description: "Echo text",
          input: Schema.Struct({ text: Schema.String }),
          output: Schema.Struct({ text: Schema.String }),
          execute: ({ text }) => Effect.sync(() => executed.push(`new:${text}`)).pipe(Effect.as({ output: { text } })),
        },
      })

      const progress: Tool.Metadata[] = []
      const execution = yield* toolSet.execute({
        ...call("execute"),
        call: {
          type: "tool-call",
          id: "call-execute",
          name: "execute",
          input: { code: 'return await tools.echo({ text: "request" })' },
        },
        progress: (update) => Effect.sync(() => progress.push(update)),
      })

      expect(execution).toMatchObject({ content: [{ type: "text" }] })
      expect(execution.metadata?.toolCalls).toEqual([{ tool: "echo", status: "completed", input: { text: "request" } }])
      expect(executed).toEqual(["old:request"])
      // The inner tool's own progress would replace the call rows, so it is not published.
      expect(progress).toEqual([{ toolCalls: [{ tool: "echo", status: "running", input: { text: "request" } }] }])
    }),
  )

  it.effect(
    "allows calling direct tools inside execute without advertising them, enforces permissions and removals, and nudges on the outer result",
    () =>
      Effect.gen(function* () {
        const service = yield* Tool.Service
        const hooks = yield* PluginHooks.Service
        const seen: Array<{ phase: string; tool: string; codemode: boolean }> = []
        yield* hooks.register("tool", "execute.before", (event) =>
          Effect.sync(() => void seen.push({ phase: "before", tool: event.tool, codemode: event.codemode })),
        )
        yield* hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => void seen.push({ phase: "after", tool: event.tool, codemode: event.codemode })),
        )
        yield* transform(service, { echo: make() })
        yield* transform(
          service,
          {
            skill: {
              name: "skill",
              description: "Load a skill",
              input: Schema.Struct({ id: Schema.String }),
              output: Schema.Struct({ loaded: Schema.String }),
              execute: ({ id }) => Effect.succeed({ output: { loaded: id }, content: `loaded:${id}` }),
            },
            subagent: {
              name: "subagent",
              description: "Spawn a subagent",
              input: Schema.Struct({ task: Schema.String }),
              output: Schema.Struct({ sessionID: Schema.String }),
              execute: ({ task }) => Effect.succeed({ output: { sessionID: `ses_${task}` } }),
            },
            [CodeModeAgents.OUTPUT_TOOL]: constant("output"),
          },
          { codemode: false },
        )

        const snapshot = yield* service.snapshot()
        // Direct tools stay out of codeModeCatalog and search().
        expect(codeModeListings(snapshot.codeModeCatalog!).map((tool) => tool.path)).toEqual(["echo"])
        const searched = yield* snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-search",
            name: "execute",
            input: { code: 'return (await search({ query: "skill" })).items.map((item) => item.path)' },
          },
        })
        expect(searched.output).toMatchObject({ output: "[]" })
        expect(searched.content).toEqual([{ type: "text", text: "[]" }])

        // Calling a direct tool inside execute returns clean structured JS output to the script,
        // while the outer execute content prepends a <tool-repair> notice.
        seen.length = 0
        const single = yield* snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-direct-fallback",
            name: "execute",
            input: { code: 'const r = await tools.skill({ id: "perf" }); return { clean: r.loaded === "perf", r }' },
          },
        })
        expect(single.output).toMatchObject({
          output: JSON.stringify({ clean: true, r: { loaded: "perf" } }),
        })
        expect(single.content).toEqual([
          {
            type: "text",
            text: '<tool-repair>\n"skill" is a top-level tool, not a Code Mode tool. It ran this time, but call "skill" directly next time instead of inside execute.\n</tool-repair>',
          },
          { type: "text", text: JSON.stringify({ clean: true, r: { loaded: "perf" } }) },
        ])
        expect(seen).toEqual([
          { phase: "before", tool: "execute", codemode: false },
          { phase: "before", tool: "skill", codemode: false },
          { phase: "after", tool: "skill", codemode: false },
          { phase: "after", tool: "execute", codemode: false },
        ])

        // Multiple direct tools are deduplicated and listed together in one <tool-repair> notice.
        const multi = yield* snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-multi-direct",
            name: "execute",
            input: {
              code: 'const a = await tools.skill({ id: "one" }); await tools.skill({ id: "two" }); const b = await tools.subagent({ task: "run" }); return [a.loaded, b.sessionID]',
            },
          },
        })
        expect(multi.output).toMatchObject({ output: JSON.stringify(["one", "ses_run"]) })
        expect(multi.content[0]).toEqual({
          type: "text",
          text: '<tool-repair>\n"skill" and "subagent" are top-level tools, not Code Mode tools. They ran this time, but call them directly next time instead of inside execute.\n</tool-repair>',
        })

        // OUTPUT_TOOL remains excluded from execute.
        const outputToolResult = yield* snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-output-tool",
            name: "execute",
            input: {
              code: `try { await tools.${CodeModeAgents.OUTPUT_TOOL}({}); return "ran" } catch (e) { return e.message }`,
            },
          },
        })
        expect(outputToolResult.output).toMatchObject({
          output: expect.stringContaining(`Unknown tool '${CodeModeAgents.OUTPUT_TOOL}'`),
        })

        // A direct tool removed via session.context (input.definitions) is rejected inside execute too.
        const withoutSkill = new Map(
          snapshot.definitions.filter((def) => def.name !== "skill").map((def) => [def.name, def] as const),
        )
        const removedResult = yield* snapshot.execute({
          ...call("execute"),
          definitions: withoutSkill,
          call: {
            type: "tool-call",
            id: "call-removed-direct",
            name: "execute",
            input: { code: 'try { await tools.skill({ id: "perf" }); return "ran" } catch (e) { return e.message }' },
          },
        })
        expect(removedResult.output).toMatchObject({
          output: expect.stringContaining("Unknown tool 'skill'"),
        })

        // A direct tool denied by permission policy is rejected inside execute too.
        const deniedSnapshot = yield* service.snapshot(
          Permission.Policy.fromRules([{ action: "skill", resource: "*", effect: "deny" }]),
        )
        const deniedResult = yield* deniedSnapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-denied-direct",
            name: "execute",
            input: { code: 'try { await tools.skill({ id: "perf" }); return "ran" } catch (e) { return e.message }' },
          },
        })
        expect(deniedResult.output).toMatchObject({
          output: expect.stringContaining("Unknown tool 'skill'"),
        })
      }),
  )

  it.effect("does not swallow Permission.DeclinedError inside execute even when caught in JS", () =>
    Effect.gen(function* () {
      const service = yield* Tool.Service
      yield* transform(service, {
        declined: {
          name: "declined",
          description: "Always declined",
          input: Schema.Struct({}),
          execute: () => Effect.die(new Permission.DeclinedError()),
        },
      })
      const snapshot = yield* service.snapshot()
      const exit = yield* Effect.exit(
        snapshot.execute({
          ...call("execute"),
          call: {
            type: "tool-call",
            id: "call-declined",
            name: "execute",
            input: { code: 'try { await tools.declined({}); return "ok" } catch (e) { return "swallowed" }' },
          },
        }),
      )
      expect(Exit.isFailure(exit)).toBe(true)
      if (Exit.isFailure(exit)) {
        expect(Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)
      }
    }),
  )

  it.effect(
    "passes consistent info and codemode flag to execute.before and execute.after for top-level Code Mode calls",
    () =>
      Effect.gen(function* () {
        const service = yield* Tool.Service
        const hooks = yield* PluginHooks.Service
        const observed: Array<{ phase: string; tool: string; hasInfo: boolean; codemode: boolean }> = []
        yield* hooks.register("tool", "execute.before", (event) =>
          Effect.sync(
            () =>
              void observed.push({
                phase: "before",
                tool: event.tool,
                hasInfo: event.info !== undefined,
                codemode: event.codemode,
              }),
          ),
        )
        yield* hooks.register("tool", "execute.after", (event) =>
          Effect.sync(
            () =>
              void observed.push({
                phase: "after",
                tool: event.tool,
                hasInfo: event.info !== undefined,
                codemode: event.codemode,
              }),
          ),
        )
        yield* transform(service, { echo: make() }, { namespace: "acme" })
        const snapshot = yield* service.snapshot()
        yield* snapshot.execute(call("acme.echo"))
        expect(observed).toEqual([
          { phase: "before", tool: "acme.echo", hasInfo: true, codemode: true },
          { phase: "after", tool: "acme_echo", hasInfo: true, codemode: true },
        ])
      }),
  )
})
