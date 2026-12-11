import { Cause, Effect, Exit, Formatter, Schema } from "effect"
import type { DiagnosticKind } from "./codemode.js"
import { ToolError, toolError } from "./tool-error.js"
import { Host, HostFailure, type Json, type Run } from "psychoscript/effect"
import {
  decodeInput as decodeToolInput,
  decodeOutput as decodeToolOutput,
  identifierSegment,
  inputProperties,
  inputTypeScript,
  isEmptyInput,
  outputTypeScript,
  stringParameter,
  typeLine,
} from "./tool-schema.js"
import { isNamespace, type Namespace } from "./namespace.js"
import { type Durable, type ExecuteFn, isTool, make, type Tool, type ToolContext } from "./tool.js"
import type { Tools } from "./tools.js"

export type Services<T> = ServicesOf<T, []>

type ServicesOf<T, Depth extends ReadonlyArray<unknown>> = Depth["length"] extends 8
  ? never
  : T extends Tool<infer R>
    ? R
    : T extends object
      ? string extends keyof T
        ? ServicesOf<T[string], [...Depth, unknown]>
        : ServicesOf<T[keyof T], [...Depth, unknown]>
      : never

export type ToolCall = {
  readonly name: string
}

/** A tool resolved outside the visible tree (omitted from `catalog`, `search()`, and `Object.keys(tools)`). */
export type Unlisted<R = never> = {
  readonly tool: Tool<R>
  /** When false, fails like an unknown path before decode, count, or hooks. */
  readonly offered?: Effect.Effect<boolean, never, R>
}

/** A tool call the program is making, with its decoded input. */
export type ToolInvocation = {
  readonly name: string
  readonly input: unknown
  /** The call's idempotency key, `<runId>:<callId>`: the same at every hook, and across a suspended run's resumes. */
  readonly key: string
}

/**
 * A call the program is making to an extension global or module function, with its arguments. A module function is
 * named by its path from the module, such as `fs.readFile`.
 */
export type ExtensionInvocation = {
  readonly extension: string
  readonly name: string
  readonly args: ReadonlyArray<unknown>
  /** The call's key, `<runId>:<callId>`: the same at both hooks, and across a suspended run's resumes. */
  readonly key: string
}

/** How a call ended; `after` hooks observe it and cannot change it. */
export type CallResult =
  | { readonly status: "success"; readonly value: unknown }
  | { readonly status: "failure"; readonly error: unknown }
  | { readonly status: "interrupted" }

/** An interrupt is a call being stopped; anything else is a failure. */
const causeResult = (cause: Cause.Cause<unknown>): CallResult =>
  Cause.hasInterruptsOnly(cause) ? { status: "interrupted" } : { status: "failure", error: Cause.squash(cause) }

/** Hooks around every call the program makes into the host. A failing `before` denies the call. */
export type Hooks<R = never> = {
  readonly "tool.before"?: ((call: ToolInvocation) => Effect.Effect<void, unknown, R>) | undefined
  readonly "tool.after"?: ((call: ToolInvocation, result: CallResult) => Effect.Effect<void, never, R>) | undefined
  readonly "extension.before"?: ((call: ExtensionInvocation) => Effect.Effect<void, unknown, R>) | undefined
  readonly "extension.after"?:
    | ((call: ExtensionInvocation, result: CallResult) => Effect.Effect<void, never, R>)
    | undefined
}

/** Runs `before`, then `run`, then `after` with how it ended, including when interrupted (unless `detaching`). */
const hooked = <Call, A, R>(
  call: Call,
  before: ((call: Call) => Effect.Effect<void, unknown, R>) | undefined,
  after: ((call: Call, result: CallResult) => Effect.Effect<void, never, R>) | undefined,
  run: Effect.Effect<A, unknown, R>,
  detaching?: () => boolean,
): Effect.Effect<A, unknown, R> => {
  const observed =
    after === undefined
      ? run
      : Effect.onExit(run, (exit) => {
          if (detaching?.()) return Effect.void
          if (Exit.isSuccess(exit)) return after(call, { status: "success", value: exit.value })
          return after(call, causeResult(exit.cause))
        })
  return before === undefined ? observed : Effect.andThen(before(call), observed)
}

export type ToolDescription = {
  readonly path: string
  readonly description: string
  readonly signature: string
}

const PositiveInt = Schema.Int.check(Schema.isGreaterThan(0))
const NonNegativeInt = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const SearchRequest = Schema.Struct({
  query: Schema.optionalKey(Schema.String),
  namespace: Schema.optionalKey(Schema.String),
  limit: Schema.optionalKey(PositiveInt),
  offset: Schema.optionalKey(NonNegativeInt),
})
type SearchRequest = typeof SearchRequest.Type
// `search(a, b)`, `search([a, b])` and `search(a)` all arrive as one list of requests.
const SearchInput = Schema.Struct({ requests: Schema.Array(Schema.Union([Schema.String, SearchRequest])) })
const SearchOutput = Schema.Struct({
  tools: Schema.Array(
    Schema.Struct({
      path: Schema.String,
      description: Schema.String,
      input: Schema.String,
      output: Schema.optionalKey(Schema.String),
    }),
  ),
  // Several unfinished requests continue together, as a batch.
  next: Schema.optionalKey(Schema.Union([SearchRequest, Schema.Array(SearchRequest)])),
  didYouMean: Schema.optionalKey(Schema.Array(Schema.String)),
  unknown: Schema.optionalKey(Schema.String),
})

/** The \`search\` global as host instructions describe it, in the wording models were measured with. */
export const searchSignature =
  "search(...requests: Array<string | { query?: string, namespace?: string, limit?: number, offset?: number }>): Promise<{ tools: Array<{ path: string, description: string, input: string, output?: string }>, next?: object }>"
export const toolExpression = (path: string) =>
  "tools" +
  path
    .split(".")
    .map((segment) => (identifierSegment.test(segment) ? `.${segment}` : `[${JSON.stringify(segment)}]`))
    .join("")

// Dots in tool names are namespace separators; the last tool for a canonical path wins.
type ToolNode<R> = {
  tool?: Tool<R>
  namespace?: Namespace<R>
  readonly children: Map<string, ToolNode<R>>
}

const toolTrie = <R>(tools: Tools<R>): ToolNode<R> => {
  const root: ToolNode<R> = { children: new Map() }
  const insert = (node: ToolNode<R>, group: Tools<R>): void => {
    for (const [name, value] of Object.entries(group)) {
      let current = node
      for (const segment of name.split(".")) {
        if (segment === "") throw new TypeError(`Tool name '${name}' contains an empty segment.`)
        const child = current.children.get(segment) ?? { children: new Map() }
        current.children.set(segment, child)
        current = child
      }
      if (isTool<R>(value)) current.tool = value
      else if (isNamespace<R>(value)) {
        current.namespace = value
        insert(current, value.tools)
      } else insert(current, value)
    }
  }
  insert(root, tools)
  return root
}

