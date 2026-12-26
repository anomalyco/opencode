// Writes crates/plugin/src/script/opencode-plugin.d.ts: the ambient declaration of `opencode:plugin`.
// Emits only the contract definitions (crates/plugin-abi/schema/v2.json) and HTTP API schemas (openapi.json)
// reachable from the script plugin surface; `Setup`, `Read`, `Host` and `View` match crates/plugin/src/bindings.rs.
import { scriptPath } from "../path.ts"

type Schema = {
  $ref?: string
  type?: string | string[]
  enum?: (string | number | boolean | null)[]
  const?: string | number | boolean | null
  description?: string
  properties?: Record<string, Schema>
  required?: string[]
  additionalProperties?: boolean | Schema
  items?: Schema
  prefixItems?: Schema[]
  oneOf?: Schema[]
  anyOf?: Schema[]
  not?: Schema
  allOf?: Schema[]
}

type Route = {
  operationId: string
  requestBody?: { content: Record<string, { schema: Schema }> }
  responses: Record<string, { content?: Record<string, { schema: Schema }> }>
}

type Operation = {
  method: string
  path: string
  fields: Array<[string, "params" | "query" | "headers" | "payload" | "wildcard", boolean, string | null]>
  body: "object" | "json" | "bytes" | null
  reply: "json" | "data" | "empty" | "binary" | "sse"
}

const root = scriptPath(import.meta.url, "../..")
const schema = (await Bun.file(`${root}crates/plugin-abi/schema/v2.json`).json()) as {
  $defs: Record<string, Schema>
  "x-abi": { major: number; minor: number }
}
const openapi = (await Bun.file(`${root}../protocol/openapi.json`).json()) as {
  components: { schemas: Record<string, Schema> }
  paths: Record<string, Record<string, Route>>
}
const components = openapi.components.schemas
const operations = (await Bun.file(`${root}crates/plugin/src/operations.json`).json()) as Record<string, Operation>

const usedDefs = new Set<string>()
const reached = new Map<string, string>()

function server(name: string) {
  if (!components[name]) throw new Error(`plugin-types-ts: openapi.json has no schema ${name}`)
  const joined = name
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join("")
  const tsName = schema.$defs[joined] ? `Api${joined}` : joined
  const known = reached.get(tsName)
  if (known !== undefined && known !== name) throw new Error(`plugin-types-ts: ${known} and ${name} are both ${tsName}`)
  reached.set(tsName, name)
  return tsName
}

