import { describe, expect, test } from "bun:test"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { toolExpression } from "@opencode/codemode"
import { Schema } from "effect"

const tool = (name: string, description: string, pinned = false): CodeModeCatalog.Tool => ({
  type: "tool",
  name,
  description,
  signature: `tools.${name}({\n  q: string,\n}): Promise<string>`,
  pinned,
})
const namespace = (
  name: string,
  tools: CodeModeCatalog.Namespace["tools"],
  description?: string,
): CodeModeCatalog.Namespace => ({
  type: "namespace",
  name,
  ...(description === undefined ? {} : { description }),
  tools,
})
const pinned = (path: string, description: string): CodeModeCatalog.Tool => ({
  type: "tool",
  name: path.split(".").at(-1)!,
  description,
  signature: `tools.${path}({\n  id: string,\n}): Promise<string>`,
  pinned: true,
})

const render = (tools: CodeModeCatalog.Inventory["tools"]) =>
  CodeModeInstructions.render(CodeModeCatalog.build({ tools }))
const update = (previous: CodeModeCatalog.Inventory["tools"], current: CodeModeCatalog.Inventory["tools"]) =>
  CodeModeInstructions.update(CodeModeCatalog.build({ tools: previous }), CodeModeCatalog.build({ tools: current }))
const decode = Schema.decodeUnknownSync(Schema.toCodecJson(CodeModeCatalog.Catalog))
// A stored catalog with another header, as one written by an earlier release.
const withHeader = (catalog: CodeModeCatalog.Catalog, header: string) => decode({ ...catalog, header })
// Everything after the header and its `search` signature.
const listing = (text: string) => text.slice(text.indexOf("\n\n## ") + 2)

const world = [
  pinned("read", "Read a file."),
  tool("generate_image", "Generate an image."),
  tool("approve_alert", "Approve an alert."),
  namespace(
    "opencode",
    [
      pinned("opencode.session_create", "Create a session.\nReturns its ID."),
      tool("models", "List models."),
      namespace("session", [pinned("opencode.session.move", "Move a session.")]),
      namespace("worktree", [tool("list", "List worktrees.")], "Worktree tools."),
    ],
    "Manage OpenCode.",
  ),
  namespace("github", [tool("get_issue", "Get an issue."), tool("list_prs", "List pull requests.")]),
  namespace("browser", [], "Drive the desktop browser."),
]

