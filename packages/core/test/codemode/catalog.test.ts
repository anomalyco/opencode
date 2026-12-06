import { describe, expect, test } from "bun:test"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"

const entry = (path: string, description: string, signature?: string, pinned = false): CodeModeCatalog.Tool => ({
  type: "tool",
  name: path,
  description,
  signature: signature ?? `tools.${path}({\n  q: string,\n}): Promise<string>`,
  pinned,
})

const lookup = entry(
  "orders.lookup",
  "Look up an order by ID",
  "tools.orders.lookup({\n  id: string,\n}): Promise<{\n  id: string,\n  status: string,\n}>",
)

const render = (tools: CodeModeCatalog.Inventory["tools"], budget?: number) =>
  CodeModeInstructions.render(CodeModeCatalog.summarize({ tools }, budget === undefined ? {} : { budget }))

const update = (
  previous: CodeModeCatalog.Inventory["tools"],
  current: CodeModeCatalog.Inventory["tools"],
  budget?: number,
) =>
  CodeModeInstructions.update(
    CodeModeCatalog.summarize({ tools: previous }, budget === undefined ? {} : { budget }),
    CodeModeCatalog.summarize({ tools: current }, budget === undefined ? {} : { budget }),
  )

// Every tool's listing as the catalog renders it when shown.
const listings = (inventory: CodeModeCatalog.Inventory) => {
  const entries = CodeModeCatalog.summarize(inventory, { budget: Infinity }).namespaces.flatMap(
    (namespace) => namespace.entries,
  )
  return (path: string) => entries.find((item) => item.path === path)
}

const shown = (catalog: CodeModeCatalog.Summary) =>
  catalog.namespaces.reduce((total, namespace) => total + namespace.entries.length, 0)