function reference(fragment: string, indent: string): string {
  const [name, ...rest] = fragment.replace(/^\/components\/schemas\//, "").split("/")
  if (rest.length === 0) return server(name)
  const part = rest.reduce<unknown>(
    (at, step) =>
      at && typeof at === "object"
        ? (at as Record<string, unknown>)[step.replace(/~1/g, "/").replace(/~0/g, "~")]
        : undefined,
    components[name],
  )
  if (!part || typeof part !== "object") throw new Error(`plugin-types-ts: openapi.json has no ${fragment}`)
  return ts(part as Schema, indent)
}

function resolved(target: Schema): Schema {
  const fragment = target.$ref?.split("#")[1]
  if (!fragment?.startsWith("/components/schemas/")) return target
  return resolved(components[fragment.slice("/components/schemas/".length)])
}

// Translates the Luau-syntax field types in `operations.json` (`script/rust/example.ts`) into TypeScript.
function translateFieldType(raw: string): { type: string; optional: boolean } {
  let at = 0
  const skip = () => {
    while (at < raw.length && /\s/.test(raw[at])) at++
  }
  const expect = (char: string) => {
    skip()
    if (raw[at] !== char) throw new Error(`plugin-types-ts: expected '${char}' in ${raw}`)
    at++
  }
  const parseUnion = (): string => {
    const parts = [parseAtom()]
    while ((skip(), raw[at] === "|")) {
      at++
      parts.push(parseAtom())
    }
    const unique = [...new Set(parts)]
    return unique.length === 1 ? unique[0] : unique.join(" | ")
  }
  const parseAtom = (): string => {
    skip()
    let base: string
    if (raw[at] === "(") {
      at++
      const inner = parseUnion()
      expect(")")
      base = inner.includes(" | ") ? `(${inner})` : inner
    } else if (raw[at] === '"') {
      const start = at++
      while (at < raw.length && raw[at] !== '"') at += raw[at] === "\\" ? 2 : 1
      at++
      base = raw.slice(start, at)
    } else if (raw[at] === "{") {
      base = parseTable()
    } else {
      const start = at
      while (at < raw.length && /[A-Za-z0-9_]/.test(raw[at])) at++
      const ident = raw.slice(start, at)
      if (!ident) throw new Error(`plugin-types-ts: unexpected token at ${at} in ${raw}`)
      base = ident === "any" ? "unknown" : ident
    }
    skip()
    if (raw[at] !== "?") return base
    at++
    return base === "unknown" ? "unknown" : `${base} | undefined`
  }
  const parseTable = (): string => {
    at++
    skip()
    if (raw.slice(at).startsWith("[string]:")) {
      at += "[string]:".length
      const value = parseUnion()
      expect("}")
      return `Record<string, ${value}>`
    }
    const isObject = /^(\[[^\]]+\]|[A-Za-z_][A-Za-z0-9_]*)\s*:/.test(raw.slice(at))
    if (!isObject) {
      const item = parseUnion()
      expect("}")
      return arrayOf(stripParens(item))
    }
    const entries: string[] = []
    while ((skip(), raw[at] !== "}")) {
      const name = raw[at] === "[" ? (at++, ((v) => (expect("]"), v))(parseAtom())) : parseIdent()
      expect(":")
      const parsed = splitOptional(parseUnion())
      entries.push(`${name}${parsed.optional ? "?" : ""}: ${parsed.type}`)
      skip()
      if (raw[at] === ",") at++
    }
    at++
    return `{ ${entries.join("; ")} }`
  }
  const parseIdent = () => {
    const start = at
    while (at < raw.length && /[A-Za-z0-9_]/.test(raw[at])) at++
    return raw.slice(start, at)
  }
  const result = parseUnion()
  skip()
  if (at !== raw.length) throw new Error(`plugin-types-ts: trailing input at ${at} in ${raw}`)
  return splitOptional(stripParens(result))
}

function splitOptional(type: string): { type: string; optional: boolean } {
  if (type.endsWith(" | undefined")) return { type: stripParens(type.slice(0, -" | undefined".length)), optional: true }
  return { type, optional: false }
}

function stripParens(type: string): string {
  if (!type.startsWith("(") || !type.endsWith(")")) return type
  let depth = 0
  for (let i = 0; i < type.length; i++) {
    if (type[i] === "(") depth++
    else if (type[i] === ")") depth--
    if (depth === 0 && i < type.length - 1) return type
  }
  return type.slice(1, -1)
}

function client(indent: string): string {
  type Tree = { operation?: string; children: Map<string, Tree> }
  const top: Tree = { children: new Map() }
  for (const name of Object.keys(operations).toSorted()) {
    const node = name.split(".").reduce((at, part) => {
      if (!at.children.has(part)) at.children.set(part, { children: new Map() })
      return at.children.get(part)!
    }, top)
    node.operation = name
  }
  const write = (tree: Tree, at: string): string => {
    const inner = `${at}  `
    const lines = [...tree.children].map(([name, child]) => {
      const type = child.children.size === 0 ? callable(child.operation!, inner, true) : write(child, inner)
      return `${inner}${key(name)}: ${type}`
    })
    if (tree.operation !== undefined) lines.unshift(`${inner}${callable(tree.operation, inner, false)}`)
    return `{\n${lines.join("\n")}\n${at}}`
  }
  return write(top, indent)
}

function callable(name: string, indent: string, arrow: boolean): string {
  const operation = operations[name]
  const route =
    openapi.paths[operation.path.replace(/:([A-Za-z_][A-Za-z0-9_]*)/g, "{$1}")]?.[operation.method.toLowerCase()]
  if (!route) throw new Error(`plugin-types-ts: openapi.json has no ${operation.method} ${operation.path} (${name})`)
  const body = route.requestBody?.content["application/json"]?.schema
  const inner = `${indent}  `
  const fields = operation.fields.map(([field, source, optional, type]) => {
    if (source !== "payload") {
      const parsed = translateFieldType(type!)
      return `${inner}${key(field)}${optional || parsed.optional ? "?" : ""}: ${parsed.type}`
    }
    const written =
      operation.body === "bytes"
        ? "string"
        : operation.body === "json"
          ? ts(body!, inner)
          : ts(resolved(body!).properties![field], inner)
    return `${inner}${key(field)}${optional ? "?" : ""}: ${written}`
  })
  const input = fields.length === 0 ? "{}" : `{\n${fields.join("\n")}\n${indent}}`
  const blank = operation.fields.every(([, , optional]) => optional)
  return `(input${blank ? "?" : ""}: ${input})${arrow ? " =>" : ":"} Promise<${output(operation, route, indent)}>`
}

