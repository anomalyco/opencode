import { describe, expect } from "bun:test"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { Instructions } from "@opencode/core/instructions/index"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Tool } from "@opencode/core/tool"
import { Effect, Schema } from "effect"
import { it } from "../lib/effect"
import { readInitial, readUpdate } from "../lib/instructions"

const echo: CodeModeCatalog.Tool = {
  type: "tool",
  name: "notes.echo",
  description: "Echo text",
  signature: "tools.notes.echo({\n  text: string,\n}): Promise<string>",
}

const lookup: CodeModeCatalog.Tool = {
  type: "tool",
  name: "orders.lookup",
  description: "Look up an order",
  signature: "tools.orders.lookup({\n  id: string,\n}): Promise<unknown>",
}

describe("CodeModeInstructions", () => {
  it.effect("instructs the model not to call execute while the catalog is empty", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [] }))
      expect(initialized.text).toBe(
        "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
      )

      // The empty notice never explained Code Mode, so the first tools restate the whole catalog.
      const added = yield* readUpdate(CodeModeInstructions.make({ tools: [echo] }), initialized)
      expect(added.text).toContain("This catalog supersedes the previous Code Mode tool catalog.")
      expect(added.text).toContain("- notes (1 tool, none shown)")

      expect(yield* readUpdate(CodeModeInstructions.make({ tools: [] }), { values: added.values })).toMatchObject({
        text:
          "The Code Mode tool catalog has changed. This catalog supersedes the previous Code Mode tool catalog.\n\n" +
          "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
      })
    }),
  )

  it.effect("renders the initial catalog, semantic deltas, and removal", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [echo] }))
      expect(initialized.text).toContain(
        "The tools listed below, and `search`, cannot be called directly: they only work as JavaScript inside the `execute` tool.",
      )
      expect(initialized.text).toContain("The catalog is partial.")
      expect(initialized.text).toContain("## Code Mode tools (call only inside `execute`)")
      expect(initialized.text).toContain("- notes (1 tool, none shown)")
      expect(initialized.text).not.toContain(echo.signature)

      const added = yield* readUpdate(CodeModeInstructions.make({ tools: [echo, lookup] }), initialized)
      expect(added.text).toBe(
        "The Code Mode tool catalog has changed.\n\nNew tools are available:\n- orders (1 tool, none shown)",
      )

      const removed = yield* readUpdate(CodeModeInstructions.make({ tools: [echo] }), { values: added.values })
      expect(removed.text).toBe(
        "The Code Mode tool catalog has changed.\n\n" +
          "The following tool namespaces are no longer available and must not be used: `orders`.",
      )

      expect(yield* readUpdate(CodeModeInstructions.make(), initialized)).toMatchObject({
        text: "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls.",
      })
    }),
  )

  it.effect("reports an existing tool's listing once it becomes pinned", () =>
    Effect.gen(function* () {
      const initialized = yield* readInitial(CodeModeInstructions.make({ tools: [echo] }))
      expect(initialized.text).toContain("- notes (1 tool, none shown)")

      const pinned = yield* readUpdate(CodeModeInstructions.make({ tools: [{ ...echo, pinned: true }] }), initialized)
      expect(pinned.text).toBe(
        "The Code Mode tool catalog has changed.\n\n" +
          "Changed tool listings supersede the previously listed ones:\n" +
          `  - ${echo.signature} // ${echo.description}`,
      )
    }),
  )

  it.effect("tells the model which Code Mode globals it has after any sequence of changes", () =>
    Effect.gen(function* () {
      // What the model believes about `agent()` and `llm()`, read from the guide and its updates.
      const read = (belief: { agent: boolean; llm: boolean }, text: string) => {
        if (text.includes("## agent(), agent.start() and llm() in Code Mode"))
          Object.assign(belief, { agent: true, llm: true })
        // The llm()-only guide alone doesn't say agent() went away.
        if (text.includes("## llm() in Code Mode")) belief.llm = true
        if (text.includes("agent() and agent.start() are no longer available")) belief.agent = false
        if (text.includes("agent(), agent.start() and llm() are no longer available"))
          Object.assign(belief, { agent: false, llm: false })
      }
      const states = [
        { enabled: true, spawn: true },
        { enabled: true, spawn: false },
        { enabled: false, spawn: true },
      ]
      for (const seed of Array.from({ length: 50 }, (_, index) => index)) {
        const sources = (state: (typeof states)[number]) =>
          Instructions.combine([
            CodeModeInstructions.make({ tools: [echo] }),
            CodeModeAgents.instructions(state.enabled, state.spawn),
          ])
        let state = states[seed % 3]!
        let current = yield* readInitial(sources(state))
        const belief = { agent: false, llm: false }
        read(belief, current.text)
        for (const step of Array.from({ length: 10 }, (_, index) => index)) {
          state = states[Math.floor(seed / 3 ** (step % 4)) % 3]!
          current = yield* readUpdate(sources(state), current)
          read(belief, current.text)
          expect({ seed, step, belief }).toEqual({
            seed,
            step,
            belief: { agent: state.enabled && state.spawn, llm: state.enabled },
          })
        }
      }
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

      expect(initialized.text).toContain("- tools (2 tools, none shown) // Project utilities")
      expect(reordered.changed).toBe(false)
      expect(reordered.text).toBe("")
    }).pipe(Effect.provide(layer))
  })
})
