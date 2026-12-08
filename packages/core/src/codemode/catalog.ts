export * as CodeModeCatalog from "./catalog.js"

import { searchSignature } from "@opencode/codemode"
import { Schema, SchemaGetter } from "effect"

export type Tool = {
  readonly type: "tool"
  readonly name: string
  readonly description: string
  /** Read only for pinned tools, the only ones the catalog lists with a signature. */
  readonly signature: string
  readonly pinned?: boolean
  /** Registration order: OpenCode's own plugins register before others, so their tools come first. */
  readonly order?: number
}

export type Namespace = {
  readonly type: "namespace"
  readonly name: string
  readonly description?: string
  readonly tools: ReadonlyArray<Tool | Namespace>
}

export type Inventory = {
  readonly tools: ReadonlyArray<Tool | Namespace>
}

const Path = Schema.Array(Schema.String)
const Block = Schema.Union([
  Schema.TaggedStruct("tool", { path: Path, text: Schema.String }),
  Schema.TaggedStruct("namespace", { path: Path, text: Schema.String }),
  // Names the top-level tools listed without signatures.
  Schema.TaggedStruct("other", { text: Schema.String }),
])
export type Block = typeof Block.Type

const Rendered = Schema.Struct({ header: Schema.String, blocks: Schema.Array(Block) }).pipe(
  Schema.brand("CodeModeCatalog.Catalog"),
)
/**
 * Exactly the text the model was shown, so an update is a diff of two stored values. Built only by `build` or by
 * decoding a stored one. No blocks means no tools.
 */
export type Catalog = typeof Rendered.Type

/** Identifies a block across catalogs: an update replaces or retracts blocks by key. */
export const key = (block: Block) => (block._tag === "other" ? "other" : `${block._tag}:${block.path.join(".")}`)

// prettier-ignore
export const header = `# Code Mode

The tools and namespaces below, and \`search\`, cannot be called directly: they only work as JavaScript inside \`execute\`. Every other tool you have is a normal tool call: call it directly, never inside \`execute\`.

Tools with signatures below are ready to call on \`tools\` with \`await\`. For any other tool (standalone tools without signatures, or tools in a namespace) call \`search(...)\` first and use the exact \`path\` and \`signature\` it returns, for example \`await tools.github.get_issue({ ... })\`. Search before saying you can't do something. Never guess names or arguments.

- ${searchSignature}`

export function build(inventory: Inventory): Catalog {
  const entries = inventory.tools.toSorted(byName)
  const tools = entries.filter((entry): entry is Tool => entry.type === "tool")
  return Rendered.make({
    header,
    blocks: [
      ...tools.flatMap((tool) => (tool.pinned ? [listing("tool", [tool.name], tool.signature, tool.description)] : [])),
      ...other(
        tools
          .filter((tool) => !tool.pinned)
          .toSorted((left, right) => (left.order ?? 0) - (right.order ?? 0))
          .map((tool) => tool.name),
      ),
      ...entries.flatMap((entry) => (entry.type === "namespace" ? namespaceBlocks(entry, []) : [])),
    ],
  })
}

function namespaceBlocks(namespace: Namespace, parent: ReadonlyArray<string>): ReadonlyArray<Block> {
  if (!hasTools(namespace)) return []
  const path = [...parent, namespace.name]
  // Nested namespaces fold into their top-level one unless they describe themselves.
  const own =
    parent.length === 0 || described(namespace)
      ? [listing("namespace", path, path.join("."), namespace.description, more(folded(namespace)))]
      : []
  return [
    ...own,
    ...namespace.tools
      .toSorted(byName)
      .flatMap((entry) =>
        entry.type === "namespace"
          ? namespaceBlocks(entry, path)
          : entry.pinned
            ? [listing("tool", [...path, entry.name], entry.signature, entry.description)]
            : [],
      ),
  ]
}

const described = (namespace: Namespace) => (namespace.description?.trim() ?? "") !== ""

function hasTools(namespace: Namespace): boolean {
  return namespace.tools.some((entry) => entry.type === "tool" || hasTools(entry))
}

// A namespace's own tools, with those of the nested namespaces that fold into it.
function folded(namespace: Namespace): ReadonlyArray<Tool> {
  return namespace.tools.flatMap((entry) => (entry.type === "tool" ? [entry] : described(entry) ? [] : folded(entry)))
}