const canonicalSegments = (path: ReadonlyArray<string>): ReadonlyArray<string> =>
  path.flatMap((segment) => segment.split("."))

type VisibleTool<R> = {
  readonly path: string
  readonly tool: Tool<R>
  readonly namespaces: ReadonlyArray<Namespace<R>>
}

const flattenTools = <R>(
  node: ToolNode<R>,
  path: ReadonlyArray<string> = [],
  namespaces: ReadonlyArray<Namespace<R>> = [],
): Array<VisibleTool<R>> => {
  const next = node.namespace === undefined ? namespaces : [...namespaces, node.namespace]
  return [
    ...(node.tool === undefined ? [] : [{ path: path.join("."), tool: node.tool, namespaces: next }]),
    ...Array.from(node.children).flatMap(([name, child]) => flattenTools(child, [...path, name], next)),
  ]
}

const describeTool = <R>(visible: VisibleTool<R>): ToolDescription => {
  let signature: string | undefined
  return {
    path: visible.path,
    description: visible.tool.description,
    get signature() {
      // Search ranks paths and descriptions first; only returned matches need their schemas rendered.
      // Joining the final fragments avoids retaining the rendering's intermediate string ropes in JSC.
      return (signature ??= [
        toolExpression(visible.path),
        parameterList(visible.tool),
        `: Promise<${outputTypeScript(visible.tool, true)}>`,
      ].join(""))
    },
  }
}

const parameterList = <R>(tool: Tool<R>) =>
  stringParameter(tool)?.signature ?? (isEmptyInput(tool) ? "()" : `(${inputTypeScript(tool, true)})`)

/** A tool's argument and result types as search shows them: in full and documented, or each on one line. */
const searchTypes = <R>(tool: Tool<R>, full: boolean) => {
  const output = tool.output === undefined ? undefined : full ? outputTypeScript(tool, true) : typeLine(tool, "output")
  return {
    input: !full ? typeLine(tool, "input") : isEmptyInput(tool) ? "{}" : inputTypeScript(tool, true),
    // A tool that declares no useful result type has no `output`.
    ...(output === undefined || output === "void" || output === "unknown" ? {} : { output }),
  }
}
/** Tools indexed once per runtime, with discovery materialized on demand. */
type Prepared<R = never> = {
  readonly root: ToolNode<R>
  readonly catalog: ReadonlyArray<ToolDescription>
  readonly searchIndex: ReadonlyArray<SearchEntry>
}

type SearchEntry = {
  readonly description: ToolDescription
  /** Position in the full search index, for scoring through the word index. */
  readonly position: number
  /** The tool's searchable text by field, read when the word index is built. */
  readonly text: () => Readonly<Record<SearchField, ReadonlyArray<string>>>
  /** Words in the tool's own name (the last path segment). */
  readonly nameLength: number
  /** The tool's types as search shows them, in full or on one line, rendered when first shown. */
  readonly types: (full: boolean) => ReturnType<typeof searchTypes>
}

type SearchField = "namespace" | "name" | "description" | "parameters" | "namespaceDescription"

// Standard field-weighted BM25 (k1 1.2, b 0.75) plus a preference for short names. Compared against other rankers on
// model-written and real search queries over an ~11k-tool catalog (anomalyco/evals, dumber/evals/tool-search).
const fieldWeights: Record<SearchField, number> = {
  name: 3,
  namespace: 2,
  description: 1,
  namespaceDescription: 0.4,
  parameters: 0.3,
}
const searchFields = Object.keys(fieldWeights) as ReadonlyArray<SearchField>
const k1 = 1.2
const lengthNormalization = 0.75
/** score × (1 + brevityBoost / words in the tool name): "users" prefers `list_users` over `list_user_groups`. */
const brevityBoost = 0.5
/** A query word of 4+ letters also matches longer words it starts with, at this weight: `term` → `terminal`. */
const prefixWeight = 0.3

const wordSegmenter = new Intl.Segmenter(undefined, { granularity: "word" })

/**
 * Words split at case changes and non-alphanumerics: `listUserGroups` → list, user, groups. Non-ASCII text keeps its
 * letters and is split by the Unicode word segmenter, so scripts written without spaces (`搜索记录` → 搜索, 记录) and
 * accented words still produce words.
 */
const splitWords = (text: string): Array<string> => {
  const lower = text
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .normalize("NFC")
    .toLowerCase()
  if (/^[\x00-\x7f]*$/.test(lower)) return lower.split(/[^a-z0-9]+/).filter((word) => word.length > 0)
  return Array.from(wordSegmenter.segment(lower))
    .filter((segment) => segment.isWordLike)
    .flatMap((segment) => segment.segment.split(/[^\p{L}\p{M}\p{N}]+/u))
    .filter((word) => word.length > 0)
}

/** Plural endings only, applied the same everywhere: `settings` → `setting`, `statuses` → `status`, `vms` → `vm`. */
const stem = (word: string) => {
  if (word.length > 4 && word.endsWith("ies")) return word.slice(0, -3) + "y"
  if (word.length > 4 && /(?:ss|sh|ch|x|z|us)es$/.test(word)) return word.slice(0, -2)
  if (word.length > 2 && word.endsWith("s") && !/(?:ss|us|is)$/.test(word)) return word.slice(0, -1)
  return word
}

/** Searchable words of a text: its split words, plus each camelCase word whole (`CronJob` → cron, job, cronjob). */
const searchWords = (text: string) =>
  splitWords(text)
    .concat((text.match(/[A-Za-z0-9]*[a-z0-9][A-Z][A-Za-z0-9]*/g) ?? []).map((word) => word.toLowerCase()))
    .map(stem)

const fieldWords = (text: string, cache: Map<string, ReadonlyArray<string>>) => {
  const cached = cache.get(text)
  if (cached) return cached
  const words = searchWords(text)
  cache.set(text, words)
  return words
}

/** For each word, the tools containing it and their field-weighted, length-normalized term frequency. */
type WordIndex = {
  readonly postings: ReadonlyMap<string, { readonly positions: Int32Array; readonly weights: Float32Array }>
  readonly documents: number
  /** Sorted indexed words, for partial-word matching. */
  readonly words: ReadonlyArray<string>
}

// Built once per search index on the first query.
const wordIndexes = new WeakMap<ReadonlyArray<SearchEntry>, WordIndex>()