describe("CodeModeCatalog.build", () => {
  test("lists tools with signatures, other top-level tools with a sentence each, and namespaces with their descriptions", () => {
    expect(listing(render(world))).toBe(
      [
        "## Tools",
        "",
        "- tools.read({",
        "  id: string,",
        "}): Promise<string> // Read a file.",
        "Other tools (look up the signature with `search(...)` before calling):",
        "- tools.approve_alert // Approve an alert.",
        "- tools.generate_image // Generate an image.",
        "",
        "## Namespaces",
        "",
        "A namespace is not a tool. Call `search({ namespace })` to find its tools.",
        "- github",
        "- opencode // Manage OpenCode. (more: search)",
        "  - tools.opencode.session.move({",
        "    id: string,",
        "  }): Promise<string> // Move a session.",
        "  - tools.opencode.session_create({",
        "    id: string,",
        "  }): Promise<string> // Create a session.",
        "    // Returns its ID.",
        "  - opencode.worktree // Worktree tools.",
      ].join("\n"),
    )
    expect(listing(render(world))).not.toContain("get_issue")
    expect(listing(render(world))).not.toContain("browser")
    expect(listing(render([namespace("github", [pinned("github.get_issue", "Get an issue.")])]))).toBe(
      [
        "## Namespaces",
        "",
        "A namespace is not a tool. Call `search({ namespace })` to find its tools.",
        "- github",
        "  - tools.github.get_issue({",
        "    id: string,",
        "  }): Promise<string> // Get an issue.",
      ].join("\n"),
    )
  })

  test("lists other top-level tools up to a size budget, so changes past it send nothing", () => {
    const many = Array.from({ length: 1_000 }, (_, index) =>
      tool(`plugin_${String(index).padStart(4, "0")}`, "Plugin. It does things."),
    )
    const lines = listing(render(many)).split("\n")
    expect(lines.slice(0, 4)).toEqual([
      "## Tools",
      "",
      "Other tools (look up the signature with `search(...)` before calling):",
      "- tools.plugin_0000 // Plugin.",
    ])
    expect(lines.at(-1)).toBe("More tools aren't listed here: find them with `search(...)`.")
    // About 2,000 tokens of lines, at 4 characters a token.
    const shown = lines.filter((line) => line.startsWith("- tools."))
    expect(shown.join("").length / 4).toBeLessThanOrEqual(2_000)
    expect(shown.length).toBeLessThan(1_000)
    expect(update(many, [...many, tool("plugin_9999", "Plugin.")])).toBeUndefined()
    expect(update(many, many.slice(0, -1))).toBeUndefined()
    // The marker comes and goes only when the list stops or starts fitting.
    const fitting = many.slice(0, shown.length)
    expect(update(fitting, many)).toBe(
      "Code Mode catalog updated.\n\n" +
        "Other tools (look up the signature with `search(...)` before calling):\n" +
        "More tools aren't listed here: find them with `search(...)`.",
    )
    expect(update(many, fitting)).toBe("Code Mode catalog updated.\n\nEvery other tool is listed now.")
  })

  test("keeps the first-registered other top-level tools within the budget, in an order that doesn't depend on load order", () => {
    const plugins = Array.from({ length: 400 }, (_, index) => ({
      ...tool(`a_plugin_${String(index).padStart(3, "0")}`, "Plugin."),
      order: 10 + index,
    }))
    const builtins = [
      { ...tool("generate_image", "Generate an image."), order: 1 },
      { ...tool("cd", "Change directory."), order: 0 },
    ]
    const text = listing(render([...plugins, ...builtins]))
    expect(text).toContain("- tools.cd // Change directory.\n- tools.generate_image // Generate an image.")
    expect(text).toContain("More tools aren't listed here")
    expect(text).not.toContain("a_plugin_399")
    // Within the budget, plugins loading in another order sends nothing. Past it, a new order can change which fit.
    const few = [...plugins.slice(0, 50), ...builtins]
    expect(
      update(
        few,
        few.map((entry) => ({ ...entry, order: 200 - entry.order })),
      ),
    ).toBeUndefined()
  })

  test("renders only the no-tools notice for an empty catalog", () => {
    expect(render([namespace("browser", [], "Drive the desktop browser.")])).toBe(
      "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.",
    )
  })

  test("reads a catalog stored before blocks in the new layout", () => {
    const legacy = {
      total: 6,
      namespaces: [
        { name: "classify", tools: ["classify"], entries: [] },
        { name: "github", tools: ["github.a", "github.b"], entries: [] },
        {
          name: "opencode",
          description: "Manage OpenCode.",
          tools: ["opencode.models", "opencode.session_create"],
          entries: [
            {
              path: "opencode.session_create",
              line: "  - tools.opencode.session_create({\n  id: string,\n}) // Create.\n    // More.",
            },
          ],
        },
        {
          name: "read",
          tools: ["read"],
          entries: [{ path: "read", line: "  - tools.read({\n  path: string,\n}) // Read.\n    // More." }],
        },
      ],
    }
    expect(listing(CodeModeInstructions.render(decode(legacy)))).toBe(
      [
        "## Tools",
        "",
        "- tools.read({",
        "  path: string,",
        "}) // Read.",
        "  // More.",
        "Other tools (look up the signature with `search(...)` before calling):",
        "- tools.classify",
        "",
        "## Namespaces",
        "",
        "A namespace is not a tool. Call `search({ namespace })` to find its tools.",
        "- github",
        "- opencode // Manage OpenCode. (more: search)",
        "  - tools.opencode.session_create({",
        "    id: string,",
        "  }) // Create.",
        "    // More.",
      ].join("\n"),
    )
    expect(decode({ total: 0, namespaces: [] })).toEqual(CodeModeCatalog.build({ tools: [] }))
  })
})