function output(operation: Operation, route: Route, indent: string): string {
  if (operation.reply === "empty" || operation.reply === "sse") return "void"
  if (operation.reply === "binary") return "string"
  const status = Object.keys(route.responses).find((code) => code.startsWith("2"))!
  const reply = route.responses[status].content?.["application/json"]?.schema
  if (!reply) return "unknown"
  const data = operation.reply === "data" ? resolved(reply).properties?.data : reply
  if (!data) throw new Error(`plugin-types-ts: ${route.operationId} answers in data, which its reply lacks`)
  return ts(data, indent)
}

function key(name: string) {
  return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name) ? name : JSON.stringify(name)
}

function literal(value: string | number | boolean | null) {
  if (value === null) return "null"
  return typeof value === "string" ? JSON.stringify(value) : String(value)
}

function union(types: string[]) {
  const unique = [...new Set(types)]
  if (unique.includes("unknown")) return "unknown"
  if (unique.includes("any")) return "any"
  return unique.length === 1 ? unique[0] : unique.join(" | ")
}

function arrayOf(item: string) {
  return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(item) ? `${item}[]` : `Array<${item}>`
}

function ts(target: Schema, indent: string): string {
  if (target.$ref) {
    if (target.$ref.startsWith("#/$defs/")) {
      const name = target.$ref.slice("#/$defs/".length)
      usedDefs.add(name)
      return name
    }
    const fragment = target.$ref.split("#")[1]
    if (fragment?.startsWith("/components/schemas/")) return reference(fragment, indent)
    throw new Error(`plugin-types-ts: a reference this writer does not follow: ${target.$ref}`)
  }
  if (target.const !== undefined) return literal(target.const)
  if (target.enum) return union(target.enum.map(literal))
  const alternatives = target.oneOf ?? target.anyOf
  if (alternatives) {
    const present = alternatives.filter((alt) => !(alt.not !== undefined && Object.keys(alt.not).length === 0))
    if (present.length === 0) return "never"
    return union(present.map((alt) => ts(alt, indent)))
  }
  if (target.allOf) {
    // A part with only a description (a field's description on a shared type) adds no type.
    const typed = target.allOf.filter((part) =>
      Object.keys(part).some((key) => !["title", "description", "default", "examples"].includes(key)),
    )
    const parts = typed.map((part) => {
      const rendered = ts(part, indent)
      return rendered.includes(" | ") ? `(${rendered})` : rendered
    })
    if (parts.length === 0) return "unknown"
    return parts.length === 1 ? parts[0] : parts.join(" & ")
  }
  if (Array.isArray(target.type)) {
    return union(target.type.map((entry) => ts({ ...target, type: entry }, indent)))
  }
  switch (target.type) {
    case "string":
      return "string"
    case "integer":
    case "number":
      return "number"
    case "boolean":
      return "boolean"
    case "null":
      return "null"
    case "array": {
      if (target.prefixItems && !target.items) {
        return `[${target.prefixItems.map((item) => ts(item, indent)).join(", ")}]`
      }
      if (target.prefixItems && target.items) {
        const head = target.prefixItems.map((item) => ts(item, indent)).join(", ")
        return `[${head}, ...${arrayOf(ts(target.items, indent))}]`
      }
      return arrayOf(ts(target.items ?? {}, indent))
    }
    case "object":
    case undefined: {
      if (!target.properties) {
        if (typeof target.additionalProperties === "object")
          return `Record<string, ${ts(target.additionalProperties, indent)}>`
        return target.type === "object" ? "Record<string, unknown>" : "unknown"
      }
      return fields(target.properties, new Set(target.required ?? []), indent)
    }
  }
  return "unknown"
}