describe("CodeModeCatalog.summarize", () => {
  test("retains namespace inventory without retaining tools outside the inline budget", () => {
    const catalog = CodeModeCatalog.summarize(
      { tools: Array.from({ length: 10_000 }, (_, index) => entry(`bulk.tool${index}`, `Tool ${index}`)) },
      { budget: 0 },
    )
    expect(catalog.total).toBe(10_000)
    expect(catalog.namespaces).toHaveLength(1)
    expect(catalog.namespaces[0]?.tools).toHaveLength(10_000)
    expect(catalog.namespaces[0]?.entries).toEqual([])
  })

  test("retains every namespace when no full tool listing fits", () => {
    const catalog = CodeModeCatalog.summarize(
      { tools: [entry("alpha.one", "One"), entry("beta.two", "Two"), entry("gamma.three", "Three")] },
      { budget: 0 },
    )
    expect(catalog.namespaces.map((namespace) => namespace.name)).toEqual(["alpha", "beta", "gamma"])
    expect(catalog.namespaces.every((namespace) => namespace.entries.length === 0)).toBe(true)
  })

  test("always retains pinned tools beyond the inline budget", () => {
    const pinned = [entry("alpha.first", "First", undefined, true), entry("beta.second", "Second", undefined, true)]
    const catalog = CodeModeCatalog.summarize(
      { tools: [...pinned, entry("alpha.unpinned", "Unpinned")] },
      { budget: 0 },
    )

    expect(shown(catalog)).toBe(2)
    expect(catalog.namespaces.flatMap((namespace) => namespace.entries.map((item) => item.path))).toEqual([
      "alpha.first",
      "beta.second",
    ])
  })

  test("spends the budget remaining after pinned tools on unpinned tools", () => {
    const pinned = entry("alpha.pinned", "Pinned", undefined, true)
    const unpinned = entry("beta.unpinned", "Unpinned")
    const pinCost = Math.round(`  - ${pinned.signature} // Pinned`.length / 4)
    const unpinnedCost = Math.round(`  - ${unpinned.signature} // Unpinned`.length / 4)
    const namespaceCost = [
      { name: "alpha", tools: ["alpha.pinned"], entries: [] },
      { name: "beta", tools: ["beta.unpinned"], entries: [] },
    ].reduce((total, namespace) => total + Math.round(CodeModeCatalog.namespaceLine(namespace).length / 4), 0)

    expect(
      shown(
        CodeModeCatalog.summarize({ tools: [pinned, unpinned] }, { budget: namespaceCost + pinCost + unpinnedCost }),
      ),
    ).toBe(2)
    expect(
      shown(
        CodeModeCatalog.summarize(
          { tools: [pinned, unpinned] },
          { budget: namespaceCost + pinCost + unpinnedCost - 1 },
        ),
      ),
    ).toBe(1)
  })

  test("retains only the rendered portion of inline descriptions", () => {
    const catalog = CodeModeCatalog.summarize(
      { tools: [entry("alpha.one", `Summary\n${"detail".repeat(10_000)}`)] },
      { budget: Infinity },
    )
    expect(catalog.namespaces[0]?.entries[0]?.line).toEndWith("// Summary")
  })

  test("limits inline descriptions to 2,000 characters", () => {
    const listing = listings({ tools: [entry("alpha.one", "x".repeat(2_001))] })
    const description = listing("alpha.one")?.line.split(" // ")[1]
    expect(description).toHaveLength(2_000)
    expect(description).toEndWith("...")
  })

  test("shows pinned tools' full descriptions", () => {
    const tool = entry("alpha.one", `Summary  \n\n  indented ${"x".repeat(2_001)}\nLast\n`, undefined, true)
    expect(CodeModeCatalog.summarize({ tools: [tool] }, { budget: 0 }).namespaces[0]?.entries[0]?.line).toBe(
      `  - ${tool.signature} // Summary\n    //\n    //   indented ${"x".repeat(2_001)}\n    // Last`,
    )
  })

  test("always retains namespace descriptions and charges them before tool listings", () => {
    const tool = entry("alpha.one", "One")
    const listingCost = Math.round(`  - ${tool.signature} // One`.length / 4)
    const namespaceCost = Math.round(
      CodeModeCatalog.namespaceLine({ name: "alpha", tools: ["alpha.one"], entries: [] }).length / 4,
    )
    const description = "A namespace description that stays visible beyond the available tool budget"
    const namespace = { type: "namespace" as const, name: "alpha", description, tools: [tool] }

    expect(shown(CodeModeCatalog.summarize({ tools: [tool] }, { budget: namespaceCost + listingCost }))).toBe(1)
    const catalog = CodeModeCatalog.summarize({ tools: [namespace] }, { budget: namespaceCost + listingCost })
    expect(shown(catalog)).toBe(0)
    expect(catalog.namespaces[0]?.description).toBe(description)
    expect(CodeModeInstructions.render(catalog)).toContain(`- alpha (1 tool, none shown) // ${description}`)
  })

  test("selects tools in path order, whatever their cost", () => {
    const costly = entry("alpha.a", "A", `tools.alpha.a({\n  ${"long".repeat(40)}: string,\n}): Promise<string>`)
    const catalog = CodeModeCatalog.summarize({ tools: [entry("alpha.b", "B"), costly] }, { budget: 70 })
    expect(catalog.namespaces[0]?.entries.map((item) => item.path)).toEqual(["alpha.a"])
  })

  test("does not render signatures that cannot fit in the remaining budget", () => {
    const makeTools = (rendered: Set<string>) =>
      Array.from({ length: 500 }, (_, index): CodeModeCatalog.Tool => {
        const path = `bulk.tool${String(index).padStart(3, "0")}`
        return {
          type: "tool",
          name: path,
          description: path,
          get signature() {
            rendered.add(path)
            return `tools.${path}({ q: string }): Promise<string>`
          },
        }
      })

    const renderedPartial = new Set<string>()
    const partial = CodeModeCatalog.summarize({ tools: makeTools(renderedPartial) }, { budget: 100 })
    expect(renderedPartial.size).toBe(shown(partial))

    const renderedZero = new Set<string>()
    const zero = CodeModeCatalog.summarize({ tools: makeTools(renderedZero) }, { budget: 0 })
    expect(shown(zero)).toBe(0)
    expect(renderedZero.size).toBe(0)
  })

  test("skips an oversized candidate and keeps selecting later fitting tools", () => {
    const first = entry("alpha.a", "First")
    const second = entry("alpha.b", "Second")
    const huge = entry("alpha.c", "Huge", `tools.alpha.c({\n  ${"long".repeat(80)}: string,\n}): Promise<string>`)
    const last = entry("alpha.d", "Last")
    const tools = [first, second, huge, last]
    const find = listings({ tools })
    const headerCost = CodeModeCatalog.cost(
      CodeModeCatalog.namespaceLine({
        name: "alpha",
        tools: tools.map((tool) => tool.name),
        entries: [],
      }),
    )
    const budget =
      headerCost +
      CodeModeCatalog.cost(find("alpha.a")!.line) +
      CodeModeCatalog.cost(find("alpha.b")!.line) +
      CodeModeCatalog.cost(find("alpha.d")!.line)

    const catalog = CodeModeCatalog.summarize({ tools }, { budget })
    expect(catalog.namespaces[0]?.entries.map((item) => item.path)).toEqual(["alpha.a", "alpha.b", "alpha.d"])
    expect(find("alpha.c")?.line).toBe(`  - ${huge.signature} // Huge`)
  })

  test("does not let a huge first candidate hide later small tools", () => {
    const huge = entry("alpha.a", "Huge", `tools.alpha.a({\n  ${"long".repeat(80)}: string,\n}): Promise<string>`)
    const second = entry("alpha.b", "Second")
    const third = entry("alpha.c", "Third")
    const tools = [huge, second, third]
    const find = listings({ tools })
    const headerCost = CodeModeCatalog.cost(
      CodeModeCatalog.namespaceLine({
        name: "alpha",
        tools: tools.map((tool) => tool.name),
        entries: [],
      }),
    )
    const budget =
      headerCost + CodeModeCatalog.cost(find("alpha.b")!.line) + CodeModeCatalog.cost(find("alpha.c")!.line)

    const catalog = CodeModeCatalog.summarize({ tools }, { budget })
    expect(catalog.namespaces[0]?.entries.map((item) => item.path)).toEqual(["alpha.b", "alpha.c"])
  })

  test("skips a tool larger than the whole budget without looping or making remaining negative", () => {
    const huge = entry("alpha.a", "Huge", `tools.alpha.a({\n  ${"long".repeat(200)}: string,\n}): Promise<string>`)
    const small = entry("alpha.b", "Small")
    const budget = 50
    const find = listings({ tools: [huge, small] })
    expect(CodeModeCatalog.cost(find("alpha.a")!.line)).toBeGreaterThan(budget)

    const onlyHuge = CodeModeCatalog.summarize({ tools: [huge] }, { budget })
    expect(onlyHuge.total).toBe(1)
    expect(onlyHuge.namespaces[0]?.entries).toEqual([])

    const mixed = CodeModeCatalog.summarize({ tools: [huge, small] }, { budget })
    const namespace = mixed.namespaces[0]!
    expect(namespace.entries.map((item) => item.path)).toEqual(["alpha.b"])
    const spent =
      CodeModeCatalog.cost(CodeModeCatalog.namespaceLine({ ...namespace, entries: [] })) +
      namespace.entries.reduce((total, item) => total + CodeModeCatalog.cost(item.line), 0)
    expect(spent).toBeLessThanOrEqual(budget)
  })

  test("keeps round-robin selection across namespaces when one hits an oversized candidate", () => {
    const alphaFirst = entry("alpha.a", "Small")
    const alphaHuge = entry("alpha.b", "Huge", `tools.alpha.b({\n  ${"long".repeat(80)}: string,\n}): Promise<string>`)
    const alphaLast = entry("alpha.c", "Small")
    const betaFirst = entry("beta.a", "Small")
    const betaSecond = entry("beta.b", "Small")
    const betaThird = entry("beta.c", "Small")
    const tools = [alphaFirst, alphaHuge, alphaLast, betaFirst, betaSecond, betaThird]
    const find = listings({ tools })
    const headerCost = [
      { name: "alpha", tools: ["alpha.a", "alpha.b", "alpha.c"], entries: [] },
      { name: "beta", tools: ["beta.a", "beta.b", "beta.c"], entries: [] },
    ].reduce((total, namespace) => total + CodeModeCatalog.cost(CodeModeCatalog.namespaceLine(namespace)), 0)
    const smallCost = CodeModeCatalog.cost(find("alpha.a")!.line)

    // Round 1 selects alpha.a and beta.a; round 2 skips alpha.b and selects beta.b.
    const threeSmall = CodeModeCatalog.summarize({ tools }, { budget: headerCost + smallCost * 3 })
    expect(threeSmall.namespaces.map((namespace) => namespace.entries.map((item) => item.path))).toEqual([
      ["alpha.a"],
      ["beta.a", "beta.b"],
    ])

    // Round 3 returns to alpha and selects alpha.c before beta.c.
    const fourSmall = CodeModeCatalog.summarize({ tools }, { budget: headerCost + smallCost * 4 })
    expect(fourSmall.namespaces.map((namespace) => namespace.entries.map((item) => item.path))).toEqual([
      ["alpha.a", "alpha.c"],
      ["beta.a", "beta.b"],
    ])
  })
})