// Locations with the same tools (global MCP servers) share one word index, keyed by a hash of the indexed text. An
// index lives while some search index uses it; once none does it can be collected and its key is removed. A hash
// collision (about 1 in 37 trillion with 1,000 distinct catalogs alive) would only misrank results: they still come
// from the caller's own tools, and the tool count in the key keeps positions in range.
const shared =
  typeof WeakRef === "undefined" || typeof FinalizationRegistry === "undefined"
    ? undefined
    : {
        indexes: new Map<string, WeakRef<WordIndex>>(),
        cleanup: new FinalizationRegistry<{ key: string; ref: WeakRef<WordIndex> }>(({ key, ref }) => {
          // A newer index may have been stored under the same key since this one was dropped.
          if (shared?.indexes.get(key) === ref) shared.indexes.delete(key)
        }),
      }

const wordIndexFor = (index: ReadonlyArray<SearchEntry>): WordIndex => {
  const cached = wordIndexes.get(index)
  if (cached) return cached
  const texts = index.map((entry) => entry.text())
  const key = shared ? textKey(texts) : undefined
  const reused = key === undefined ? undefined : shared?.indexes.get(key)?.deref()
  if (reused) {
    wordIndexes.set(index, reused)
    return reused
  }
  const built = buildWordIndex(texts)
  wordIndexes.set(index, built)
  if (shared && key !== undefined) {
    const ref = new WeakRef(built)
    shared.indexes.set(key, ref)
    shared.cleanup.register(built, { key, ref })
  }
  return built
}

/** Tool count plus two independent 32-bit FNV-1a hashes of every indexed field, in index order. */
const textKey = (texts: ReadonlyArray<Readonly<Record<SearchField, ReadonlyArray<string>>>>) => {
  let first = 0x811c9dc5
  let second = 0x9e3779b9
  const add = (text: string) => {
    for (let i = 0; i < text.length; i++) {
      const code = text.charCodeAt(i)
      first = Math.imul(first ^ code, 0x01000193)
      second = Math.imul(second ^ code, 0x5bd1e995)
      second ^= second >>> 15
    }
    // Separators keep field boundaries distinct: ["ab", "c"] and ["a", "bc"] hash differently.
    first = Math.imul(first ^ 0x1f, 0x01000193)
    second = Math.imul(second ^ 0x1f, 0x5bd1e995)
  }
  for (const text of texts)
    for (const field of searchFields) {
      for (const part of text[field]) add(part)
      add("\u0000")
    }
  return `${texts.length}:${(first >>> 0).toString(36)}:${(second >>> 0).toString(36)}`
}

const buildWordIndex = (texts: ReadonlyArray<Readonly<Record<SearchField, ReadonlyArray<string>>>>): WordIndex => {
  // Field texts are split once here and dropped afterwards; descriptions repeat across tools, so each text is split
  // once and shared while building.
  const cache = new Map<string, ReadonlyArray<string>>()
  const words = (texts: ReadonlyArray<string>) => texts.flatMap((text) => fieldWords(text, cache))
  const fields = texts.map((text) => {
    return {
      namespace: words(text.namespace),
      name: words(text.name),
      description: words(text.description),
      parameters: words(text.parameters),
      namespaceDescription: words(text.namespaceDescription),
    }
  })
  const averageLength = Object.fromEntries(
    searchFields.map((field) => [
      field,
      fields.reduce((sum, entry) => sum + entry[field].length, 0) / texts.length || 1,
    ]),
  ) as Record<SearchField, number>
  const building = new Map<string, { positions: Array<number>; weights: Array<number> }>()
  const weights = new Map<string, number>()
  fields.forEach((entry, position) => {
    weights.clear()
    for (const field of searchFields) {
      const weight =
        fieldWeights[field] /
        (1 - lengthNormalization + (lengthNormalization * entry[field].length) / averageLength[field])
      for (const word of entry[field]) weights.set(word, (weights.get(word) ?? 0) + weight)
    }
    for (const [word, weight] of weights) {
      let posting = building.get(word)
      if (!posting) building.set(word, (posting = { positions: [], weights: [] }))
      posting.positions.push(position)
      posting.weights.push(weight)
    }
  })
  const postings = new Map(
    [...building].map(([word, posting]) => [
      word,
      { positions: Int32Array.from(posting.positions), weights: Float32Array.from(posting.weights) },
    ]),
  )
  return { postings, documents: texts.length, words: [...postings.keys()].sort() }
}

/** Indexed words longer than a 4+ letter query word that start with it. */
const prefixMatches = (words: WordIndex, term: string): Array<readonly [string, number]> => {
  if (term.length < 4) return []
  let low = 0
  let high = words.words.length
  while (low < high) {
    const middle = (low + high) >> 1
    if (words.words[middle]! < term) low = middle + 1
    else high = middle
  }
  const matches: Array<readonly [string, number]> = []
  for (let i = low; i < words.words.length && words.words[i]!.startsWith(term); i++)
    if (words.words[i] !== term) matches.push([words.words[i]!, prefixWeight])
  return matches
}

const rank = (
  entries: ReadonlyArray<SearchEntry>,
  query: string,
  index: ReadonlyArray<SearchEntry>,
): Array<SearchEntry> => {
  const terms = searchWords(query)
  if (terms.length === 0)
    return [...entries].sort((left, right) => compareText(left.description.path, right.description.path))
  const words = wordIndexFor(index)
  const allowed = entries === index ? undefined : new Set(entries.map((entry) => entry.position))
  const scores = new Map<number, number>()
  for (const term of terms) {
    // Each tool counts a query word once, through its best-scoring match.
    const best = new Map<number, number>()
    for (const [word, factor] of [[term, 1] as const, ...prefixMatches(words, term)]) {
      const posting = words.postings.get(word)
      if (!posting) continue
      const idf = Math.log(1 + (words.documents - posting.positions.length + 0.5) / (posting.positions.length + 0.5))
      for (let i = 0; i < posting.positions.length; i++) {
        const position = posting.positions[i]!
        if (allowed && !allowed.has(position)) continue
        const weight = posting.weights[i]!
        const score = (factor * idf * weight * (k1 + 1)) / (weight + k1)
        if (score > (best.get(position) ?? 0)) best.set(position, score)
      }
    }
    for (const [position, score] of best) scores.set(position, (scores.get(position) ?? 0) + score)
  }
  return [...scores]
    .map(([position, score]) => ({
      entry: index[position]!,
      score: score * (1 + brevityBoost / Math.max(1, index[position]!.nameLength)),
    }))
    .sort(
      (left, right) =>
        right.score - left.score || compareText(left.entry.description.path, right.entry.description.path),
    )
    .map(({ entry }) => entry)
}