function fields(
  properties: Record<string, Schema>,
  required: Set<string>,
  indent: string,
  params?: Record<string, string>,
) {
  const inner = indent + "  "
  const lines = Object.entries(properties).map(([name, field]) => {
    const type = params?.[name] ?? ts(field, inner)
    const optional = required.has(name) ? "" : "?"
    return `${inner}${key(name)}${optional}: ${type}`
  })
  if (lines.length === 0) return "Record<string, never>"
  return `{\n${lines.join("\n")}\n${indent}}`
}

// The fields of `target` (or of its `oneOf` variant whose `type` is `kind`) excluding `omit`.
function shape(target: Schema, omit: string[], kind?: string, required?: string[]) {
  const variant = kind ? target.oneOf?.find((entry) => entry.properties?.type?.const === kind) : target
  if (!variant?.properties) throw new Error(`plugin-types-ts: no ${kind ?? "object"} in the schema`)
  return fields(
    Object.fromEntries(Object.entries(variant.properties).filter(([name]) => !omit.includes(name))),
    new Set(required ?? variant.required ?? []),
    "  ",
  )
}

function doc(text: string | undefined, indent = "  ") {
  if (!text) return []
  const lines = text.replace(/\*\//g, "*\\/").split("\n")
  if (lines.length === 1) return [`${indent}/** ${lines[0]} */`]
  return [`${indent}/**`, ...lines.map((line) => `${indent} * ${line}`), `${indent} */`]
}

// Build the plugin API surface first so only reachable contract `$defs` and HTTP API schemas are emitted.
const api = `  // The plugin's objects -------------------------------------------------------------------------------------------

  /** The version a host serves the plugin: its major, its minor of that major, and its optional features. */
  export interface Abi {
    major: number
    minor: number
    features: string[]
  }

  /** What a render or a view reads; every read of one call sees one store snapshot. */
  export interface Read {
    themeMode(): "dark" | "light"
    color(token: string): Rgba | undefined
    storageGet(key: string): unknown
    session(id: string): Session | undefined
    sessions(): Session[]
    family(id: string): Family
    /**
     * The loaded messages of session \`id\`, oldest first. They hold no provider replay state: no \`native\` (a
     * completed compaction's is \`{ messages: true }\` when the provider kept a window), \`snapshot\`, \`rawFinish\` or
     * running tool \`data\`. A user file the server keeps as a blob (\`experimental.media_blob\`) holds its
     * \`media:<hash>\` ref in \`data\`; \`experimental.media.get\` reads its bytes.
     */
    messages(id: string): ${server("Session.Message.Info")}[]
    /** The inbox items of session \`id\` the server has not delivered yet, oldest first; empty while its inbox is not loaded. */
    pending(id: string): ${server("Session.Inbox.Info")}[]
    /** The models of \`location\`, or where the TUI works; \`undefined\` while they are not loaded. */
    models(location?: LocationRef): ${server("Model.Info")}[] | undefined
    /** The providers of \`location\`, or where the TUI works; \`undefined\` while they are not loaded. */
    providers(location?: LocationRef): ${server("Provider.Info")}[] | undefined
    /** The OpenCode Console workspace's usage limits; \`undefined\` while they are not loaded. */
    limits(): ${server("UsageLimits.Info")} | undefined
    model(): ${server("Model.Ref")} | undefined
    info(): Info
    route(): Route
    interactive(): boolean
    shortcut(name: string): string | undefined
    dialogOpen(key: string): boolean
    /** The pending key sequence, one entry a stroke; empty when none is pending. */
    keymapPending(): KeymapPending[]
    composer(): Composer | undefined
    tabs(): Tab[]
    /** Whether session tabs are on in this TUI. */
    tabsEnabled(): boolean
    theme(): string | undefined
    themes(): string[]
    selection(): string | undefined
    rect(id: string): NodeRect | undefined
    focused(): Focused
    mode(): string | undefined
    mount(): MountId | undefined
    setting(name: string): unknown
    plugins(): PluginEntry[]
    /** The host's version and its optional features. */
    abi(): Abi
    /** Whether the host has optional feature \`name\` (\`FOCUS_INPUT\`, \`FENCE_NODE\`, \`IMAGE_BOUNDS\`). */
    hasFeature(name: string): boolean
    /** The seconds local time is east of UTC at \`at\`, in milliseconds since the epoch: it depends on the date. */
    utcOffset(at: number): number
    /** The cells \`text\` takes in a row and its graphemes, as the host draws it: pad and cut columns by it. */
    measure(text: string): Measure
  }

  /**
   * What a handler acts with: the reads, and effects, which wait until the outermost call returns. A render or a view
   * that calls an effect fails. The waiting calls (\`fetch\`, \`foreground\`, \`select\`, \`prompt\`, \`confirm\`,
   * \`alert\`) return a Promise that settles when the host delivers the answer.
   */
  export interface Host extends Read {
    storageSet(key: string, value: unknown): void
    storageMerge(key: string, fields: Record<string, unknown>): void
    dispatch(name: string, input?: string): void
    /**
     * Enables or disables the plugin's own command \`name\`, once the call returns: a disabled command binds no key
     * and is in neither the palette nor the slash list.
     */
    setEnabled(name: string, enabled: boolean): void
    toast(toast: Toast): void
    attention(attention: Attention): void
    openRoute(name: string): void
    navigate(route: Route): void
    dialog(dialog: Dialog): void
    copy(text: string, thenAction?: Action): void
    editComposer(edit: ComposerEdit): void
    setTitle(title: string): void
    setVariant(variant?: string | null): boolean
    setModel(provider: string, model: string): void
    editTab(edit: TabEdit): boolean
    clearSelection(): void
    setTheme(name: string): boolean
    setSetting(name: string, value: unknown): void
    scroll(target: Target, verb: Scroll): void
    openPanel(open: OpenPanel): void
    closePanel(surface: string): void
    overlay(overlay: Overlay): void
    closeOverlay(surface: string): void
    focus(id: string): void
    blur(): void
    setMode(mode?: string | null): void
    releaseKeys(): void
    /**
     * Waits for the reply: resolves to its body (\`undefined\` without one), or rejects with a \`HostError\` or
     * \`AbortError\`.
     */
    fetch(fetch: Fetch): Promise<unknown>
    /**
     * Waits until the program exits: resolves to its exit code (\`undefined\` when a signal ended it, which
     * \`signal\` names), or rejects with why it did not start.
     */
    foreground(program: Foreground): Promise<{ code?: number; signal?: string }>
    /** Shows a select and waits: resolves to the value of the option picked, or \`undefined\` when closed without one. */
    select(select: SelectSpec): Promise<string | undefined>
    /** Shows a one-line prompt and waits: resolves to the text entered, or \`undefined\` when closed without one. */
    prompt(prompt: PromptSpec): Promise<string | undefined>
    /** Shows a confirm and waits: resolves to \`true\` or \`false\`, or \`undefined\` when closed without an answer. */
    confirm(confirm: ConfirmSpec): Promise<boolean | undefined>
    /** Shows an alert and waits until it closed. */
    alert(alert: AlertSpec): Promise<void>
  }

  /** A select as \`host.select\` shows it: the contract's \`Select\` without its \`action\`. */
  export type SelectSpec = Omit<Select, "action">

  /** A prompt as \`host.prompt\` shows it. */
  export type PromptSpec = ${shape(schema.$defs.Dialog, ["type", "action"], "prompt")}

  /** A confirm as \`host.confirm\` shows it: the contract's \`Confirm\` without its \`action\`. */
  export type ConfirmSpec = Omit<Confirm, "action">

  /** An alert as \`host.alert\` shows it: the contract's \`Alert\` without its \`action\`. */
  export type AlertSpec = Omit<Alert, "action">

  /** A surface's view: what it reads, its input, and a memo that keeps a subtree while its value stays. */
  export interface View {
    readonly read: Read
    readonly input: SurfaceInput
    memo(key: string, value: unknown, build: (view: View) => Node): Node
  }

  /** Where a slot claim goes; \`kind\` is \`"append"\` when left out. */
  export type At = ${shape(schema.$defs.SlotClaim, ["mount", "size"], undefined, ["path"])}

  /** A command; only \`name\` is needed, the rest are the contract's defaults. */
  export type CommandSpec = ${shape(schema.$defs.Command, [], undefined, ["name"])}

  /** A surface as \`setup.surface\` takes it. */
  export type SurfaceSpec = ${shape(schema.$defs.SurfaceClaim, ["draw", "notify", "layout", "handler"])}

  /**
   * What setup registers on; each method holds only while setup runs. A handler given a \`host\` (a command's, an
   * event's, a mount's, a layer's or a surface's) may be \`async\` and wait on the host; a key handler that waits
   * has taken its key. A command that returns \`"pass"\` declines the key that ran it, which goes on to whatever
   * else takes it. Renders, views, code blocks and \`onDispose\` are synchronous and cannot wait.
   */
  export interface Setup {
    readonly id: string
    /** The \`options\` of the plugin's \`plugins\` entry, decoded. */
    readonly options: unknown
    readonly host: Host
    storageKey(key: string): void
    command(command: CommandSpec, run: (host: Host, input?: string) => "pass" | void | Promise<"pass" | void>): void
    slot(at: At, render: (read: Read, input: SlotInput, changed: Changed) => Render | null | undefined | void): void
    /**
     * Calls \`run\` as the host mounts the claim registered last at \`at\` (\`true\`, before it first renders)
     * and as it unmounts it (\`false\`).
     */
    onMount(at: At, run: (host: Host, input: SlotInput, mounted: boolean) => void | Promise<void>): void
    route(name: string, render: (read: Read, changed: Changed) => Render | null | undefined | void): void
    onRouteMount(name: string, run: (host: Host, mounted: boolean) => void | Promise<void>): void
    codeBlock(language: string, render: (read: Read, fence: Fence) => Fenced | null | undefined | void): void
    /** \`event\` is one of the API's events, a union tagged by \`type\`: \`if (event.type === "…")\` narrows it. */
    onEvent(types: string[], run: (host: Host, event: ${server("V2Event")}) => void | Promise<void>): void
    onDispose(run: (host: Host) => void): void
    layer(layer: Layer, handler: (host: Host, event: InputEvent) => Handled | void | Promise<Handled | void>): void
    surface(
      surface: SurfaceSpec,
      view: (view: View) => Node,
      handler?: (host: Host, event: InputEvent) => Handled | void | Promise<Handled | void>,
    ): void
  }

  /** The style \`span\` adds to a span's text. */
  export type SpanStyle = Partial<Omit<Span, "text">>

  /** The fields \`text\` adds to a text node. */
  export type TextProps = ${shape(schema.$defs.Node, ["type", "spans"], "text", [])}

  /** The fields \`column\` and \`row\` add to a box. */
  export type BoxProps = ${shape(schema.$defs.Node, ["type", "row", "children"], "box", [])}

  /** The definition returned by \`define\`, exported as default from a plugin's entry module. */
  export interface PluginDefinition {
    readonly setup: (setup: Setup) => void
  }

  /**
   * The API's operations, by the generated client's names: \`await client.session.inbox.list({ sessionID: id })\`
   * waits, as \`host.fetch\` does, and resolves to the operation's output (the reply's \`data\` where it answers in
   * \`data\`) or rejects with a \`HostError\` or \`AbortError\`.
   */
  export type Client = ${client("  ")}

  export const contract: string
  export const client: Client
  export const IMAGE_BOUNDS: string
  export const FOCUS_INPUT: string
  export const FENCE_NODE: string
  export const KEEP: Render
  export const HIDE: Render

  export function define(setup: (setup: Setup) => void): PluginDefinition
  export function span(text: string, style?: SpanStyle): Span
  export function text(content: string | Span[], props?: TextProps): Node
  export function column(children: Node[], props?: BoxProps): Node
  export function row(children: Node[], props?: BoxProps): Node
  /**
   * A slot or route render of \`node\`; the host draws it with the node kinds a render takes (box, text, slot,
   * markdown and spinner).
   */
  export function show(node: Node): Render
  export function command(name: string, input?: string): Action
  export function click(name: string, input?: string): Click
  /** Starts \`f(...)\` as a task of its own, from a handler, a task or setup; it runs until it ends or waits. */
  export function spawn<Args extends unknown[]>(f: (...args: Args) => void | Promise<void>, ...args: Args): void
  /**
   * Runs each function as a task and waits until all settle: resolves to their values in order, or rejects with the
   * first error.
   */
  export function all<T extends readonly (() => unknown)[]>(
    fns: readonly [...T],
  ): Promise<{ -readonly [K in keyof T]: Awaited<ReturnType<T[K]>> }>
  /**
   * Waits \`ms\` milliseconds on the host's clock, at least 20 and a part of one kept (\`Infinity\` waits for ever).
   * Rejects when the host takes no timer (32 of the plugin wait) or cancels it (\`AbortError\`).
   */
  export function sleep(ms: number): Promise<void>
  /**
   * Runs \`f(host)\` every \`ms\` milliseconds in a task of its own, until \`f\` returns \`false\` or a sleep
   * fails. Started from a mount's handler, it is that mount's and ends when the mount closes.
   */
  export function every(ms: number, f: (host: Host) => boolean | void | Promise<boolean | void>): void
`

// Seed reachable contract `$defs` from the hand-written API surface (ignoring comments).
for (const match of api.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/\b[A-Z][A-Za-z0-9_]*\b/g)) {
  if (schema.$defs[match[0]]) usedDefs.add(match[0])
}