describe("CodeModeInstructions.update", () => {
  test("says nothing when unpinned tools change inside namespaces that already have some", () => {
    const github = namespace("github", [tool("get_issue", "Get an issue."), tool("search_code", "Search code.")])
    expect(update(world, [...world.filter((entry) => entry.name !== "github"), github])).toBeUndefined()
  })

  test("sends new and changed blocks grouped by kind, outside the namespace they sit under", () => {
    const current = [
      ...world.filter((entry) => entry.name !== "opencode"),
      namespace(
        "opencode",
        [
          pinned("opencode.session_create", "Create a session.\nReturns its ID."),
          pinned("opencode.models", "List models."),
          namespace("session", [pinned("opencode.session.move", "Move a session.")]),
          namespace("worktree", [tool("list", "List worktrees.")], "Worktree tools."),
        ],
        "Manage OpenCode.",
      ),
      namespace("linear", [tool("issue", "Get an issue.")]),
      tool("cd", "Change directory. It loads AGENTS.md."),
      tool("generate_image", "Generate or edit an image."),
    ]
    expect(update(world, current)).toBe(
      [
        "Code Mode catalog updated.",
        [
          "Added or updated tools (replaces any earlier signature):",
          "- tools.opencode.models({",
          "  id: string,",
          "}): Promise<string> // List models.",
        ].join("\n"),
        "Added or updated namespaces (replaces any earlier entry):\n- linear\n- opencode // Manage OpenCode.",
        "Other tools (look up the signature with `search(...)` before calling):\n- tools.cd // Change directory.\n- tools.generate_image // Generate or edit an image.",
      ].join("\n\n"),
    )
  })

  test("marks a namespace that stops showing all its tools, and back", () => {
    const github = (shown: boolean) => [
      namespace("github", [
        { ...pinned("github.get_issue", "Get an issue."), pinned: shown },
        pinned("github.create", "Create."),
      ]),
    ]
    expect(update(github(true), github(false))).toBe(
      [
        "Code Mode catalog updated.",
        "Added or updated namespaces (replaces any earlier entry):\n- github (more: search)",
        "Signatures removed (search before calling; the tool may be gone): tools.github.get_issue.",
      ].join("\n\n"),
    )
    expect(update(github(false), github(true))).toEndWith(
      "Added or updated namespaces (replaces any earlier entry):\n- github",
    )
  })

  test("names removed listings and folds a gone namespace's listings into it, nested ones included", () => {
    const current = [
      tool("approve_alert", "Approve an alert."),
      tool("generate_image", "Generate an image."),
      namespace("github", [tool("get_issue", "Get an issue.")]),
    ]
    expect(update(world, [pinned("read", "Read a file."), ...current])).toBe(
      "Code Mode catalog updated.\n\nNamespaces no longer available (do not call): `opencode`.",
    )
    // Unpinning a top-level tool replaces its line; removing an unlisted one names it.
    expect(update(world, [tool("read", "Read a file."), ...current.slice(1)])).toBe(
      [
        "Code Mode catalog updated.",
        "Other tools (look up the signature with `search(...)` before calling):\n- tools.read // Read a file.",
        "No longer listed (search before calling; the tool may be gone): tools.approve_alert.",
        "Namespaces no longer available (do not call): `opencode`.",
      ].join("\n\n"),
    )
    const withoutWorktree = world.map((entry) =>
      entry.name === "opencode" && entry.type === "namespace"
        ? { ...entry, tools: entry.tools.filter((item) => item.name !== "worktree") }
        : entry,
    )
    expect(update(world, withoutWorktree)).toBe(
      "Code Mode catalog updated.\n\nNamespace entries removed (search before calling): `opencode.worktree`.",
    )
    const dashed = (pinnedTool: boolean) =>
      namespace("context-7", [
        { ...tool("resolve", "Resolve."), signature: 'tools["context-7"].resolve()', pinned: pinnedTool },
        tool("query", "Query."),
      ])
    expect(update([dashed(true)], [dashed(false)])).toBe(
      "Code Mode catalog updated.\n\n" +
        "Added or updated namespaces (replaces any earlier entry):\n- context-7\n\n" +
        'Signatures removed (search before calling; the tool may be gone): tools["context-7"].resolve.',
    )
    expect(
      update(
        world,
        world.filter((entry) => entry.type === "namespace"),
      ),
    ).toContain("No other tools are listed now.")
  })

  test("keeps a nested namespace's tools when only its own line goes", () => {
    const session = (description?: string) => [
      namespace(
        "opencode",
        [
          pinned("opencode.models", "List models."),
          namespace("session", [pinned("opencode.session.move", "Move a session.")], description),
        ],
        "Manage OpenCode.",
      ),
    ]
    expect(update(session("Sessions."), session())).toBe(
      "Code Mode catalog updated.\n\nNamespace entries removed (search before calling): `opencode.session`.",
    )
    expect(update(session(), session("Sessions."))).toBe(
      "Code Mode catalog updated.\n\nAdded or updated namespaces (replaces any earlier entry):\n- opencode.session // Sessions.",
    )
  })

  test("tells the model to search, not to stop calling, when a nested namespace with only unlisted tools loses its line", () => {
    const deep = (description?: string) => [
      namespace("a", [namespace("b", [namespace("c", [tool("run", "Run.")], description)], "B tools.")], "A tools."),
    ]
    expect(update(deep("C tools."), deep())).toBe(
      "Code Mode catalog updated.\n\nNamespace entries removed (search before calling): `a.b.c`.",
    )
    // With the top-level namespace gone, its nested ones go with it.
    expect(update(deep("C tools."), [tool("other", "Other.")])).toContain(
      "Namespaces no longer available (do not call): `a`.",
    )
  })

  test("restates the whole catalog when its header changed or either side is empty", () => {
    const catalog = CodeModeCatalog.build({ tools: world })
    expect(CodeModeInstructions.update(withHeader(catalog, "# Code Mode\n\nOlder wording."), catalog)).toBe(
      `Code Mode catalog updated. This catalog replaces the previous one:\n\n${render(world)}`,
    )
    expect(update([], world)).toContain("This catalog replaces the previous one:\n\n# Code Mode")
    expect(update(world, [])).toContain("No Code Mode tools are currently available.")
  })
})