const makeSearchTool = (searchIndex: ReadonlyArray<SearchEntry>): Tool => {
  let known: Discovery | undefined
  return make({
    description: "Search available tools",
    input: SearchInput,
    output: SearchOutput,
    execute: (input) =>
      Effect.sync(() => {
        const discovery = (known ??= discover(searchIndex))
        const pages = input.requests.map((request) =>
          typeof request === "string" ? routeString(discovery, request) : routeRequest(discovery, request),
        )
        // An exact lookup may show a long description, so it gets twice the room.
        return fitResult(pages, pages.every((page) => page.view === "exact") ? 24 * 1024 : 12 * 1024)
      }),
  })
}

const discover = (entries: ReadonlyArray<SearchEntry>) => ({
  entries,
  paths: new Map(entries.map((entry) => [entry.description.path, entry])),
  namespaces: [
    ...new Set(
      entries.flatMap((entry) => {
        const segments = entry.description.path.split(".")
        return segments.slice(1).map((_, index) => segments.slice(0, index + 1).join("."))
      }),
    ),
  ].sort(compareText),
})
type Discovery = ReturnType<typeof discover>

/**
 * What one request found. \`view\` is how its tools are shown: \`exact\` and \`full\` with full documented types (an exact
 * lookup's description longer), \`query\` with a description of up to 300 chars, \`brief\` with its first sentence; the
 * last two with types on one line. \`next\` continues from the page's first tool.
 */
type SearchPage = {
  readonly entries: ReadonlyArray<SearchEntry>
  readonly view: "exact" | "full" | "query" | "brief"
  readonly remaining: number
  readonly next?: SearchRequest & { readonly offset: number }
  readonly didYouMean?: ReadonlyArray<string>
  readonly unknown?: string
}

const emptyPage: SearchPage = { entries: [], view: "brief", remaining: 0 }

// First match wins: a tool path, a namespace, a unique bare tool name, a missing tool in a namespace, a query.
const routeString = (discovery: Discovery, raw: string): SearchPage => {
  const name = pathOf(raw)
  const exact = discovery.paths.get(name)
  if (exact !== undefined) return { ...emptyPage, entries: [exact], view: "exact" }
  if (name === "" || /\s/.test(name)) return queryPage(discovery, raw.trim(), undefined, {})
  const bare = name.includes(".")
    ? []
    : discovery.entries.filter((entry) => entry.description.path.endsWith(`.${name}`))
  if (bare.length === 1) return { ...emptyPage, entries: bare, view: "exact" }
  if (!name.includes(".")) {
    const namespace = resolveNamespace(discovery, name).matched
    return namespace === undefined
      ? queryPage(discovery, raw.trim(), undefined, {})
      : namespacePage(discovery, namespace, {})
  }
  // A tool path that doesn't exist: up to 3 tools with close names in its namespace, else the best word matches.
  const dot = name.lastIndexOf(".")
  const wanted = name.slice(dot + 1)
  const namespace = resolveNamespace(discovery, name.slice(0, dot)).matched
  const named = namespace === undefined ? undefined : discovery.paths.get(`${namespace}.${wanted}`)
  if (named !== undefined) return { ...emptyPage, entries: [named], view: "exact" }
  const scoped = scope(discovery, namespace)
  const close = scoped
    .map((entry) => ({ entry, distance: editDistance(wanted, entry.description.path.split(".").at(-1) ?? "") }))
    .filter((candidate) => candidate.distance <= Math.max(2, Math.floor(wanted.length / 3)))
    .sort((left, right) => left.distance - right.distance || left.entry.position - right.entry.position)
    .map((candidate) => candidate.entry)
  const entries = (close.length > 0 ? close : rank(scoped, name.replace(/[._]/g, " "), discovery.entries)).slice(0, 3)
  return { ...emptyPage, entries, unknown: raw }
}

const routeRequest = (discovery: Discovery, request: SearchRequest): SearchPage => {
  const query = request.query?.trim() ?? ""
  const requested = pathOf(request.namespace ?? "")
  const exact = discovery.paths.get(pathOf(query))
  if (requested === "" || requested === "tools") {
    if (exact !== undefined) return { ...emptyPage, entries: [exact], view: "exact" }
    // Paging asks for more matches of a query, so only a request without it can name a tool or a namespace.
    return request.limit === undefined && request.offset === undefined
      ? routeString(discovery, query)
      : queryPage(discovery, query, undefined, request)
  }
  const resolved = resolveNamespace(discovery, requested)
  const namespace = resolved.matched
  if (namespace === undefined) return { ...emptyPage, didYouMean: resolved.candidates }
  if (query === "") return namespacePage(discovery, namespace, request)
  const scoped = scope(discovery, namespace)
  const named = [discovery.paths.get(`${namespace}.${pathOf(query)}`), exact].find(
    (entry) => entry !== undefined && scoped.includes(entry),
  )
  if (named !== undefined) return { ...emptyPage, entries: [named], view: "exact" }
  return queryPage(discovery, query, namespace, request)
}

const namespacePage = (discovery: Discovery, namespace: string, request: SearchRequest): SearchPage => {
  const all = scope(discovery, namespace)
  const offset = request.offset ?? 0
  const limit = request.limit ?? 400
  const entries = all.slice(offset, offset + limit)
  let size = 0
  // Every tool in full when the namespace's signatures total at most 6,000 chars, else each on one line.
  const full = entries.every(
    (entry) => (size += entry.description.signature.length + clip(entry.description.description, 300).length) <= 6_000,
  )
  return {
    entries,
    view: full ? "full" : "brief",
    remaining: Math.max(0, all.length - offset - entries.length),
    next: { namespace, limit, offset },
  }
}

const queryPage = (
  discovery: Discovery,
  query: string,
  namespace: string | undefined,
  request: SearchRequest,
): SearchPage => {
  // A query without searchable words (punctuation, symbols, nothing) matches nothing rather than everything.
  if (searchWords(query).length === 0) return emptyPage
  const ranked = rank(scope(discovery, namespace), query, discovery.entries)
  const offset = request.offset ?? 0
  const limit = request.limit ?? 5
  const entries = ranked.slice(offset, offset + limit)
  return {
    entries,
    view: "query",
    remaining: Math.max(0, ranked.length - offset - entries.length),
    next: { query, ...(namespace === undefined ? {} : { namespace }), limit, offset },
  }
}

/**
 * The namespace a name means: itself in any case, with \`-\` or spaces as \`_\`, or the one namespace with that whole
 * segment (\`slack\` → \`acme_slack\`) or within one edit of it (\`slak\` → \`slack\`). Otherwise up to 3 close in spelling
 * or sharing a word with it.
 */
