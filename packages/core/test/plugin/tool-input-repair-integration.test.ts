import { expect } from "bun:test"
import { Context, Effect, Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { Plugin } from "@opencode/core/plugin"
import { ToolInputRepairPlugin } from "@opencode/core/plugin/tool-input-repair"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Tool } from "@opencode/core/tool"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const identity = {
  sessionID: Session.ID.make("ses_repair"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_repair"),
}

it.effect("repairs tool input before validating its original schema", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([
      { ...ToolInputRepairPlugin.Plugin, revision: "1" },
      {
        id: "repairable-tool",
        revision: "1",
        effect: (ctx) =>
          ctx.tool.transform((draft) =>
            draft.add({
              name: "repairable",
              options: { codemode: false },
              description: "Repairable",
              input: Schema.Struct({ count: Schema.Int, enabled: Schema.Boolean }),
              execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "ok" })),
            }),
          ),
      },
    ])
    const snapshot = yield* registry.snapshot()
    yield* snapshot.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-repair",
        name: "repairable",
        input: '{"count":"2","enabled":"true","extra":true}',
      },
    })
    expect(executed).toEqual([{ count: 2, enabled: true, extra: true }])

    yield* registry.transform((draft) => {
      draft.update("repairable", (tool) => {
        tool.input = Schema.Struct({ count: Schema.Boolean, enabled: Schema.Boolean })
      })
    })
    const updated = yield* registry.snapshot()
    yield* updated.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-updated",
        name: "repairable",
        input: { count: "false", enabled: "true" },
      },
    })
    expect(executed).toEqual([
      { count: 2, enabled: true, extra: true },
      { count: false, enabled: true },
    ])

    yield* registry.transform((draft) => draft.remove("repairable"))
    const removed = yield* registry.snapshot()
    expect(
      (yield* removed
        .execute({
          ...identity,
          call: { type: "tool-call", id: "call-removed", name: "repairable", input: {} },
        })
        .pipe(Effect.flip)).message,
    ).toBe('No tool named "repairable" is currently available. Please use a tool from the available tool list.')
  }),
)

it.effect("runs a call to another harness's tool name as the matching Code Mode tool", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([
      { ...ToolInputRepairPlugin.Plugin, revision: "1" },
      {
        id: "shell-tool",
        revision: "1",
        effect: (ctx) =>
          ctx.tool.transform((draft) =>
            draft.add({
              name: "shell",
              description: "Shell",
              input: Schema.Struct({ command: Schema.String, timeout: Schema.optionalKey(Schema.Int) }),
              execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "done" })),
            }),
          ),
      },
    ])
    // shell is only offered inside Code Mode, so the renamed call runs as the program that calls it.
    const snapshot = yield* registry.snapshot()
    const result = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-bash", name: "bash", input: { command: "ls", timeout: "5000" } },
    })
    expect(executed).toEqual([{ command: "ls", timeout: 5000 }])
    expect(result.content[0]).toEqual({
      type: "text",
      text: '<tool-repair>\nThere is no "bash" tool, so this ran inside execute as tools.shell(input). Call it there next time.\n</tool-repair>',
    })
  }),
)

it.effect("runs a call to another harness's tool name as the matching tool and says so", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([
      { ...ToolInputRepairPlugin.Plugin, revision: "1" },
      {
        id: "shell-tool",
        revision: "1",
        effect: (ctx) =>
          ctx.tool.transform((draft) =>
            draft.add({
              name: "shell",
              options: { codemode: false },
              description: "Shell",
              input: Schema.Struct({ command: Schema.String, timeout: Schema.optionalKey(Schema.Int) }),
              execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "done" })),
            }),
          ),
      },
    ])
    const snapshot = yield* registry.snapshot()
    const result = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-bash", name: "bash", input: { command: "ls", timeout: "5000" } },
    })
    expect(executed).toEqual([{ command: "ls", timeout: 5000 }])
    expect(result.content).toEqual([
      {
        type: "text",
        text: '<tool-repair>\nThere is no "bash" tool, so this ran as "shell". Call "shell" next time.\n</tool-repair>',
      },
      { type: "text", text: "done" },
    ])

    const direct = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-shell", name: "shell", input: { command: "pwd" } },
    })
    expect(direct.content).toEqual([{ type: "text", text: "done" }])

    // A call rejected before it runs leaves no note behind for a later call with the same ID.
    yield* snapshot
      .execute({
        ...identity,
        call: { type: "tool-call", id: "call-reused", name: "bash", input: { command: "ls" } },
        definitions: new Map(),
      })
      .pipe(Effect.flip)
    const reused = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-reused", name: "shell", input: { command: "pwd" } },
    })
    expect(reused.content).toEqual([{ type: "text", text: "done" }])
  }),
)

