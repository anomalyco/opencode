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

// Sent when the catalog stops listing every tool, so the model learns about `search`.
// prettier-ignore
const searchNote = `You can also look up tools that aren't listed with the global \`search(...)\` function inside \`execute\`. Before calling a tool that is not listed, find it this way. Do not guess tool names. Each result's \`path\` is the complete call expression: write it out as code, for example \`await tools.ns.tool_name({ ... })\`. Do not use it as a key such as \`tools[path]\`.

- ${searchSignature}`

export function render(catalog: CodeModeCatalog.Summary) {
  if (catalog.total === 0)
    return "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool."

  const tools = catalog.namespaces.flatMap((namespace) => {
    return [CodeModeCatalog.namespaceLine(namespace), ...namespace.entries.map((entry) => entry.line)]
  })

  return `${prompt(!complete(catalog))}

${tools.join("\n")}`
}

// An update describes exactly how the rendered catalog changed: namespaces that came or went, namespace lines whose
// count, shown count or description changed, listings shown now that were not shown or read differently before,
// listings no longer shown, and tools that are gone. Tools that are not shown arrive only through their namespace's count.
export function update(previous: CodeModeCatalog.Summary, current: CodeModeCatalog.Summary) {
  const replacement = `The Code Mode tool catalog has changed. This catalog supersedes the previous Code Mode tool catalog.

${render(current)}`
  if (current.total === 0 || previous.total === 0) return replacement

  const namespaces = Instructions.diffByKey(
    previous.namespaces,
    current.namespaces,
    (namespace) => namespace.name,
    (before, after) => CodeModeCatalog.namespaceLine(before) !== CodeModeCatalog.namespaceLine(after),
  )
  const added = new Set(namespaces.added.map((namespace) => namespace.name))
  const gone = new Set(namespaces.removed.map((namespace) => namespace.name))
  const after = new Set(current.namespaces.flatMap((namespace) => namespace.tools))
  const shownBefore = new Map(
    previous.namespaces.flatMap((namespace) => namespace.entries.map((entry) => [entry.path, entry.line] as const)),
  )
  const shownNow = current.namespaces
    .filter((namespace) => !added.has(namespace.name))
    .flatMap((namespace) => namespace.entries)
    .filter((entry) => shownBefore.get(entry.path) !== entry.line)
  const listed = shownNow.filter((entry) => !shownBefore.has(entry.path))
  const changed = shownNow.filter((entry) => shownBefore.has(entry.path))
  const shownAfter = new Set(current.namespaces.flatMap((namespace) => namespace.entries.map((entry) => entry.path)))
  const unlisted = [...shownBefore.keys()].filter((path) => after.has(path) && !shownAfter.has(path))
  const removed = previous.namespaces
    .filter((namespace) => !gone.has(namespace.name))
    .flatMap((namespace) => namespace.tools)
    .filter((path) => !after.has(path))
  const parts = ["The Code Mode tool catalog has changed."]
  if (namespaces.added.length > 0) {
    parts.push(
      [
        "New tools are available:",
        ...namespaces.added.flatMap((namespace) => [
          CodeModeCatalog.namespaceLine(namespace),
          ...namespace.entries.map((entry) => entry.line),
        ]),
      ].join("\n"),
    )
  }
  if (namespaces.changed.length > 0) {
    parts.push(
      [
        "Changed namespace headers supersede the previous ones; tool listings already shown still apply:",
        ...namespaces.changed.map((change) => CodeModeCatalog.namespaceLine(change.current)),
      ].join("\n"),
    )
  }
  if (listed.length > 0) {
    parts.push(
      ["These tools are now listed in addition to those previously listed:", ...listed.map((entry) => entry.line)].join(
        "\n",
      ),
    )
  }
  if (complete(previous) && !complete(current)) parts.push(searchNote)
  if (changed.length > 0) {
    parts.push(
      ["Changed tool listings supersede the previously listed ones:", ...changed.map((entry) => entry.line)].join("\n"),
    )
  }
  if (unlisted.length > 0) {
    parts.push(
      `The following tools are still available but no longer listed, so find their current signatures with \`search\` before calling them: ${unlisted.map(toolExpression).join(", ")}.`,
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

const key = Instructions.Key.make("core/codemode")
const codec = Schema.toCodecJson(CodeModeCatalog.Summary)

export const make = (inventory?: CodeModeCatalog.Inventory): Instructions.List => {
  const catalog = inventory === undefined ? Instructions.removed : CodeModeCatalog.summarize(inventory)
  return Instructions.make({
    key,
    codec,
    read: Effect.succeed(catalog),
    render: {
      initial: render,
      changed: update,
      removed: () =>
        "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls.",
    },
  })
}