const writtenDefs = new Map<string, string>()
for (let pending = [...usedDefs]; pending.length > 0; pending = [...usedDefs].filter((name) => !writtenDefs.has(name)))
  for (const name of pending) {
    writtenDefs.set(
      name,
      [...doc(schema.$defs[name].description), `  export type ${name} = ${ts(schema.$defs[name], "  ")}`, ""].join(
        "\n",
      ),
    )
  }
const generated = [...writtenDefs.keys()].toSorted().map((name) => writtenDefs.get(name)!)

const envelopes = new Map<string, string>()
function apiType(source: Schema) {
  const properties = source.properties
  if (properties?.id?.$ref !== "#/components/schemas/Event.ID" || !properties.type?.enum || !properties.data)
    return ts(source, "  ")
  const required = new Set(source.required)
  if (!required.has("type") || !required.has("data")) return ts(source, "  ")
  // Match the whole shape, not just its field names: durable versions and optional fields differ.
  const envelope = fields(properties, required, "  ", { type: "Kind", data: "Payload" })
  const name = envelopes.get(envelope) ?? `_Event${envelopes.size + 1}`
  envelopes.set(envelope, name)
  return `${name}<${ts(properties.type, "  ")}, ${ts(properties.data, "  ")}>`
}

const written = new Map<string, string>()
for (
  let pending = [...reached.keys()];
  pending.length > 0;
  pending = [...reached.keys()].filter((name) => !written.has(name))
)
  for (const name of pending) {
    const source = reached.get(name)!
    written.set(
      name,
      [...doc(components[source].description), `  export type ${name} = ${apiType(components[source])}`, ""].join("\n"),
    )
  }