it.effect("runs a top-level call to a Code Mode tool and says to call it inside execute", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    yield* plugins.activate([
      { ...ToolInputRepairPlugin.Plugin, revision: "1" },
      {
        id: "acme-tools",
        revision: "1",
        effect: (ctx) =>
          ctx.tool.transform((draft) => {
            draft.add({
              name: "echo",
              options: { namespace: "acme" },
              description: "Echo",
              input: Schema.Struct({ text: Schema.String }),
              execute: ({ text }) => Effect.succeed({ content: text }),
            })
            draft.add({
              name: "fails",
              options: { namespace: "acme" },
              description: "Fails",
              input: Schema.Struct({}),
              execute: () =>
                Effect.fail(
                  new Tool.Error({ message: "Command failed", error: new Error("boom"), metadata: { exitCode: 1 } }),
                ),
            })
          }),
      },
    ])
    const snapshot = yield* registry.snapshot()
    const note = (path: string) =>
      `<tool-repair>\nacme.${path} is a Code Mode tool, so this ran inside execute as tools.acme.${path}(input). Call it there next time.\n</tool-repair>`
    const result = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-echo", name: "acme.echo", input: { text: "hi" } },
    })
    expect(result.content[0]).toEqual({ type: "text", text: note("echo") })
    // A failing program fails the call, with the note first.
    const failed = yield* snapshot
      .execute({ ...identity, call: { type: "tool-call", id: "call-fails", name: "acme.fails", input: {} } })
      .pipe(Effect.flip)
    expect(failed.message.startsWith(note("fails"))).toBe(true)
    expect(toSessionError(failed).message).toBe(`${note("fails")}\n\nboom`)
    expect(failed.metadata).toEqual({ exitCode: 1 })
  }),
)

it.effect("repairs namespaced inner tool input called from Code Mode", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([{ ...ToolInputRepairPlugin.Plugin, revision: "1" }])
    yield* registry.transform((draft) =>
      draft.add({
        name: "count",
        options: { namespace: "example" },
        description: "Record a count",
        input: Schema.Struct({ count: Schema.Int }),
        execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "ok" })),
      }),
    )

    const snapshot = yield* registry.snapshot()
    yield* snapshot.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-codemode-repair",
        name: "execute",
        input: { code: 'return await tools.example.count({ count: "3" })' },
      },
    })
    expect(executed).toEqual([{ count: 3 }])
  }),
)

it.effect("repairs nested Code Mode calls against the Code Mode input schema", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([{ ...ToolInputRepairPlugin.Plugin, revision: "1" }])
    yield* registry.transform((draft) =>
      draft.add({
        name: "inspect",
        description: "Inspect",
        input: Schema.Struct({ count: Schema.Int }),
        options: {
          codemode: {
            input: Schema.Struct({ count: Schema.Int, detail: Schema.optionalKey(Schema.Boolean) }),
          },
        },
        execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "ok" })),
      }),
    )

    const inCodeMode = yield* registry.snapshot()
    yield* inCodeMode.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-codemode-dynamic",
        name: "execute",
        input: { code: 'return await tools.inspect({ count: "3", detail: "true", extra: true })' },
      },
    })
    const direct = yield* registry.snapshot(undefined, { tools: { direct: new Set(["inspect"]) } })
    yield* direct.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-direct-dynamic",
        name: "inspect",
        input: { count: "4", detail: true },
      },
    })
    // The Code Mode schema drops fields it does not declare; the direct schema keeps them.
    expect(executed).toEqual([
      { count: 3, detail: true },
      { count: 4, detail: true },
    ])
  }),
)

it.effect("repairs a top-level call to a Code Mode tool against its Code Mode input schema", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([{ ...ToolInputRepairPlugin.Plugin, revision: "1" }])
    yield* registry.transform((draft) =>
      draft.add({
        name: "inspect",
        description: "Inspect",
        input: Schema.Struct({ count: Schema.Int }),
        options: {
          codemode: {
            input: Schema.Struct({ count: Schema.Int, detail: Schema.optionalKey(Schema.Boolean) }),
          },
        },
        execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "ok" })),
      }),
    )

    const snapshot = yield* registry.snapshot()
    yield* snapshot.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-top-level-codemode-repair",
        name: "inspect",
        input: { count: "3", detail: "true", extra: true },
      },
    })
    expect(executed).toEqual([{ count: 3, detail: true }])
  }),
)