describe("CodeModeInstructions.render", () => {
  test("lists only namespaces and pinned tools by default", () => {
    const pinned = entry("notes.read", "Read a note", undefined, true)
    const instructions = render([lookup, pinned, entry("notes.write", "Write a note")])
    expect(instructions).toContain("- notes (2 tools, 1 shown)")
    expect(instructions).toContain(`  - ${pinned.signature} // Read a note`)
    expect(instructions).not.toContain("tools.notes.write(")
    expect(instructions).toContain("- orders (1 tool, none shown)")
    expect(instructions).not.toContain("tools.orders.lookup(")
    expect(instructions).toContain("The catalog is partial.")
    expect(instructions).toContain("- search(query: string | {")
  })

  test("treats a catalog of only pinned tools as complete by default", () => {
    const pinned = entry("notes.read", "Read a note", undefined, true)
    const instructions = render([pinned])
    expect(instructions).toContain("- notes (1 tool)\n")
    expect(instructions).toContain("The catalog is complete. Do not guess tool names.")
    expect(instructions).not.toContain("search")
  })

  test("inlines complete catalogs without search guidance", () => {
    const instructions = render([lookup], Infinity)
    expect(instructions).toContain("## Code Mode tools (call only inside `execute`)")
    expect(instructions).toContain("- orders (1 tool)")
    expect(instructions).toContain(`  - ${lookup.signature} // Look up an order by ID`)
    expect(instructions).not.toContain("search")
    expect(instructions).toContain(
      "The tools listed below cannot be called directly: they only work as JavaScript inside the `execute` tool. Every other tool you have is a normal tool call: call it directly, never inside `execute`.",
    )
    expect(instructions).toContain("The catalog is complete. Do not guess tool names.")
  })

  test("adds search guidance when the catalog exceeds the budget", () => {
    const partial = render([lookup], 0)
    expect(partial).toContain("## Code Mode tools (call only inside `execute`)")
    expect(partial).toContain("- orders (1 tool, none shown)")
    expect(partial).toContain(
      "The tools listed below, and `search`, cannot be called directly: they only work as JavaScript inside the `execute` tool.",
    )
    expect(partial).toContain(
      "The catalog is partial. Before calling a tool that is not listed below, find it with the global `search(...)` function. Do not guess tool names.",
    )
    expect(partial).toContain("- search(query: string | {")
    expect(partial).toContain("  /** @integer @exclusiveMinimum 0 */\n  limit?: number,")
    expect(partial).toContain("  /** @integer @minimum 0 */\n  offset?: number,")
    expect(partial).not.toContain("tools.orders.lookup(input:")
  })

  test("budgets signatures round-robin so every namespace remains visible", () => {
    const cheapAlpha = entry("alpha.cheap", "Cheap")
    const cheapBeta = entry("beta.cheap", "Cheap")
    const expensive = entry(
      "alpha.expensive",
      "Expensive",
      `tools.alpha.expensive({\n  aVeryLongParameterName: string,\n  anotherEvenLongerParameterName: number,\n  yetAnotherExtremelyVerboseParameterName: string,\n}): Promise<string>`,
    )
    // Round 1 places alpha.cheap and beta.cheap; in round 2 alpha.expensive does not fit,
    // which marks only alpha done - it must NOT prevent other namespaces from inlining.
    const namespaceCost = [
      { name: "alpha", tools: ["alpha.cheap", "alpha.expensive"], entries: [] },
      { name: "beta", tools: ["beta.cheap"], entries: [] },
    ].reduce((total, namespace) => total + Math.round(CodeModeCatalog.namespaceLine(namespace).length / 4), 0)
    const instructions = render([cheapAlpha, expensive, cheapBeta], 40 + namespaceCost)
    expect(instructions).toContain("The catalog is partial.")
    expect(instructions).toContain("- alpha (2 tools, 1 shown)")
    expect(instructions).toContain(`  - ${cheapAlpha.signature} // Cheap`)
    expect(instructions).not.toContain("tools.alpha.expensive(")
    expect(instructions).toContain("- beta (1 tool)")
    expect(instructions).toContain(`  - ${cheapBeta.signature} // Cheap`)
  })

  test("charges inline JSDoc in signatures against the catalog token budget", () => {
    const documented = entry(
      "records.lookup",
      "Look up a record",
      `tools.records.lookup({\n  /** ${"A detailed identifier description. ".repeat(20).trim()} */\n  id: string,\n}): Promise<string>`,
    )
    const instructions = render([documented], 40)
    expect(instructions).toContain("- records (1 tool, none shown)")
    expect(instructions).not.toContain("tools.records.lookup(input:")
  })

  test("renders only the no-tools notice for an empty catalog", () => {
    expect(render([])).toBe(
      "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
    )
  })
})