const served = [
  ...[...envelopes].map(([envelope, name]) => `  type ${name}<Kind, Payload> = ${envelope}\n`),
  ...[...written.keys()].toSorted().map((name) => written.get(name)!),
]

const header = `// OpenCode plugin contract ${schema["x-abi"].major}.${schema["x-abi"].minor}: the types of a script plugin, as the module \`opencode:plugin\`.
// Generated from crates/plugin-abi/schema/v2.json by \`bun run generate\` (script/gen/plugin-types-ts.ts). Do not edit.
//
// The host registers the real module; this file only types it for \`tsc\` and editors. Place it beside your plugin
// (or run \`opencode-native plugin types <dir>\`) and check with \`opencode-native plugin check <dir>\`.
//
// Handlers that act may be \`async\`: \`await host.confirm({ ... })\` and \`await host.fetch({ ... })\` wait in a
// straight line, and the plugin goes on with other calls meanwhile. A failed wait rejects with an \`Error\` named
// \`HostError\`, or \`AbortError\` when its mount closed first. A task keeps the owner of the handler that started it:
// what it asks for after a wait is still that mount's, or the activation's. \`sleep\` and \`every\` keep time on the
// host's clock, with no thread.

declare module "opencode:plugin" {
  // The contract's definitions --------------------------------------------------------------------------------------
`

await Bun.write(
  `${root}crates/plugin/src/script/opencode-plugin.d.ts`,
  `${header}\n${generated.join("\n")}\n  // The HTTP API's types (packages/protocol/openapi.json) ${"-".repeat(55)}\n\n${served.join("\n")}\n${api}}\n`,
)
console.log(`plugin-types-ts: ${writtenDefs.size} definitions, ${written.size} of the API's schemas`)