it.effect("forwards background: true for a top-level shell or aliased bash call in full Code Mode", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    const handoffs: Array<CodeModeJob.Options | undefined> = []
    yield* plugins.activate([{ ...ToolInputRepairPlugin.Plugin, revision: "1" }])
    yield* registry.transform((draft) =>
      draft.add({
        name: "shell",
        description: "Shell",
        input: Schema.Struct({ command: Schema.String, background: Schema.optionalKey(Schema.Boolean) }),
        options: { codemode: { input: Schema.Struct({ command: Schema.String }) } },
        execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "done" })),
      }),
    )
    const snapshot = yield* registry.snapshot(undefined, {
      mode: { full: true, agents: false },
      services: Context.empty() as never,
    })
    const run = (name: string, input: Record<string, unknown>) =>
      snapshot
        .execute({ ...identity, call: { type: "tool-call", id: `call-${name}`, name, input } })
        .pipe(
          Effect.provideService(CodeModeJob.Current, (context, execute, options) =>
            Effect.sync(() => handoffs.push(options)).pipe(Effect.andThen(execute(context))),
          ),
        )
    yield* run("shell", { command: "sleep 1", background: true })
    yield* run("bash", { command: "sleep 2", background: true })
    yield* run("shell", { command: "ls" })
    expect(handoffs).toEqual([{ background: true }, { background: true }, undefined])
    expect(executed).toEqual([{ command: "sleep 1" }, { command: "sleep 2" }, { command: "ls" }])
  }),
)

it.effect("repairs an aliased bash call against shell's direct schema when shell stays direct", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([{ ...ToolInputRepairPlugin.Plugin, revision: "1" }])
    yield* registry.transform((draft) =>
      draft.add({
        name: "shell",
        description: "Shell",
        input: Schema.Struct({ command: Schema.String, background: Schema.optionalKey(Schema.Boolean) }),
        options: { codemode: { pinned: true, input: Schema.Struct({ command: Schema.String }) } },
        execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "done" })),
      }),
    )
    const snapshot = yield* registry.snapshot(undefined, { tools: { direct: new Set(["shell"]) } })
    const names = snapshot.definitions.map((item) => item.name)
    expect(names).toContain("execute")
    expect(names).toContain("shell")

    const lower = yield* snapshot.execute({
      ...identity,
      call: { type: "tool-call", id: "call-bash", name: "bash", input: { command: "sleep 1", background: true } },
    })
    const upper = yield* snapshot.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-Bash",
        name: "Bash",
        input: { command: "sleep 2", background: "true", extra: true },
      },
    })
    expect(executed).toEqual([
      { command: "sleep 1", background: true },
      { command: "sleep 2", background: true },
    ])
    expect(lower.content[0]).toEqual({
      type: "text",
      text: '<tool-repair>\nThere is no "bash" tool, so this ran as "shell". Call "shell" next time.\n</tool-repair>',
    })
    expect(upper.content[0]).toEqual({
      type: "text",
      text: '<tool-repair>\nThere is no "Bash" tool, so this ran as "shell". Call "shell" next time.\n</tool-repair>',
    })
  }),
)

it.effect("keeps undeclared keys when a required key is missing so the error shows them", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const registry = yield* Tool.Service
    const executed: unknown[] = []
    yield* plugins.activate([
      { ...ToolInputRepairPlugin.Plugin, revision: "1" },
      {
        id: "edit-tool",
        revision: "1",
        effect: (ctx) =>
          ctx.tool.transform((draft) =>
            draft.add({
              name: "edit",
              options: { codemode: false },
              description: "Edit",
              input: Schema.Struct({ path: Schema.String, oldString: Schema.String, newString: Schema.String }),
              execute: (input) => Effect.sync(() => executed.push(input)).pipe(Effect.as({ content: "ok" })),
            }),
          ),
      },
    ])
    const snapshot = yield* registry.snapshot()
    const failed = yield* snapshot
      .execute({
        ...identity,
        call: {
          type: "tool-call",
          id: "call-wrong-keys",
          name: "edit",
          input: { path: "a.ts", old_string: "a", new_string: "b" },
        },
      })
      .pipe(Effect.flip)
    expect(failed.message).toContain("oldString")
    expect(failed.message).toContain("old_string")
    expect(failed.message).toContain("new_string")

    yield* snapshot.execute({
      ...identity,
      call: {
        type: "tool-call",
        id: "call-extra-key",
        name: "edit",
        input: { path: "a.ts", oldString: "a", newString: "b", extra: true },
      },
    })
    expect(executed).toEqual([{ path: "a.ts", oldString: "a", newString: "b", extra: true }])
  }),
)