describe("CodeModeInstructions.update", () => {
  const echo = entry("notes.echo", "Echo text")

  test("renders additions, changes, and removals as a compact semantic delta", () => {
    const changed = { ...echo, signature: "tools.notes.echo({\n  text: string,\n}): Promise<string>" }
    const added = entry("notes.list", "List notes")
    const unchanged = Array.from({ length: 5 }, (_, index) => entry(`stable.tool${index}`, `Stable ${index}`))
    const text = update([echo, lookup, ...unchanged], [changed, added, ...unchanged], Infinity)
    expect(text).toBe(
      [
        "The Code Mode tool catalog has changed.",
        "Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n- notes (2 tools)",
        `These tools are now listed in addition to those previously listed:\n  - ${added.signature} // List notes`,
        `Changed tool listings supersede the previously listed ones:\n  - ${changed.signature} // Echo text`,
        "The following tool namespaces are no longer available and must not be used: `orders`.",
      ].join("\n\n"),
    )
  })

  test("names removed tools with exact callable expressions including bracket notation", () => {
    const dashed = entry("context7.resolve-library-id", "Resolve a library ID")
    const kept = entry("context7.query-docs", "Query docs")
    expect(update([echo, dashed, kept], [echo, kept])).toContain(
      'The following tools are no longer available and must not be called: tools.context7["resolve-library-id"].',
    )
  })

  test("restates a namespace whose description changed and retracts its removed tools", () => {
    const gone = { ...entry("gone", "Gone", "tools.notes.gone(): Promise<string>"), pinned: true }
    const text = update(
      [{ type: "namespace", name: "notes", description: "Old description", tools: [echo, gone] }],
      [{ type: "namespace", name: "notes", description: "New description", tools: [echo] }],
      Infinity,
    )
    expect(text).toBe(
      [
        "The Code Mode tool catalog has changed.",
        "Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n- notes (1 tool) // New description",
        "The following tools are no longer available and must not be called: tools.notes.gone.",
      ].join("\n\n"),
    )
  })

  test("restates a namespace line when its count changes and points to search for tools no longer listed", () => {
    const alpha = Array.from({ length: 20 }, (_, index) => entry(`alpha.tool${index}`, `Tool ${index}`))
    const before = CodeModeCatalog.summarize({ tools: alpha }, { budget: 120 }).namespaces[0]!.entries
    const after = CodeModeCatalog.summarize({ tools: [...alpha, entry("beta.one", "One")] }, { budget: 120 })
    const dropped = before.filter((item) => !after.namespaces[0]!.entries.some((kept) => kept.path === item.path))
    expect(dropped).not.toHaveLength(0)

    const text = update(alpha, [...alpha, entry("beta.one", "One")], 120)
    expect(text).toContain(
      `Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n${CodeModeCatalog.namespaceLine(after.namespaces[0]!)}`,
    )
    expect(text).toContain(
      `The following tools are still available but no longer listed, so find their current signatures with \`search\` before calling them: ${dropped.map((item) => `tools.${item.path}`).join(", ")}.`,
    )
  })

  test("uses the summary selection for new namespaces without adding signatures or a search hint", () => {
    const stable = entry("stable.keep", "Keep")
    const added = Array.from({ length: 5 }, (_, index) => entry(`browser.tool${index}`, `Tool ${index}`))
    const current = [stable, ...added]
    const summary = CodeModeCatalog.summarize({ tools: current }, { budget: 0 })
    expect(summary.namespaces.every((namespace) => namespace.entries.length === 0)).toBe(true)

    const text = update([stable], current, 0)
    expect(text).toBe(
      ["The Code Mode tool catalog has changed.", "New tools are available:\n- browser (5 tools, none shown)"].join(
        "\n\n",
      ),
    )
  })

  test("includes pinned entries for new namespaces beyond the update budget", () => {
    const stable = entry("stable.keep", "Keep")
    const pinned = entry(
      "notes.pinned",
      "Pinned",
      `tools.notes.pinned({\n  ${"long".repeat(2_000)}: string,\n}): Promise<string>`,
      true,
    )

    const text = update([stable], [stable, pinned], 0)
    expect(text).toContain("- notes (1 tool)")
    expect(text).toContain(`  - ${pinned.signature} // Pinned`)
    expect(text).not.toContain("none shown")
  })

  test("announces unpinned tools added to a namespace through its count, and lists pinned ones", () => {
    const alpha = Array.from({ length: 10 }, (_, index) => entry(`alpha.tool${index}`, `Tool ${index}`))
    const bulk = Array.from({ length: 40 }, (_, index) => entry(`alpha.more${index}`, `More ${index}`))
    const pinned = entry("opencode.session_create", "Create a session", undefined, true)
    const models = entry("opencode.models", "Search models", undefined, true)
    expect(update([...alpha, models], [...alpha, ...bulk, models, pinned], 0)).toBe(
      [
        "The Code Mode tool catalog has changed.",
        "Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n- alpha (50 tools, none shown)\n- opencode (2 tools)",
        `These tools are now listed in addition to those previously listed:\n  - ${pinned.signature} // Create a session`,
      ].join("\n\n"),
    )
  })

  test("retracts a tool that is no longer listed even when its signature changed", () => {
    const pinned = entry("ns.tool", "Tool", undefined, true)
    const text = update(
      [pinned, entry("ns.other", "Other")],
      [{ ...pinned, pinned: false, signature: "tools.ns.tool(): Promise<string>" }, entry("ns.other", "Other")],
    )
    expect(text).toBe(
      [
        "The Code Mode tool catalog has changed.",
        "Changed namespace headers supersede the previous ones; tool listings already shown still apply:\n- ns (2 tools, none shown)",
        "The following tools are still available but no longer listed, so find their current signatures with `search` before calling them: tools.ns.tool.",
      ].join("\n\n"),
    )
  })

  test("shows every new tool, without pointing to search, while the catalog lists every tool", () => {
    const signature = (name: string) =>
      `tools.wide.${name}({\n  /** ${"A long parameter description. ".repeat(4)} */\n  q: string,\n}): Promise<string>`
    const wide = Array.from({ length: 30 }, (_, index) =>
      entry(`wide.tool${index}`, `Tool ${index}`, signature(`tool${index}`)),
    )
    const text = update([echo], [echo, ...wide], Infinity)!
    expect(CodeModeCatalog.cost(text)).toBeGreaterThan(1_000)
    expect(text).toContain("- wide (30 tools)\n")
    expect(text).not.toContain("search")
  })

  test("introduces search once, when the catalog stops listing every tool", () => {
    const wide = Array.from({ length: 200 }, (_, index) => entry(`bulk.tool${index}`, `Tool ${index}`))
    const text = update([echo], [echo, ...wide], 2_000)
    expect(text).toStartWith("The Code Mode tool catalog has changed.\n\nNew tools are available:\n- bulk (200 tools")
    expect(text).toContain("You can also look up tools that aren't listed with the global `search(...)` function")
    expect(text).toContain("- search(query: string | {")
    expect(update([echo, ...wide], [echo, ...wide, entry("bulk.more", "More")], 2_000)).not.toContain("search(")
    expect(update([echo, ...wide], [echo], 2_000)).not.toContain("search(")
  })

  test("falls back to full replacement when the delta is larger than the catalog", () => {
    const removed = Array.from({ length: 200 }, (_, index) => entry(`a_long_removed_namespace_${index}.tool`, "Tool"))
    const text = update([...removed, echo], [echo])
    expect(text).toContain("This catalog supersedes the previous Code Mode tool catalog.")
    expect(text).toContain("## Code Mode tools (call only inside `execute`)")
  })
})