// What the model holds after reading a catalog and its updates: block text by key. Upserts are block texts (sent one
// level up when they sit under a namespace) and removals name keys, so reading is a total inverse of rendering.
type Belief = Map<string, string>

function keyOf(line: string) {
  const tool = /^ {0,2}- (tools(?:\.[\w$]+|\["[^"]+"\])+)(?:\(| \/\/|$)/.exec(line)?.[1]
  if (tool !== undefined) return `tool:${path(tool)}`
  if (line.startsWith("Other tools (look up")) return "other"
  if (line.startsWith("More tools aren't listed here")) return "more"
  const name = /^ {0,2}- ([\w.-]+)(?: \/\/| \(|$)/.exec(line)?.[1]
  if (name !== undefined) return `namespace:${name}`
  throw new Error(`not a listing: ${line}`)
}

function path(expression: string) {
  return [...expression.matchAll(/\.([\w$]+)|\["([^"]+)"\]/g)].map((match) => match[1] ?? match[2]).join(".")
}

const starts = (line: string) =>
  /^ {0,2}- /.test(line) || line.startsWith("Other tools (look up") || line.startsWith("More tools aren't listed here")
// A top-level tool listed without its signature.
const unlisted = (text: string) => /^- tools(?:\.[\w$]+|\["[^"]+"\])+(?: \/\/|$)/.test(text)

function blocks(lines: ReadonlyArray<string>, indented: boolean) {
  const result: Array<[string, string]> = []
  for (const line of lines) {
    if (starts(line)) result.push([keyOf(line), line])
    else if (result.length === 0) throw new Error(`no listing before: ${JSON.stringify(lines)}`)
    else result[result.length - 1]![1] += `\n${line}`
  }
  // Updates send nested blocks one level up; the catalog shows them under their namespace.
  return result.map(([key, text]): [string, string] => [
    key,
    !indented && key !== "other" && key !== "more" && key.slice(key.indexOf(":") + 1).includes(".")
      ? text.replace(/^/gm, "  ")
      : text,
  ])
}

function read(belief: Belief, text: string) {
  if (text === "") return
  if (text.includes("No Code Mode tools are currently available")) return belief.clear()
  if (text.startsWith("# Code Mode") || text.includes("This catalog replaces the previous one:")) {
    belief.clear()
    const lines = listing(text)
      .split("\n")
      .filter((line) => line !== "" && !line.startsWith("## ") && !line.startsWith("A namespace is not a tool."))
    for (const [key, block] of blocks(lines, true)) belief.set(key, block)
    return
  }
  for (const paragraph of text.split("\n\n")) {
    const [first = "", ...rest] = paragraph.split("\n")
    if (first.startsWith("Added or updated")) for (const [key, block] of blocks(rest, false)) belief.set(key, block)
    if (first.startsWith("Other tools (look up"))
      for (const [key, block] of blocks(paragraph.split("\n"), false)) belief.set(key, block)
    if (first === "No other tools are listed now.")
      for (const [key, block] of [...belief])
        if (key === "other" || key === "more" || unlisted(block)) belief.delete(key)
    if (first === "Every other tool is listed now.") belief.delete("more")
    if (first.startsWith("No longer listed ("))
      for (const match of first.matchAll(/tools(?:\.[\w$]+|\["[^"]+"\])+/g)) belief.delete(`tool:${path(match[0])}`)
    if (first.startsWith("Signatures removed"))
      for (const match of first.matchAll(/tools(?:\.[\w$]+|\["[^"]+"\])+/g)) belief.delete(`tool:${path(match[0])}`)
    if (first.startsWith("Namespace entries removed"))
      for (const match of first.matchAll(/`([^`]+)`/g)) belief.delete(`namespace:${match[1]}`)
    if (first.startsWith("Namespaces no longer available"))
      for (const match of first.matchAll(/`([^`]+)`/g))
        for (const key of [...belief.keys()])
          if (
            key === `namespace:${match[1]}` ||
            key.startsWith(`namespace:${match[1]}.`) ||
            key.startsWith(`tool:${match[1]}.`)
          )
            belief.delete(key)
  }
}

const sorted = (belief: Belief) => [...belief].toSorted(([left], [right]) => (left < right ? -1 : 1))

/**
 * The catalog's spec. For seeded random sequences of inventory changes (top-level and namespaced tools added, removed,
 * renamed, pinned, unpinned, or with a new signature or description; namespaces and nested namespaces added, removed or
 * redescribed, including a nested one losing its description while its tools stay; bursts past the size budget; an empty catalog; a header change; a client detaching and attaching again
 * between two steps), at every step:
 * 1. Reading the baseline and every update gives exactly the blocks a fresh render shows.
 * 2. Rendering is readable back into the blocks it came from.
 * 3. An update says something exactly when something visible changed; when it says nothing, the render is the same.
 * 4. Only pinned tools are shown with a signature.
 * 5. A namespace is marked exactly when it shows some of its tools but not all.
 * 6. The "more tools" line shows exactly when some unpinned top-level tools aren't listed, and the listed ones stay
 *    within about 2,000 tokens.
 * 7. Fewer than 10% of updates restate the whole catalog.
 */
test("catalog updates match a fresh catalog", () => {
  // A small deterministic PRNG keeps failures reproducible from the printed seed.
  const random = (seed: number) => () => {
    seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648
    return seed / 2_147_483_648
  }
  type State = { version: number; pinned: boolean; description: string }
  type Space = { description?: string; tools: Map<string, State>; nested: Map<string, Space> }
  const tools = (space: Space, parent: string): CodeModeCatalog.Inventory["tools"] => [
    ...[...space.tools].map(([name, state]) => ({
      type: "tool" as const,
      name,
      description: state.description,
      pinned: state.pinned,
      signature: `${toolExpression(`${parent}${name}`)}({\n  v${state.version}: string,\n}): Promise<string>`,
    })),
    ...[...space.nested].map(([name, nested]) => ({
      type: "namespace" as const,
      name,
      ...(nested.description === undefined ? {} : { description: nested.description }),
      tools: tools(nested, `${parent}${name}.`),
    })),
  ]
  const signatures = (space: Space, parent: string): ReadonlyArray<[string, boolean]> => [
    ...[...space.tools].map(([key, item]): [string, boolean] => [
      `- ${toolExpression(`${parent}${key}`)}({`,
      item.pinned,
    ]),
    ...[...space.nested].flatMap(([key, nested]) => signatures(nested, `${parent}${key}.`)),
  ]
  // Each listed namespace, and whether some of its own tools (or those of nested ones folded into it) aren't shown.
  const has = (space: Space): boolean => space.tools.size > 0 || [...space.nested.values()].some(has)
  const folded = (space: Space): ReadonlyArray<State> => [
    ...space.tools.values(),
    ...[...space.nested.values()].flatMap((nested) => (nested.description ? [] : folded(nested))),
  ]
  const markers = (space: Space, parent: string): ReadonlyArray<[string, boolean]> =>
    [...space.nested].flatMap(([key, nested]) => [
      ...(has(nested) && (parent === "" || nested.description)
        ? [
            [
              `${parent}${key}`,
              folded(nested).some((item) => !item.pinned) && folded(nested).some((item) => item.pinned),
            ] as [string, boolean],
          ]
        : []),
      ...markers(nested, `${parent}${key}.`),
    ])
  const counts = { replacements: 0, updates: 0, steps: 0, overBudget: 0 }
  for (const seed of Array.from({ length: 300 }, (_, index) => index + 1)) {
    const next = random(seed)
    const pick = <A>(items: ReadonlyArray<A>) => items[Math.floor(next() * items.length)]!
    const root: Space = {
      tools: new Map([
        ["read", { version: 0, pinned: true, description: "Read a file.\nWith pages." }],
        ["cd", { version: 0, pinned: false, description: "Change directory." }],
      ]),
      nested: new Map([
        [
          "opencode",
          {
            description: "Manage OpenCode.",
            tools: new Map([["session_create", { version: 0, pinned: true, description: "Create a session." }]]),
            nested: new Map(),
          },
        ],
      ]),
    }
    let header = CodeModeCatalog.header
    const build = () => withHeader(CodeModeCatalog.build({ tools: tools(root, "") }), header)
    let previous = build()
    const belief: Belief = new Map()
    read(belief, CodeModeInstructions.render(previous))
    for (const step of Array.from({ length: 25 }, (_, index) => index)) {
      const top = pick(["opencode", "github", "cua-driver", "machine"])
      const space = pick([root, root, root.nested.get(top), root.nested.get(top)?.nested.get("session")])
      const name = pick(["read", "cd", "classify", "generate_image", "approve_alert", "plugin_tool", "t1", "t2"])
      const state = space?.tools.get(name)
      const change = pick([
        "add",
        "add",
        "remove",
        "rename",
        "pin",
        "signature",
        "description",
        "namespace",
        "namespace",
        "namespace-description",
        "nested",
        "nested-description",
        "burst",
        "clear",
        "header",
        "detach",
      ])
      if (change === "add" && space !== undefined && state === undefined)
        space.tools.set(name, { version: 0, pinned: next() < 0.3, description: `${name} tool` })
      if (change === "remove" && state !== undefined) space?.tools.delete(name)
      if (change === "rename" && state !== undefined) {
        space?.tools.delete(name)
        space?.tools.set(`${name}_v${step}`, state)
      }
      if (change === "pin" && state !== undefined) state.pinned = !state.pinned
      if (change === "signature" && state !== undefined) state.version += 1
      if (change === "description" && state !== undefined) state.description = `${name} ${step}\nline ${step}`
      if (change === "namespace" && root.nested.has(top)) root.nested.delete(top)
      else if (change === "namespace")
        root.nested.set(top, {
          ...(next() < 0.5 ? { description: `${top} tools` } : {}),
          tools: new Map([[name, { version: 0, pinned: next() < 0.3, description: name }]]),
          nested: new Map(),
        })
      if (change === "namespace-description" && root.nested.has(top)) {
        const target = root.nested.get(top)!
        target.description = next() < 0.3 ? undefined : `${top} ${step}`
      }
      if (change === "nested" && root.nested.has(top)) {
        const parent = root.nested.get(top)!
        if (parent.nested.has("session") && next() < 0.5) parent.nested.delete("session")
        else
          parent.nested.set("session", {
            ...(next() < 0.5 ? { description: `Sessions ${step}` } : {}),
            tools: new Map([["move", { version: step, pinned: next() < 0.5, description: "Move." }]]),
            nested: new Map(),
          })
      }
      // A nested namespace gains or loses its own line while its tools stay.
      const session = root.nested.get(top)?.nested.get("session")
      if (change === "nested-description" && session !== undefined)
        session.description = session.description === undefined ? `Sessions ${step}` : undefined
      if (change === "burst")
        for (const index of Array.from({ length: 50 }, (_, item) => item))
          root.tools.set(`burst_${step}_${index}`, {
            version: 0,
            pinned: false,
            description: `Burst ${"tool ".repeat(60)}.`,
          })
      if (change === "clear" && next() < 0.3) {
        root.tools.clear()
        root.nested.clear()
      }
      if (change === "header")
        header = CodeModeCatalog.header.replace("# Code Mode\n\n", `# Code Mode\n\nDeploy ${step}.\n\n`)
      // A client that detaches and attaches again between two steps.
      const detached = change === "detach" ? root.nested.get(top) : undefined
      if (detached !== undefined) root.nested.delete(top)

      const snapshot = () => ({
        current: build(),
        expected: signatures(root, ""),
        marked: markers(root, ""),
        unpinned: [...root.tools.values()].filter((item) => !item.pinned).length,
      })
      const steps = detached === undefined ? [snapshot()] : [snapshot(), (root.nested.set(top, detached), snapshot())]
      for (const { current, expected, marked, unpinned } of steps) {
        const context = `seed ${seed}, step ${step}, ${change} ${top}.${name}`
        const text = CodeModeInstructions.update(previous, current)
        const same =
          JSON.stringify(previous.blocks) === JSON.stringify(current.blocks) &&
          (previous.header === current.header || current.blocks.length === 0)
        // Nothing is said exactly when nothing visible changed, so a silent change never leaves a stale baseline.
        expect({ context, silent: text === undefined }).toEqual({ context, silent: same })
        if (text === undefined)
          expect({ context, rendered: CodeModeInstructions.render(current) }).toEqual({
            context,
            rendered: CodeModeInstructions.render(previous),
          })
        counts.steps += 1
        if (
          text !== undefined &&
          previous.blocks.length > 0 &&
          current.blocks.length > 0 &&
          previous.header === current.header
        ) {
          counts.updates += 1
          if (text.includes("This catalog replaces the previous one:")) counts.replacements += 1
        }
        read(belief, text ?? "")
        const fresh: Belief = new Map()
        const rendered = CodeModeInstructions.render(current)
        read(fresh, rendered)
        expect({ context, belief: sorted(belief) }).toEqual({ context, belief: sorted(fresh) })
        expect({ context, blocks: sorted(fresh) }).toEqual({
          context,
          blocks: sorted(new Map(current.blocks.map((block) => [CodeModeCatalog.key(block), block.text]))),
        })
        const others = rendered.split("\n").filter((line) => /^- tools\S* \/\/ /.test(line) && !line.includes("("))
        const more = rendered.includes("More tools aren't listed here")
        expect({ context, more }).toEqual({ context, more: others.length < unpinned })
        expect(others.join("").length / 4).toBeLessThanOrEqual(2_000)
        if (more) counts.overBudget += 1
        // Only pinned tools are shown with a signature.
        for (const [name, hidden] of marked) {
          const line = rendered
            .split("\n")
            .find((item) => new RegExp(`^ {0,2}- ${name.replace(/\./g, "\\.")}( |$)`).test(item))
          expect({ context, name, hidden: / \(more: search\)$/.test(line ?? "") }).toEqual({
            context,
            name,
            hidden,
          })
        }
        for (const [signature, listed] of expected)
          expect({ context, signature, listed: rendered.includes(signature) }).toEqual({ context, signature, listed })
        previous = current
      }
    }
  }
  // Most updates must be deltas; a replacement restates everything and would hide a missing delta.
  expect(counts.replacements / counts.updates).toBeLessThan(0.1)
  // Bursts take the list past its budget in a good share of steps.
  expect(counts.overBudget).toBeGreaterThan(counts.steps / 10)
})
