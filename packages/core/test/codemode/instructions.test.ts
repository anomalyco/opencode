import { describe, expect, test } from "bun:test"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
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
          "Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n- notes (1 tool)\n\n" +
          "These tools are now listed in addition to those previously listed:\n" +
          `  - ${echo.signature} // ${echo.description}`,
      )
    }),
  )

  test("updates leave the model with what a fresh catalog shows, for any sequence of changes", () => {
    // A small deterministic PRNG keeps failures reproducible from the printed seed.
    const random = (seed: number) => () => {
      seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648
      return seed / 2_147_483_648
    }
    type World = Map<
      string,
      { description?: string; tools: Map<string, { version: number; pinned: boolean; description: string }> }
    >
    const inventory = (world: World): CodeModeCatalog.Inventory => ({
      tools: [...world].map(([name, namespace]) => ({
        type: "namespace",
        name,
        ...(namespace.description === undefined ? {} : { description: namespace.description }),
        tools: [...namespace.tools].map(([tool, state]) => ({
          type: "tool",
          name: tool,
          description: state.description,
          pinned: state.pinned,
          signature: `tools.${name}.${tool}({\n  v${state.version}: string,\n}): Promise<string>`,
        })),
      })),
    })
    // What the model holds after reading a catalog or an update: namespace lines and listings by name.
    type Belief = { namespaces: Map<string, string>; listings: Map<string, string>; search: boolean }
    const read = (belief: Belief, text: string, tools: ReadonlySet<string>) => {
      if (text.includes("# Code Mode") || text.includes("No Code Mode tools are currently available")) {
        belief.namespaces.clear()
        belief.listings.clear()
        belief.search = text.includes("The catalog is partial.")
      }
      if (text.includes("global `search(...)` function")) belief.search = true
      let listing: string | undefined
      for (const line of text.split("\n")) {
        const namespace = /^- (\w+) \(/.exec(line)?.[1]
        if (namespace !== undefined) belief.namespaces.set(namespace, line)
        // A listing's signature continues on the lines that follow it.
        if (listing !== undefined && line !== "" && !line.startsWith("- ") && !line.startsWith("  - "))
          belief.listings.set(listing, `${belief.listings.get(listing)}\n${line}`)
        else listing = /^ {2}- tools\.([\w.]+)\(/.exec(line)?.[1]
        if (listing !== undefined && line.startsWith("  - ")) belief.listings.set(listing, line)
      }
      for (const paragraph of text.split("\n\n")) {
        const paths = [...paragraph.matchAll(/tools\.(\w+(?:\.\w+)*)/g)].map((match) => match[1]!)
        if (paragraph.startsWith("The following tools are still available"))
          expect(paths.filter((path) => !tools.has(path))).toEqual([])
        if (paragraph.startsWith("The following tools are no longer available"))
          expect(paths.filter((path) => tools.has(path))).toEqual([])
        if (paragraph.startsWith("The following tools are")) paths.forEach((path) => belief.listings.delete(path))
        if (paragraph.startsWith("The following tool namespaces")) {
          for (const name of [...paragraph.matchAll(/`(\w+)`/g)].map((match) => match[1]!)) {
            belief.namespaces.delete(name)
            for (const path of belief.listings.keys()) if (path.startsWith(`${name}.`)) belief.listings.delete(path)
          }
        }
      }
    }
    const view = (context: string, belief: Belief) =>
      [
        `search: ${belief.search}`,
        ...[...belief.namespaces.values()].toSorted(),
        ...[...belief.listings.values()].toSorted(),
        context,
      ].join("\n")

    const replacements = { count: 0, updates: 0 }
    for (const seed of Array.from({ length: 300 }, (_, index) => index + 1)) {
      const next = random(seed)
      const pick = <A>(items: ReadonlyArray<A>) => items[Math.floor(next() * items.length)]!
      const budget = pick([0, 0, 150, 400, Infinity])
      const world: World = new Map([
        ["alpha", { tools: new Map([["t0", { version: 0, pinned: false, description: "T0" }]]) }],
      ])
      const summary = () => CodeModeCatalog.summarize(inventory(world), { budget })
      let previous = summary()
      const belief: Belief = { namespaces: new Map(), listings: new Map(), search: false }
      read(belief, CodeModeInstructions.render(previous), new Set())
      for (const step of Array.from({ length: 20 }, (_, index) => index)) {
        const name = pick(["alpha", "beta", "gamma"])
        const namespace = world.get(name)
        const tool = pick(["t0", "t1", "t2", "t3", "t4", "t5"])
        const state = namespace?.tools.get(tool)
        const change = pick([
          "namespace",
          "add",
          "add",
          "remove",
          "pin",
          "signature",
          "description",
          "namespace-description",
        ])
        if (change === "namespace" && namespace !== undefined && true) world.delete(name)
        if (change === "namespace" && namespace === undefined)
          world.set(name, { tools: new Map([[tool, { version: 0, pinned: next() < 0.3, description: tool }]]) })
        if (change === "add" && namespace !== undefined && state === undefined)
          namespace.tools.set(tool, { version: 0, pinned: next() < 0.3, description: tool })
        if (change === "remove" && namespace !== undefined && state !== undefined) namespace.tools.delete(tool)
        if (change === "pin" && state !== undefined) state.pinned = !state.pinned
        if (change === "signature" && state !== undefined) state.version += 1
        if (change === "description" && state !== undefined) state.description = `${tool} ${step}`
        if (change === "namespace-description" && namespace !== undefined)
          namespace.description = next() < 0.3 ? undefined : `${name} ${step}`
        const current = summary()
        const tools = new Set(current.namespaces.flatMap((item) => item.tools))
        const text = CodeModeInstructions.update(previous, current)
        if (text !== undefined && previous.total > 0 && current.total > 0) {
          replacements.updates += 1
          if (text.includes("supersedes the previous Code Mode tool catalog")) replacements.count += 1
        }
        read(belief, text ?? "", tools)
        previous = current
        const fresh: Belief = { namespaces: new Map(), listings: new Map(), search: false }
        read(fresh, CodeModeInstructions.render(current), tools)
        const context = `seed ${seed}, step ${step}, ${change} ${name}.${tool}`
        // Knowing about `search` after the catalog became complete again is harmless, so only a partial catalog checks it.
        expect(view(context, { ...belief, search: belief.search && fresh.search })).toBe(view(context, fresh))
      }
    }
    // Most updates must be deltas; a replacement restates everything and would hide a missing delta.
    expect(replacements.count / replacements.updates).toBeLessThan(0.1)
  })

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
