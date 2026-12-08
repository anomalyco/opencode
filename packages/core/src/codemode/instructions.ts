export * as CodeModeInstructions from "./instructions.js"

import { toolExpression } from "@opencode/codemode"
import { Effect, Schema } from "effect"
import { Instructions } from "../instructions/index.js"
import { CodeModeCatalog } from "./catalog.js"

const empty =
  "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool."

export function render(catalog: CodeModeCatalog.Catalog) {
  if (catalog.blocks.length === 0) return empty
  const text = (blocks: ReadonlyArray<CodeModeCatalog.Block>) => blocks.map((block) => block.text).join("\n")
  return [
    catalog.header,
    ...section("## Tools\n", text(catalog.blocks.filter(standalone))),
    ...section(
      "## Namespaces\n\nA namespace is not a tool. Call `search({ namespace })` to find its tools.",
      text(catalog.blocks.filter((block) => !standalone(block))),
    ),
  ].join("\n\n")
}

const standalone = (block: CodeModeCatalog.Block) =>
  block._tag === "other" ||
  block._tag === "unlisted" ||
  block._tag === "more" ||
  (block._tag === "tool" && block.path.length === 1)

// Changed and new blocks are sent as they are and removed ones by name, so the model ends up with exactly the blocks
// a fresh catalog shows. A changed header or an empty side restates the whole catalog instead.
export function update(previous: CodeModeCatalog.Catalog, current: CodeModeCatalog.Catalog) {
  if (previous.blocks.length === 0 && current.blocks.length === 0) return undefined
  const replacement = `Code Mode catalog updated. This catalog replaces the previous one:\n\n${render(current)}`
  if (previous.blocks.length === 0 || current.blocks.length === 0 || previous.header !== current.header)
    return replacement
  const before = new Map(previous.blocks.map((block) => [CodeModeCatalog.key(block), block.text]))
  const after = new Set(current.blocks.map(CodeModeCatalog.key))
  const upserted = current.blocks.filter((block) => before.get(CodeModeCatalog.key(block)) !== block.text)
  const removed = previous.blocks.filter((block) => !after.has(CodeModeCatalog.key(block)))
  // A namespace is gone, taking the blocks under it along, only when its top-level namespace is. A nested one whose line
  // went under a listed top-level namespace may have been removed or may only have lost its description: the blocks
  // can't tell, so the model is told to search instead of not to call.
  const listedTop = new Set(
    current.blocks.flatMap((block) => (block._tag === "namespace" && block.path.length === 1 ? block.path : [])),
  )
  const dropped = removed.flatMap((block) => (block._tag === "namespace" ? [block.path] : []))
  const gone = dropped.filter((path) => !listedTop.has(path[0]!)).map((path) => path.join("."))
  const unlistedEntries = dropped.filter((path) => listedTop.has(path[0]!)).map((path) => path.join("."))
  // Named once: a gone namespace's nested ones go with it.
  const outer = gone.filter((name) => !gone.some((parent) => name.startsWith(`${parent}.`)))
  const kept = removed.filter(
    (block) =>
      block._tag === "other" ||
      block._tag === "more" ||
      !gone.some((name) => block.path.join(".").startsWith(`${name}.`)),
  )
  // Sent on their own, outside the namespace they sit under.
  const listed = (tag: "tool" | "namespace") =>
    upserted.flatMap((block) =>
      block._tag === tag ? [block.path.length === 1 ? block.text : block.text.replace(/^ {2}/gm, "")] : [],
    )
  const names = (tag: "tool" | "unlisted", show: (path: string) => string) =>
    kept.flatMap((block) => (block._tag === tag ? [show(block.path.join("."))] : [])).join(", ")
  const heading = current.blocks.find((block) => block._tag === "other")
  // Other tools are restated under their heading; with the heading gone, every line under it went too.
  const others = upserted.filter(
    (block) => block._tag === "unlisted" || block._tag === "other" || block._tag === "more",
  )
  const unlisted = heading === undefined ? "" : names("unlisted", toolExpression)
  const parts = [
    "Code Mode catalog updated.",
    ...section("Added or updated tools (replaces any earlier signature):", listed("tool").join("\n")),
    ...section("Added or updated namespaces (replaces any earlier entry):", listed("namespace").join("\n")),
    ...(heading === undefined || others.length === 0
      ? []
      : [
          [
            heading.text,
            ...others.flatMap((block) => (block._tag === "unlisted" ? [block.text] : [])),
            ...others.flatMap((block) => (block._tag === "more" ? [block.text] : [])),
          ].join("\n"),
        ]),
    ...(heading !== undefined && kept.some((block) => block._tag === "more")
      ? ["Every other tool is listed now."]
      : []),
    ...(heading === undefined && kept.some((block) => block._tag === "other")
      ? ["No other tools are listed now."]
      : []),
    ...section("No longer listed (search before calling; the tool may be gone):", unlisted, " ", "."),
    ...section(
      "Signatures removed (search before calling; the tool may be gone):",
      names("tool", toolExpression),
      " ",
      ".",
    ),
    ...section(
      "Namespaces no longer available (do not call):",
      outer.map((name) => `\`${name}\``).join(", "),
      " ",
      ".",
    ),
    ...section(
      "Namespace entries removed (search before calling):",
      unlistedEntries.map((name) => `\`${name}\``).join(", "),
      " ",
      ".",
    ),
  ]
  if (parts.length === 1) return undefined
  const text = parts.join("\n\n")
  return text.length < replacement.length ? text : replacement
}

const section = (title: string, body: string, separator = "\n", end = "") =>
  body === "" ? [] : [`${title}${separator}${body}${end}`]

const key = Instructions.Key.make("core/codemode")
const codec = Schema.toCodecJson(CodeModeCatalog.Catalog)

export const make = (inventory?: CodeModeCatalog.Inventory): Instructions.List =>
  Instructions.make({
    key,
    codec,
    read: Effect.succeed(inventory === undefined ? Instructions.removed : CodeModeCatalog.build(inventory)),
    render: {
      initial: render,
      changed: update,
      removed: () =>
        "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls.",
    },
    // An update says nothing only when the rendered catalog is the same, such as a stored legacy value.
    advanceUntold: true,
  })
