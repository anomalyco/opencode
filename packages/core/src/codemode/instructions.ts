export * as CodeModeInstructions from "./instructions.js"

import { searchSignature, toolExpression } from "@opencode/codemode"
import { Effect, Schema } from "effect"
import { Instructions } from "../instructions/index.js"
import { CodeModeCatalog } from "./catalog.js"

// prettier-ignore
const prompt = (hasMoreTools: boolean) => `# Code Mode

The tools listed below${hasMoreTools ? ", and \`search\`," : ""} cannot be called directly: they only work as JavaScript inside the \`execute\` tool. Every other tool you have is a normal tool call: call it directly, never inside \`execute\`.

${hasMoreTools ? `The catalog is partial. Before calling a tool that is not listed below, find it with the global \`search(...)\` function. Do not guess tool names. Each result's \`path\` is the complete call expression: write it out as code, for example \`await tools.ns.tool_name({ ... })\`. Do not use it as a key such as \`tools[path]\`.

- ${searchSignature}` : "The catalog is complete. Do not guess tool names."}

## Code Mode tools (call only inside \`execute\`)`

// Sent once, when tools arrive that the catalog cannot list in full, so the model learns about `search`.
// prettier-ignore
const searchNote = `You can also look up tools that aren't listed with the global \`search(...)\` function inside \`execute\`. Before calling a tool that is not listed, find it this way. Do not guess tool names. Each result's \`path\` is the complete call expression: write it out as code, for example \`await tools.ns.tool_name({ ... })\`. Do not use it as a key such as \`tools[path]\`.

- ${searchSignature}`

const UPDATE_BUDGET = 1_000

export function render(catalog: CodeModeCatalog.Summary) {
  if (catalog.total === 0)
    return "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool."

  const tools = catalog.namespaces.flatMap((namespace) => [
    CodeModeCatalog.namespaceLine(namespace),
    ...namespace.entries.map((entry) => entry.line),
  ])

  return `${prompt(!complete(catalog))}

${tools.join("\n")}`
}

// An update names what changed for the model: namespaces and tools that came or went, signatures it was shown
// that changed, even if they are no longer shown, and existing tools shown now but not before, such as newly pinned
// ones. Shown tools dropping out because other namespaces came is left out.
// Signatures for tools added to existing namespaces share a fixed budget while the catalog is partial, and the rest are counted.
export function update(
  previous: CodeModeCatalog.Summary,
  current: CodeModeCatalog.Summary,
  lookup: (path: string) => CodeModeCatalog.Listing | undefined,
) {
  const replacement = `The Code Mode tool catalog has changed. This catalog supersedes the previous Code Mode tool catalog.

${render(current)}`
  if (current.total === 0 || previous.total === 0) return replacement

  const namespaces = Instructions.diffByKey(
    previous.namespaces,
    current.namespaces,
    (namespace) => namespace.name,
    (before, after) => before.description !== after.description,
  )
  // A namespace whose description changed is restated as if new.
  const restated = [...namespaces.added, ...namespaces.changed.map((change) => change.current)]
  const restatedNames = new Set(restated.map((item) => item.name))
  const unchanged = new Set(
    current.namespaces.map((namespace) => namespace.name).filter((name) => !restatedNames.has(name)),
  )
  const kept = (path: string) => unchanged.has(path.split(".", 1)[0] ?? path)
  const before = new Set(previous.namespaces.flatMap((namespace) => namespace.tools))
  const after = new Set(current.namespaces.flatMap((namespace) => namespace.tools))
  const added = [...after].filter((path) => kept(path) && !before.has(path))
  const removed = [...before].filter((path) => kept(path) && !after.has(path))
  const shownBefore = new Set(previous.namespaces.flatMap((namespace) => namespace.entries.map((entry) => entry.path)))
  const changed = [
    ...previous.namespaces
      .flatMap((namespace) => namespace.entries)
      .filter((entry) => kept(entry.path) && after.has(entry.path))
      .flatMap((entry) => {
        const listing = lookup(entry.path)
        return listing === undefined || listing.line === entry.line ? [] : [listing]
      }),
    ...current.namespaces
      .flatMap((namespace) => namespace.entries)
      .filter((entry) => kept(entry.path) && before.has(entry.path) && !shownBefore.has(entry.path)),
  ]
  const parts = ["The Code Mode tool catalog has changed."]
  if (restated.length > 0) {
    parts.push(
      [
        "New tools are available:",
        ...restated.flatMap((namespace) => [
          CodeModeCatalog.namespaceLine(namespace),
          ...namespace.entries.map((entry) => entry.line),
        ]),
      ].join("\n"),
    )
  }
  if (added.length > 0) {
    const shown = fit(added, lookup, complete(current) ? Infinity : UPDATE_BUDGET)
    const rest = added.length - shown.length
    parts.push(
      [
        "New tools are available in addition to those previously listed:",
        ...shown.map((entry) => entry.line),
        ...(rest === 0 ? [] : [`  - ${rest} more; search for them`]),
      ].join("\n"),
    )
  }
  if (complete(previous) && !complete(current)) parts.push(searchNote)
  if (changed.length > 0) {
    parts.push(
      ["Changed tool listings supersede the previously listed ones:", ...changed.map((entry) => entry.line)].join("\n"),
    )
  }
  if (removed.length > 0) {
    parts.push(
      `The following tools are no longer available and must not be called: ${removed.map(toolExpression).join(", ")}.`,
    )
  }
  if (namespaces.removed.length > 0) {
    parts.push(
      `The following tool namespaces are no longer available and must not be used: ${namespaces.removed
        .map((namespace) => `\`${namespace.name}\``)
        .join(", ")}.`,
    )
  }
  if (parts.length === 1) return undefined
  const delta = parts.join("\n\n")
  if (delta.length < replacement.length) return delta
  return replacement
}

function complete(catalog: CodeModeCatalog.Summary) {
  return catalog.namespaces.every((namespace) => namespace.entries.length === namespace.tools.length)
}

/** The leading listings whose cost fits `budget`, looked up only until it is spent. */
function fit(
  paths: ReadonlyArray<string>,
  lookup: (path: string) => CodeModeCatalog.Listing | undefined,
  budget: number,
) {
  const listings: CodeModeCatalog.Listing[] = []
  let total = 0
  for (const path of paths) {
    const listing = lookup(path)
    if (listing === undefined) continue
    total += CodeModeCatalog.cost(listing.line)
    if (total > budget) break
    listings.push(listing)
  }
  return listings
}

const key = Instructions.Key.make("core/codemode")
const codec = Schema.toCodecJson(CodeModeCatalog.Summary)

const removedText = () =>
  "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls."

const removedList = Instructions.make({
  key,
  codec,
  read: Effect.succeed(Instructions.removed),
  render: {
    initial: render,
    changed: (previous, current) => update(previous, current, () => undefined),
    removed: removedText,
  },
})

const instructionLists = new WeakMap<CodeModeCatalog.Inventory, Instructions.List>()

export const make = (inventory?: CodeModeCatalog.Inventory): Instructions.List => {
  if (inventory === undefined) return removedList
  const cached = instructionLists.get(inventory)
  if (cached !== undefined) return cached
  const catalog = CodeModeCatalog.summarize(inventory)
  const list = Instructions.make({
    key,
    codec,
    read: Effect.succeed(catalog),
    render: {
      initial: render,
      // Rendered once, against the inventory that produced `current`, and stored with the update.
      changed: (previous, current) => update(previous, current, CodeModeCatalog.lookup(inventory)),
      removed: removedText,
    },
  })
  instructionLists.set(inventory, list)
  return list
}