const resolveNamespace = (
  discovery: Discovery,
  requested: string,
): { readonly matched?: string; readonly candidates: ReadonlyArray<string> } => {
  const wanted = looseName(requested)
  const segments = (namespace: string) => looseName(namespace).split(/[._]/)
  const unique = (found: ReadonlyArray<string>) =>
    found.length === 1 ? { matched: found[0], candidates: found } : { candidates: found.slice(0, 3) }
  if (wanted === "") return { candidates: [] }
  const exact = discovery.namespaces.find((namespace) => looseName(namespace) === wanted)
  if (exact !== undefined) return { matched: exact, candidates: [exact] }
  const segment = discovery.namespaces.filter((namespace) => segments(namespace).includes(wanted))
  if (segment.length > 0) return unique(segment)
  const near =
    wanted.length < 4
      ? []
      : discovery.namespaces.filter((namespace) =>
          [looseName(namespace), ...segments(namespace)].some(
            (candidate) => candidate.length >= 4 && editDistance(candidate, wanted) <= 1,
          ),
        )
  if (near.length > 0) return unique(near)
  const words = splitWords(requested)
  const candidates = discovery.namespaces
    .map((namespace) => ({ namespace, distance: editDistance(looseName(namespace), wanted) }))
    .filter(
      (candidate) =>
        candidate.distance <= Math.max(2, Math.floor(wanted.length / 3)) ||
        splitWords(candidate.namespace).some((word) => words.includes(word)),
    )
    .sort((left, right) => left.distance - right.distance)
  return { candidates: candidates.slice(0, 3).map((candidate) => candidate.namespace) }
}

const looseName = (name: string) => name.toLowerCase().replace(/[-\s]+/g, "_")

/** The tools in a namespace, including one at the namespace's own path; every tool without one. */
const scope = (discovery: Discovery, namespace: string | undefined) =>
  namespace === undefined
    ? discovery.entries
    : discovery.entries.filter(
        (entry) => entry.description.path === namespace || entry.description.path.startsWith(`${namespace}.`),
      )