// Marks a namespace that shows some of its tools but not all, without counting them, so it changes only when that flips.
// One that shows none needs no mark: the namespace intro already says to search.
const more = (tools: ReadonlyArray<{ readonly pinned?: boolean }>) =>
  tools.some((tool) => tool.pinned) && tools.some((tool) => !tool.pinned) ? " (more: search)" : ""

// Everything inside a namespace sits one level under it, with the description's further lines continuing under the
// first.
function listing(
  tag: "tool" | "namespace",
  path: ReadonlyArray<string>,
  head: string,
  description?: string,
  suffix = "",
): Block {
  const [first = "", ...rest] = (description ?? "").trim().split("\n")
  const text = [
    `- ${head}${first.length === 0 ? "" : ` // ${first.trimEnd()}`}${suffix}`,
    ...rest.map((line) => `  // ${line}`.trimEnd()),
  ].join("\n")
  return { _tag: tag, path, text: path.length === 1 ? text : text.replace(/^/gm, "  ") }
}

// The first in registration order, so OpenCode's own stay ahead of the cap, shown sorted by name so a change in load
// order alone changes nothing. About 4-7 tokens a name: at most ~700 tokens however many top-level tools there are, and
// adding or removing a tool past the cap changes nothing.
const NAMES = 100

function other(unpinned: ReadonlyArray<string>): ReadonlyArray<Block> {
  if (unpinned.length === 0) return []
  const names = unpinned.slice(0, NAMES).toSorted().join(", ")
  return [
    {
      _tag: "other",
      text: `Standalone tools without signatures (call \`search(...)\` first): ${names}${unpinned.length > NAMES ? ", and more" : ""}.`,
    },
  ]
}

const byName = (left: { readonly name: string }, right: { readonly name: string }) =>
  left.name < right.name ? -1 : left.name > right.name ? 1 : 0

// Catalogs stored before blocks: namespaces were first path segments with counts, and a one-tool namespace named
// after its tool was a top-level tool.
const LegacyNamespace = Schema.Struct({
  name: Schema.String,
  description: Schema.optionalKey(Schema.String),
  tools: Schema.Array(Schema.String),
  entries: Schema.Array(Schema.Struct({ path: Schema.String, line: Schema.String })),
})
const Legacy = Schema.Struct({ total: Schema.Number, namespaces: Schema.Array(LegacyNamespace) })

function fromLegacy(legacy: typeof Legacy.Type): Catalog {
  if (legacy.total === 0) return Rendered.make({ header, blocks: [] })
  const single = (namespace: typeof LegacyNamespace.Type) =>
    namespace.tools.length === 1 && namespace.tools[0] === namespace.name
  return Rendered.make({
    header,
    blocks: [
      // Signature lines keep their indentation; only the listing and its description continue one level up.
      ...legacy.namespaces
        .filter(single)
        .flatMap((namespace) => namespace.entries)
        .map(
          (entry): Block => ({
            _tag: "tool",
            path: [entry.path],
            text: entry.line.replace(/^ {2}(-| {2}\/\/)/gm, "$1"),
          }),
        ),
      ...other(
        legacy.namespaces
          .filter((namespace) => single(namespace) && namespace.entries.length === 0)
          .map((namespace) => namespace.name),
      ),
      ...legacy.namespaces
        .filter((namespace) => !single(namespace))
        .flatMap((namespace) => [
          listing(
            "namespace",
            [namespace.name],
            namespace.name,
            namespace.description,
            more(namespace.tools.map((tool) => ({ pinned: namespace.entries.some((entry) => entry.path === tool) }))),
          ),
          // Signature lines move under the listing; its description lines already are.
          ...namespace.entries.map(
            (entry): Block => ({
              _tag: "tool",
              path: entry.path.split("."),
              text: entry.line.replace(/\n(?! {4}\/\/)/g, "\n  "),
            }),
          ),
        ]),
    ],
  })
}

export const Catalog = Schema.Union([
  Rendered,
  Legacy.pipe(
    Schema.decodeTo(Schema.toType(Rendered), {
      decode: SchemaGetter.transform(fromLegacy),
      encode: SchemaGetter.forbidden(() => "Legacy Code Mode catalogs are read-only"),
    }),
  ),
])
