export * as CodeModeCatalog from "./catalog.js"

import { Schema } from "effect"

export type Tool = {
  readonly type: "tool"
  readonly name: string
  readonly description: string
  /** Read only when the tool can still fit in the remaining inline budget or is looked up. */
  readonly signature: string
  readonly pinned?: boolean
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

const Listing = Schema.Struct({
  path: Schema.String,
  line: Schema.String,
})
export type Listing = typeof Listing.Type

const NamespaceSummary = Schema.Struct({
  name: Schema.String,
  description: Schema.optionalKey(Schema.String),
  /** Every tool's path, so an update can tell a new tool from one that was not shown. */
  tools: Schema.Array(Schema.String),
  entries: Schema.Array(Listing),
})
export type NamespaceSummary = typeof NamespaceSummary.Type

export const Summary = Schema.Struct({
  total: Schema.Number,
  namespaces: Schema.Array(NamespaceSummary),
})
export type Summary = typeof Summary.Type

export type Options = {
  readonly budget?: number
}

const DESCRIPTION_LIMIT = 2_000
const CHARACTERS_PER_TOKEN = 4
// Unpinned tools are found with `search` unless a caller passes a budget for inline listings.
const INLINE_BUDGET = 0

type SummaryCache = {
  default?: Summary
  byBudget?: Map<number, Summary>
}

// Inventories are immutable once constructed, so summaries are memoized per inventory and budget.
const summaries = new WeakMap<Inventory, SummaryCache>()

// Keep every namespace visible, then select full listings one per namespace per round, in path order, skipping
// candidates that exceed the remaining inline budget until the budget is exhausted or no candidates remain.
export function summarize(inventory: Inventory, options: Options = {}): Summary {
  const budget = options.budget ?? INLINE_BUDGET
  const cached = summaries.get(inventory)
  if (budget === INLINE_BUDGET && cached?.default !== undefined) return cached.default
  if (budget !== INLINE_BUDGET) {
    const hit = cached?.byBudget?.get(budget)
    if (hit !== undefined) return hit
  }

  const flattened = flatten(inventory.tools)
  const grouped = Map.groupBy(flattened.tools, (tool) => {
    const dot = tool.path.indexOf(".")
    return dot < 0 ? tool.path : tool.path.slice(0, dot)
  })
  const namespaces = [...grouped]
    .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
    .map(([name, namespaceEntries]) => {
      const description = flattened.namespaces.get(name)?.description
      const sorted = namespaceEntries.toSorted((left, right) =>
        left.path < right.path ? -1 : left.path > right.path ? 1 : 0,
      )
      const tools: Array<string> = []
      const selectionOrder: Array<FlattenedEntry> = []
      const selectedListings: Array<Listing> = []
      for (const entry of sorted) {
        tools.push(entry.path)
        if (entry.tool.pinned) selectedListings.push(listing(entry))
        else if (budget > 0) selectionOrder.push(entry)
      }
      return {
        name,
        ...(description === undefined ? {} : { description }),
        tools,
        selectionOrder,
        selectedListings,
        selectionIndex: 0,
      }
    })

  if (budget > 0) {
    const active = new Set(namespaces)
    // TODO: Bound namespace discovery once large namespace inventories and descriptions can no longer stay inline.
    let remaining = budget
    for (const namespace of namespaces) {
      remaining -= cost(
        namespaceLine({
          name: namespace.name,
          ...(namespace.description === undefined ? {} : { description: namespace.description }),
          tools: namespace.tools,
          entries: [],
        }),
      )
      for (const item of namespace.selectedListings) remaining -= cost(item.line)
    }
    while (remaining > 0 && active.size > 0) {
      for (const namespace of active) {
        if (remaining <= 0) break
        const entry = namespace.selectionOrder[namespace.selectionIndex]
        if (!entry) {
          active.delete(namespace)
          continue
        }
        namespace.selectionIndex += 1
        if (namespace.selectionIndex === namespace.selectionOrder.length) active.delete(namespace)
        const suffix = unpinnedSuffix(entry.tool.description)
        if (cost(`  - ${suffix}`) > remaining) continue
        const candidate = { path: entry.path, line: `  - ${entry.tool.signature}${suffix}` }
        const candidateCost = cost(candidate.line)
        if (candidateCost > remaining) continue
        namespace.selectedListings.push(candidate)
        remaining -= candidateCost
      }
    }
  }

  const summary: Summary = {
    total: flattened.tools.length,
    namespaces: namespaces.map((namespace) => ({
      name: namespace.name,
      ...(namespace.description === undefined ? {} : { description: namespace.description }),
      tools: namespace.tools,
      entries: namespace.selectedListings,
    })),
  }
  const slot = cached ?? {}
  if (cached === undefined) summaries.set(inventory, slot)
  if (budget === INLINE_BUDGET) slot.default = summary
  else (slot.byBudget ??= new Map()).set(budget, summary)
  return summary
}

/** Looks up any tool's listing as the catalog would show it. */
export function lookup(inventory: Inventory) {
  const tools = new Map(flatten(inventory.tools).tools.map((entry) => [entry.path, entry]))
  return (path: string) => {
    const entry = tools.get(path)
    return entry === undefined ? undefined : listing(entry)
  }
}

function listing(entry: { readonly path: string; readonly tool: Tool }) {
  if (entry.tool.pinned) {
    const [first = "", ...rest] = entry.tool.description.trim().split("\n")
    const suffix = first.length === 0 ? "" : ` // ${first.trimEnd()}`
    const continuation = rest.map((line) => `    // ${line}`.trimEnd())
    return { path: entry.path, line: [`  - ${entry.tool.signature}${suffix}`, ...continuation].join("\n") }
  }
  return { path: entry.path, line: `  - ${entry.tool.signature}${unpinnedSuffix(entry.tool.description)}` }
}

function unpinnedSuffix(description: string) {
  const firstLine = description.split("\n", 1)[0]?.trim() ?? ""
  const text = firstLine.length > DESCRIPTION_LIMIT ? firstLine.slice(0, DESCRIPTION_LIMIT - 3) + "..." : firstLine
  return text.length === 0 ? "" : ` // ${text}`
}

type FlattenedEntry = { readonly path: string; readonly tool: Tool }

function flatten(entries: ReadonlyArray<Tool | Namespace>) {
  const tools: Array<FlattenedEntry> = []
  const namespaces = new Map<string, Namespace>()
  const visit = (items: ReadonlyArray<Tool | Namespace>, prefix: string) => {
    for (const entry of items) {
      const full = prefix === "" ? entry.name : `${prefix}.${entry.name}`
      if (entry.type === "tool") {
        tools.push({ path: full, tool: entry })
        continue
      }
      namespaces.set(full, entry)
      visit(entry.tools, full)
    }
  }
  visit(entries, "")
  return { tools, namespaces }
}

export function namespaceLine(namespace: NamespaceSummary, shown = namespace.entries.length) {
  const count = namespace.tools.length === 1 ? "1 tool" : `${namespace.tools.length} tools`
  const label =
    shown === namespace.tools.length ? count : shown === 0 ? `${count}, none shown` : `${count}, ${shown} shown`
  return `- ${namespace.name} (${label})${namespace.description === undefined ? "" : ` // ${namespace.description}`}`
}

export function cost(text: string) {
  return Math.round(text.length / CHARACTERS_PER_TOKEN)
}