/** A tool path in any written form: `ns.tool`, `tools.ns.tool`, `tools.ns["a-b"]`, `ns/tool`, `ns.tool(...)`. */
const pathOf = (raw: string) =>
  raw
    .trim()
    .replace(/^([^\s(]+)\(.*$/s, "$1")
    .replace(/\[\s*(["'])(.*?)\1\s*\]/g, ".$2")
    .replace(/\//g, ".")
    .replace(/^tools\./, "")
    .trim()

/**
 * One result for all pages within `cap` bytes of JSON: as many tools as fit, in request order, never fewer than one.
 * Each page's `next` continues right after its last tool shown.
 */
const fitResult = (pages: ReadonlyArray<SearchPage>, cap: number) => {
  const tools = pages.flatMap((page, index) =>
    page.entries.map((entry) => ({
      index,
      tool: {
        path: toolExpression(entry.description.path),
        description:
          page.view === "brief"
            ? clip(
                /^(?:[^.]|\.(?=\S))*\.?/.exec(entry.description.description.trim().split("\n", 1)[0] ?? "")?.[0] ?? "",
                80,
              )
            : clip(entry.description.description.replace(/\n\s*\n/g, "\n"), page.view === "exact" ? 1200 : 300),
        ...entry.types(page.view === "exact" || page.view === "full"),
      },
    })),
  )
  const result = (count: number) => {
    const shown = pages.map((_, index) => tools.slice(0, count).filter((item) => item.index === index).length)
    const next = pages.flatMap((page, index) =>
      page.next === undefined || page.remaining + page.entries.length === shown[index]
        ? []
        : [{ ...page.next, offset: page.next.offset + shown[index]! }],
    )
    const didYouMean = pages.flatMap((page) => page.didYouMean ?? [])
    const unknown = pages.find((page) => page.unknown !== undefined)?.unknown
    return {
      tools: tools.slice(0, count).map((item) => item.tool),
      ...(next.length === 0 ? {} : { next: next.length === 1 ? next[0]! : next }),
      ...(pages.some((page) => page.didYouMean !== undefined) ? { didYouMean: [...new Set(didYouMean)] } : {}),
      ...(unknown === undefined ? {} : { unknown }),
    }
  }
  let low = Math.min(1, tools.length)
  let high = tools.length
  while (low < high) {
    const middle = (low + high + 1) >> 1
    if (Buffer.byteLength(JSON.stringify(result(middle))) <= cap) low = middle
    else high = middle - 1
  }
  return result(low)
}

const clip = (text: string, limit: number) => {
  const trimmed = text.trim()
  return trimmed.length > limit ? `${trimmed.slice(0, limit - 1).trimEnd()}…` : trimmed
}
/** Edits between two words, counting a swap of neighbouring letters as one (optimal string alignment). */
const editDistance = (left: string, right: string) => {
  const rows = Array.from({ length: left.length + 1 }, (_, i) =>
    Array.from({ length: right.length + 1 }, (_, j) => (i === 0 ? j : j === 0 ? i : 0)),
  )
  for (let i = 1; i <= left.length; i++) {
    for (let j = 1; j <= right.length; j++) {
      const cost = left[i - 1] === right[j - 1] ? 0 : 1
      rows[i]![j] = Math.min(rows[i - 1]![j]! + 1, rows[i]![j - 1]! + 1, rows[i - 1]![j - 1]! + cost)
      if (i > 1 && j > 1 && left[i - 1] === right[j - 2] && left[i - 2] === right[j - 1])
        rows[i]![j] = Math.min(rows[i]![j]!, rows[i - 2]![j - 2]! + 1)
    }
  }
  return rows[left.length]![right.length]!
}
const toSearchEntry = <R>(visible: VisibleTool<R>, position: number): SearchEntry => {
  const segments = visible.path.split(".")
  const name = segments.at(-1) ?? ""
  const types: Array<ReturnType<typeof searchTypes> | undefined> = []
  return {
    types: (full) => (types[Number(full)] ??= searchTypes(visible.tool, full)),
    description: describeTool(visible),
    position,
    text: () => ({
      namespace: segments.slice(0, -1),
      name: [name],
      description: [visible.tool.description],
      // Parameter names only: their descriptions are half of all words and didn't improve ranking.
      parameters: inputProperties(visible.tool).map((property) => property.name),
      namespaceDescription: visible.namespaces.map((namespace) => namespace.description ?? ""),
    }),
    nameLength: splitWords(name).length,
  }
}

export const prepare = <R>(tools: Tools<R>): Prepared<R> => {
  const root = toolTrie(tools)
  let searchIndex: ReadonlyArray<SearchEntry> | undefined
  let catalog: ReadonlyArray<ToolDescription> | undefined
  return {
    root,
    get catalog() {
      return (catalog ??= this.searchIndex.map((entry) => entry.description))
    },
    get searchIndex() {
      // Executing known tools only needs the trie. Render discovery when it is actually read,
      // ordering after canonical-path collisions settle so instruction bytes stay deterministic.
      return (searchIndex ??= flattenTools(root)
        .sort((left, right) => compareText(left.path, right.path))
        .map(toSearchEntry))
    },
  }
}

const lookup = <R>(root: ToolNode<R>, segments: ReadonlyArray<string>): ToolNode<R> | undefined =>
  segments.reduce<ToolNode<R> | undefined>((node, segment) => node?.children.get(segment), root)

const namespaceKeys = <R>(root: ToolNode<R>, path: ReadonlyArray<string>): ReadonlyArray<string> => {
  const segments = canonicalSegments(path)
  const node = lookup(root, segments)
  if (node === undefined) {
    throw toolRuntimeError("UnknownTool", `Unknown tool namespace '${segments.join(".")}'.`)
  }
  return Array.from(node.children.keys())
}

// Diagnostic for a missing or non-callable path; reads `prepared.searchIndex` lazily only on a miss.
const missError = <R>(root: ToolNode<R>, segments: ReadonlyArray<string>, prepared: Prepared<R>): HostFailure => {
  const index = prepared.searchIndex
  const node = lookup(root, segments)
  if (node === undefined) {
    const name = segments.join(".")
    const ns = segments.length > 1 && root.children.has(segments[0]) ? segments[0] : undefined
    const closest = rank(
      ns ? index.filter((entry) => entry.description.path.startsWith(`${ns}.`)) : index,
      ns ? segments.slice(1).join(" ") : name,
      index,
    )[0]
    return toolRuntimeError(
      "UnknownTool",
      closest
        ? `Unknown tool '${name}'. Did you mean ${toolExpression(closest.description.path)}?`
        : `Unknown tool '${name}'.`,
      ["Use search to find available tools."],
    )
  } else {
    const name = segments.join(".")
    const under = index.filter((entry) => entry.description.path.startsWith(`${name}.`))
    const ranked = rank(under, segments.at(-1) ?? "", index)
    const shown = [...ranked, ...under.filter((entry) => !ranked.includes(entry))]
      .slice(0, 3)
      .map((entry) => toolExpression(entry.description.path))
    const more = under.length - shown.length
    return toolRuntimeError(
      "UnknownTool",
      shown.length === 0
        ? `Tool '${name}' is not callable.`
        : `Tool '${name}' is not callable, it is a namespace. Did you mean ${new Intl.ListFormat("en", { type: "disjunction" }).format(shown)}?`,
      [
        more > 0
          ? `${more} more under '${name}'. Use search({ namespace: ${JSON.stringify(name)} }) to list them.`
          : "Use search to find available tools.",
      ],
    )
  }
}

/** A tool-layer failure the program sees with its own diagnostic kind. */
const toolRuntimeError = (
  kind: Extract<DiagnosticKind, "UnknownTool" | "InvalidToolInput" | "InvalidToolOutput" | "ToolCallLimitExceeded">,
  message: string,
  suggestions: ReadonlyArray<string> = [],
) => new HostFailure(kind, message, suggestions)

// A ToolError (a tool's failure, or a hook's) is reported as `ToolFailure`.
const diagnosed = <A, R>(effect: Effect.Effect<A, unknown, R>) =>
  Effect.mapError(effect, (error) =>
    error instanceof ToolError ? new HostFailure("ToolFailure", error.message) : error,
  )

/**
 * What a run keeps in `run.metadata`: its tool-call budget, the calls admitted so far, by key, and the keys of the
 * calls whose `before` hook finished, so an idempotent call run again on resume doesn't fire it twice.
 */
type State = {
  readonly maxToolCalls: number | null
  readonly calls: Array<{ readonly name: string; readonly key: string }>
  before?: Array<string>
}

const runOfKey = (key: string): string | undefined => {
  const index = key.lastIndexOf(":")
  return index >= 0 ? key.slice(0, index) : undefined
}

/**
 * Fires a call's `before` once per logical call: skipped when the call's key already finished its `before` in this
 * run, as an idempotent call run again on resume has. The key is recorded only once `before` succeeds, so a `before`
 * that didn't finish fires again.
 */
export const beforeOnce = <Call, R>(
  run: Run,
  key: string,
  before: ((call: Call) => Effect.Effect<void, unknown, R>) | undefined,
): ((call: Call) => Effect.Effect<void, unknown, R>) | undefined => {
  if (before === undefined) return undefined
  return (call) =>
    Effect.suspend(() => {
      const state = run.metadata as unknown as State | null
      if (state?.before?.includes(key)) return Effect.void
      return Effect.tap(before(call), () =>
        Effect.sync(() => {
          const saved = run.metadata as unknown as State | null
          if (saved === null) return
          ;(saved.before ??= []).push(key)
        }),
      )
    })
}

/** The tool calls a run admitted, from its `run.metadata`. When `runId` is given, filters to keys owned by `runId`. */
export const toolCalls = (metadata: Json, runId?: string): Array<ToolCall> => {
  if (metadata === null) return []
  const state = metadata as unknown as State
  const items = runId === undefined ? state.calls : state.calls.filter((call) => runOfKey(call.key) === runId)
  return items.map((call) => ({ name: call.name }))
}

/** Reads `runId`'s admitted tool calls and drops its entries from shared session `run.metadata`. */
export const takeToolCalls = (metadata: Json, runId: string): Array<ToolCall> => {
  if (metadata === null) return []
  const state = metadata as unknown as State
  const matched: Array<ToolCall> = []
  const kept: Array<{ readonly name: string; readonly key: string }> = []
  for (const call of state.calls) {
    if (runOfKey(call.key) === runId) matched.push({ name: call.name })
    else kept.push(call)
  }
  state.calls.length = 0
  state.calls.push(...kept)
  if (state.before !== undefined) {
    const remaining = state.before.filter((key) => runOfKey(key) !== runId)
    if (remaining.length === 0) delete state.before
    else state.before = remaining
  }
  return matched
}

/** Keeps only `calls` and `before` entries whose key prefix is in `activeRunIds`. */
export const retainRuns = (metadata: Json, activeRunIds: ReadonlySet<string>): void => {
  if (metadata === null) return
  const state = metadata as unknown as State
  const kept = state.calls.filter((call) => {
    const owner = runOfKey(call.key)
    return owner !== undefined && activeRunIds.has(owner)
  })
  state.calls.length = 0
  state.calls.push(...kept)
  if (state.before !== undefined) {
    const remaining = state.before.filter((key) => {
      const owner = runOfKey(key)
      return owner !== undefined && activeRunIds.has(owner)
    })
    if (remaining.length === 0) delete state.before
    else state.before = remaining
  }
}

/**
 * The `tools` and `search` globals of one run, over tools prepared once for the runtime. The run's budget and its
 * admitted calls live in `run.metadata`, so a resumed run goes on counting where it was saved. Arguments arrive as
 * host values and are converted to JSON here; results leave as JSON.
 */
export const globals = <R>(
  prepared: Prepared<R>,
  hooks: Hooks<R>,
  run: Run,
  maxToolCalls: number | undefined,
  unlisted?: (path: string) => Unlisted<R> | undefined,
): { readonly tools: Host.Namespace<R>; readonly search: Host.Fn<R> } => {
  const state = (run.metadata ??= { maxToolCalls: maxToolCalls ?? null, calls: [] }) as unknown as State
  const runState = run
  // The input of each durable call started in this runtime, for `tool.after` once it ends.
  const invocations = new Map<string, ToolInvocation>()
  const root = prepared.root

  // Counts a call against `maxToolCalls` per logical runId so concurrent session cells keep separate budgets.
  const admit = (name: string, key: string, idempotent: boolean): void => {
    if (idempotent && state.calls.some((call) => call.key === key)) return
    const owner = runOfKey(key) ?? runState.id
    if (state.maxToolCalls !== null) {
      let used = 0
      for (const call of state.calls) if (runOfKey(call.key) === owner) used++
      if (used >= state.maxToolCalls) {
        throw toolRuntimeError(
          "ToolCallLimitExceeded",
          `Execution exceeded its tool-call limit of ${state.maxToolCalls}.`,
        )
      }
    }
    state.calls.push({ name, key })
  }

  // A call's arguments as the tool's decoded input; throws the failure the call fails with.
  const decode = (name: string, tool: Tool<R>, args: ReadonlyArray<unknown>): unknown => {
    const json = args.map(toJson)
    const normalized = json.length === 0 ? [{}] : json
    if (normalized.length !== 1)
      throw toolRuntimeError("InvalidToolInput", `Tool '${name}' expects at most one input object.`)
    const input = normalized[0]
    const field = typeof input === "string" ? stringParameter(tool)?.name : undefined
    try {
      return decodeToolInput(tool, field === undefined ? input : { [field]: input })
    } catch (cause) {
      throw toolRuntimeError(
        "InvalidToolInput",
        `Invalid input for tool '${name}': ${String(cause)}`,
        name === "search"
          ? ['Pass search a query string or an object, such as search("issues") or search({ namespace: "github" }).']
          : ["The signature may have changed. Use search to get the current signature."],
      )
    }
  }

  // A tool's own failure becomes a ToolError; interruption passes through.
  const failure = <A>(effect: Effect.Effect<A, unknown, R>) =>
    effect.pipe(
      Effect.catchCause((cause) => {
        if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
        return Effect.fail(
          toolError(
            Cause.prettyErrors(cause)
              .map((error) => (error.cause ? Formatter.format(error) : error.message || error.name))
              .join("\n"),
          ),
        )
      }),
    )

  // The same round trip a tool result would take through text: exact JSON.stringify semantics.
  const output = (name: string, tool: Tool<R>, raw: unknown) =>
    Effect.try({
      try: (): Json | undefined => {
        const text = JSON.stringify(decodeToolOutput(tool, raw))
        return text === undefined ? undefined : JSON.parse(text)
      },
      catch: (cause) => toolRuntimeError("InvalidToolOutput", `Invalid output from tool '${name}': ${cause}`),
    })

  const gated =
    (offered?: Effect.Effect<boolean, never, R>, unknown?: () => HostFailure) =>
    <A>(effect: Effect.Effect<A, unknown, R>): Effect.Effect<A, unknown, R> =>
      offered === undefined ? effect : Effect.flatMap(offered, (ok) => (ok ? effect : Effect.fail(unknown!())))

  const executeTool = (
    name: string,
    tool: Tool<R>,
    run: ExecuteFn<unknown, unknown, R>,
    args: ReadonlyArray<unknown>,
    call: Host.Call,
    idempotent: boolean,
    offered?: Effect.Effect<boolean, never, R>,
    unknown?: () => HostFailure,
  ) =>
    diagnosed(
      Effect.suspend(() => {
        const key = call.key
        // An idempotent call the run admitted before a suspend is the same call running again.
        const again = idempotent && state.calls.some((candidate) => candidate.key === key)
        let input: unknown
        try {
          input = decode(name, tool, args)
          admit(name, key, idempotent)
        } catch (error) {
          return Effect.fail(error)
        }
        return hooked(
          { name, input, key },
          beforeOnce(runState, key, hooks["tool.before"]),
          hooks["tool.after"],
          Effect.flatMap(
            failure(Effect.suspend(() => run(input, { key, again, suspending: call.suspending, idempotent }))),
            (raw) => output(name, tool, raw),
          ),
          call.suspending,
        )
      }).pipe(gated(offered, unknown)),
    )

  const durableFn = (
    name: string,
    tool: Tool<R>,
    durable: Durable<unknown, unknown, R>,
    offered?: Effect.Effect<boolean, never, R>,
    unknown?: () => HostFailure,
  ) =>
    Host.durableFn<Json, R>({
      start: (args, call) => {
        // The data start returned, as soon as it exists: an interrupt before psychoscript saves it leaves the call
        // running with nothing that will wait on or cancel it, since psychoscript only cancels calls that started.
        let data: Json | undefined
        return diagnosed(
          Effect.gen(function* () {
            const key = call.key
            const input = yield* Effect.try({ try: () => decode(name, tool, args), catch: (error) => error })
            yield* Effect.try({ try: () => admit(name, key, false), catch: (error) => error })
            const invocation: ToolInvocation = { name, input, key }
            invocations.set(key, invocation)
            const before = hooks["tool.before"]
            const after = hooks["tool.after"]
            const started = failure(Effect.suspend(() => durable.start(input, { key }))).pipe(
              Effect.flatMap((raw) =>
                Effect.try({
                  try: (): Json => {
                    const text = JSON.stringify(raw)
                    const normalized: Json = text === undefined ? null : JSON.parse(text)
                    data = normalized
                    return normalized
                  },
                  catch: (cause) =>
                    toolRuntimeError("InvalidToolOutput", `Invalid start data from tool '${name}': ${cause}`),
                }),
              ),
            )
            const observed =
              after === undefined
                ? started
                : Effect.onError(started, (cause) => {
                    invocations.delete(key)
                    return after(invocation, causeResult(cause))
                  })
            return yield* before === undefined ? observed : Effect.andThen(before(invocation), observed)
          }).pipe(gated(offered, unknown)),
        ).pipe(
          Effect.onExit((exit) => {
            // A suspend detaches the call and its work is waited on at resume; only a real abort stops it here.
            if (data === undefined || call.suspending() || Exit.isSuccess(exit)) return Effect.void
            if (!Cause.hasInterruptsOnly(exit.cause)) return Effect.void
            return Effect.ignoreCause(
              failure((durable.cancel as (data: Json) => Effect.Effect<void, unknown, R>)(data)),
            )
          }),
        )
      },
      wait: (data, call) => {
        const key = call.key
        const wait = durable.wait as (data: Json, context: ToolContext) => Effect.Effect<unknown, unknown, R>
        const after = hooks["tool.after"]
        const waited = Effect.gen(function* () {
          const raw = yield* failure(Effect.suspend(() => wait(data, { key })))
          return yield* output(name, tool, raw)
        })
        if (after === undefined) return diagnosed(waited)
        const known = invocations.get(key)
        const invocation =
          known !== undefined
            ? Effect.succeed(known)
            : Effect.try({
                try: (): ToolInvocation => ({ name, input: decode(name, tool, call.args), key }),
                catch: (error) => error,
              })
        return diagnosed(
          Effect.flatMap(invocation, (invocation) =>
            Effect.onExit(waited, (exit) => {
              if (call.suspending()) return Effect.void
              invocations.delete(key)
              if (Exit.isSuccess(exit)) return after(invocation, { status: "success", value: exit.value })
              return after(invocation, causeResult(exit.cause))
            }),
          ),
        )
      },
      cancel: (data) => diagnosed(failure((durable.cancel as (data: Json) => Effect.Effect<void, unknown, R>)(data))),
    })

  // Each canonical path's host function, made once per run when it is first called.
  const functions = new Map<string, Host.Fn<R> | Host.DurableFn<R>>()
  const toolFunction = (
    name: string,
    tool: Tool<R>,
    offered?: Effect.Effect<boolean, never, R>,
    unknown?: () => HostFailure,
  ): Host.Fn<R> | Host.DurableFn<R> => {
    const known = functions.get(name)
    if (known !== undefined) return known
    const execute = tool.execute
    const made =
      "_tag" in execute && execute._tag === "CodeModeDurable"
        ? durableFn(name, tool, execute, offered, unknown)
        : Host.fn(
            (args, call) =>
              executeTool(
                name,
                tool,
                "_tag" in execute ? execute.execute : execute,
                args,
                call,
                "_tag" in execute && execute._tag === "CodeModeIdempotent",
                offered,
                unknown,
              ),
            { type: "async", idempotent: "_tag" in execute && execute._tag === "CodeModeIdempotent" },
          )
    functions.set(name, made as Host.Fn<R> | Host.DurableFn<R>)
    return made as Host.Fn<R> | Host.DurableFn<R>
  }

  // Each argument is a request, or an array of them.
  let searchTool: Tool | undefined
  const searchCall = (args: ReadonlyArray<unknown>, call: Host.Call) => {
    const tool = (searchTool ??= makeSearchTool(prepared.searchIndex))
    return executeTool(
      "search",
      tool,
      tool.execute as ExecuteFn<unknown, unknown, R>,
      [{ requests: args.flatMap((arg) => (Array.isArray(arg) ? arg : [arg])) }],
      call,
      false,
    )
  }
  const search = Host.fn(searchCall, { type: "sync-thenable" })
  // Models often write `tools.search(...)` for the bare `search(...)`; it is honored unless a tool owns that path.
  const searchAlias = Host.fn(searchCall, { type: "async" })

  return {
    tools: Host.namespace<R>({
      keys: (path) => namespaceKeys(root, path),
      resolve: (path) => {
        const segments = canonicalSegments(path)
        const canonical = segments.join(".")
        const node = lookup(root, segments)
        if (node?.tool !== undefined) return toolFunction(canonical, node.tool)
        if (segments.length === 1 && segments[0] === "search" && node === undefined) return searchAlias as Host.Fn<R>
        const extra = unlisted?.(canonical)
        if (extra !== undefined) {
          return toolFunction(canonical, extra.tool, extra.offered, () => missError(root, segments, prepared))
        }
        // Tools are async, so a call to a missing one rejects its promise rather than throwing at the call.
        return Host.fn(() => Effect.fail(missError(root, segments, prepared)), { type: "async" })
      },
    }),
    search: search as Host.Fn<R>,
  }
}

/**
 * A tool argument as JSON, as `JSON.stringify` would give it, with a few departures so a mistake is not a silent `{}`:
 * an Error gives its name, message, and own fields, a Set its items, a URLSearchParams its query string, and a
 * Uint8Array asks to be encoded as text first. A `__proto__` key is dropped.
 */
const toJson = (value: unknown): Json | undefined => {
  if (value === undefined || typeof value === "function") return undefined
  if (value === null || typeof value === "string" || typeof value === "boolean") return value
  if (typeof value === "number") return Number.isFinite(value) ? value : null
  if (typeof value !== "object") return undefined
  if (value instanceof Date) return Number.isFinite(value.getTime()) ? value.toISOString() : null
  if (value instanceof URL) return value.href
  if (value instanceof URLSearchParams) return value.toString()
  if (value instanceof Headers) return Object.fromEntries(value)
  if (value instanceof Uint8Array) {
    throw new HostFailure(
      "InvalidDataValue",
      "A Uint8Array cannot cross to a tool; pass text instead, e.g. `new TextDecoder().decode(bytes)` or `bytes.toBase64()`.",
    )
  }
  const items = Array.isArray(value) ? value : value instanceof Set ? [...value] : undefined
  if (items !== undefined) return Array.from(items, (item) => toJson(item) ?? null)
  const out: Record<string, Json> = {}
  const fields: Array<readonly [string, unknown]> =
    value instanceof Error
      ? [["name", value.name], ["message", value.message], ...Object.entries(value)]
      : value instanceof Map || value instanceof RegExp
        ? []
        : Object.entries(value)
  for (const [key, item] of fields) {
    if (key === "__proto__") continue
    const json = toJson(item)
    if (json !== undefined) out[key] = json
  }
  return out
}

export * as ToolRuntime from "./tool-runtime.js"

const compareText = (left: string, right: string) => (left < right ? -1 : left > right ? 1 : 0)
