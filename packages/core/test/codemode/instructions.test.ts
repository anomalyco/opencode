import { describe, expect } from "bun:test"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Tool } from "@opencode/core/tool"
import { Effect, Schema } from "effect"
import { it } from "../lib/effect"
import { readInitial, readUpdate } from "../lib/instructions"

const echo: CodeModeCatalog.Tool = {
  type: "tool",
  name: "echo",
  description: "Echo text",
  signature: "tools.notes.echo({\n  text: string,\n}): Promise<string>",
}
const notes = (pinned = false): CodeModeCatalog.Namespace => ({
  type: "namespace",
  name: "notes",
  tools: [{ ...echo, pinned }],
})
const orders: CodeModeCatalog.Namespace = {
  type: "namespace",
  name: "orders",
  tools: [
    {
      type: "tool",
      name: "lookup",
      description: "Look up an order",
      signature: "tools.orders.lookup({\n  id: string,\n}): Promise<unknown>",
    },
  ],
}

describe("CodeModeInstructions", () => {
  it.effect("instructs the model not to call execute while the catalog is empty", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [] }))
      expect(initialized.text).toBe(
        "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
      )

      // The empty notice never explained Code Mode, so the first tools restate the whole catalog.
      const added = yield* readUpdate(CodeModeInstructions.make({ tools: [notes()] }), initialized)
      expect(added.text).toContain("Code Mode catalog updated. This catalog replaces the previous one:\n\n# Code Mode")
      expect(added.text).toContain("\n- notes")

      expect(yield* readUpdate(CodeModeInstructions.make({ tools: [] }), { values: added.values })).toMatchObject({
        text:
          "Code Mode catalog updated. This catalog replaces the previous one:\n\n" +
          "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
      })
    }),
  )

  it.effect("renders the initial catalog, block deltas, and removal", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [notes()] }))
      expect(initialized.text).toContain(
        "The tools and namespaces below, and `search`, cannot be called directly: they only work as JavaScript inside `execute`.",
      )
      expect(initialized.text).toContain("## Namespaces\n\nA namespace is not a tool.")
      expect(initialized.text).not.toContain(echo.signature)

      const added = yield* readUpdate(CodeModeInstructions.make({ tools: [notes(), orders] }), initialized)
      expect(added.text).toBe(
        "Code Mode catalog updated.\n\nAdded or updated namespaces (replaces any earlier entry):\n- orders",
      )

      const removed = yield* readUpdate(CodeModeInstructions.make({ tools: [notes()] }), { values: added.values })
      expect(removed.text).toBe("Code Mode catalog updated.\n\nNamespaces no longer available (do not call): `orders`.")

      expect(yield* readUpdate(CodeModeInstructions.make(), initialized)).toMatchObject({
        text: "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls.",
      })
    }),
  )

  it.effect("lists a tool once it is pinned and retracts it once it is not", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [notes()] }))
      const pinned = yield* readUpdate(CodeModeInstructions.make({ tools: [notes(true)] }), initialized)
      expect(pinned.text).toBe(
        "Code Mode catalog updated.\n\n" +
          `Added or updated tools (replaces any earlier signature):\n- ${echo.signature} // ${echo.description}`,
      )
      const unpinned = yield* readUpdate(CodeModeInstructions.make({ tools: [notes()] }), pinned)
      expect(unpinned.text).toBe(
        "Code Mode catalog updated.\n\n" +
          "Signatures removed (search before calling; the tool may be gone): tools.notes.echo.",
      )
    }),
  )

  it.effect("moves a session stored before blocks to the new layout with one small update", () =>
    Effect.gen(function* () {
      const legacy = {
        values: {
          "core/codemode": {
            total: 2,
            namespaces: [
              { name: "notes", tools: ["notes.echo"], entries: [] },
              { name: "orders", tools: ["orders.lookup"], entries: [] },
            ],
          },
        },
      }
      // The stored catalog already shows what a fresh one does, so nothing is said.
      expect((yield* readUpdate(CodeModeInstructions.make({ tools: [notes(), orders] }), legacy)).text).toBe("")
      expect((yield* readUpdate(CodeModeInstructions.make({ tools: [notes(true), orders] }), legacy)).text).toBe(
        "Code Mode catalog updated.\n\n" +
          `Added or updated tools (replaces any earlier signature):\n- ${echo.signature} // ${echo.description}`,
      )
    }),
  )

  it.effect("says agent() is gone when the guide drops to llm() only", () =>
    Effect.gen(function* () {
      const guide = (enabled: boolean, targets: ReadonlyArray<string>) => CodeModeAgents.instructions(enabled, targets)
      const full = yield* readInitial(guide(true, ["general", "explore"]))
      const dropped = yield* readUpdate(guide(true, []), full)
      expect(dropped.text).toStartWith(
        "agent() and agent.start() are no longer available in Code Mode scripts; llm() still is.\n\n## llm() in Code Mode",
      )

      // Coming back from no guide at all, there was no agent() to take away.
      const removed = yield* readUpdate(guide(false, ["general", "explore"]), full)
      expect((yield* readUpdate(guide(true, []), removed)).text).toStartWith("## llm() in Code Mode")
    }),
  )

  it.effect("updates the advertised targets when the eligible set narrows", () =>
    Effect.gen(function* () {
      const guide = (targets: ReadonlyArray<string>) => CodeModeAgents.instructions(true, targets)
      const full = yield* readInitial(guide(["general", "explore"]))
      const narrow = yield* readUpdate(guide(["reviewer"]), full)
      expect(narrow.text).toContain("`agent` option is required")
      expect(narrow.text).toContain('"reviewer"')
      expect(narrow.text).not.toContain('default `"general"`, use')
      expect((yield* readUpdate(guide([]), narrow)).text).toStartWith(
        "agent() and agent.start() are no longer available in Code Mode scripts; llm() still is.",
      )
    }),
  )

  it.effect("stores a canonical sorted snapshot so registration order does not churn history", () => {
    const alpha = {
      name: "alpha",
      description: "Alpha tool",
      input: Schema.Struct({}),
      output: Schema.String,
      execute: () => Effect.succeed({ output: "alpha" }),
    }
    const zeta = {
      name: "zeta",
      description: "Zeta tool",
      input: Schema.Struct({}),
      output: Schema.String,
      execute: () => Effect.succeed({ output: "zeta" }),
    }
    const layer = AppNodeBuilder.build(Tool.node, [
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    ])

    return Effect.gen(function* () {
      const tools = yield* Tool.Service
      const initialized = yield* Effect.scoped(
        Effect.gen(function* () {
          yield* tools.transform((editor) => {
            editor.namespace({ name: "tools", description: "Project utilities" })
            editor.add({ ...zeta, options: { namespace: "tools" } })
            editor.add({ ...alpha, options: { namespace: "tools" } })
          })
          const snapshot = yield* tools.snapshot()
          return yield* readInitial(CodeModeInstructions.make(snapshot.codeModeCatalog))
        }),
      )
      const reordered = yield* Effect.scoped(
        Effect.gen(function* () {
          yield* tools.transform((editor) => {
            editor.namespace({ name: "tools", description: "Project utilities" })
            editor.add({ ...alpha, options: { namespace: "tools" } })
            editor.add({ ...zeta, options: { namespace: "tools" } })
          })
          const snapshot = yield* tools.snapshot()
          return yield* readUpdate(CodeModeInstructions.make(snapshot.codeModeCatalog), initialized)
        }),
      )

      expect(initialized.text).toContain("- tools // Project utilities")
      expect(reordered.changed).toBe(false)
      expect(reordered.text).toBe("")
    }).pipe(Effect.provide(layer))
  })
})
