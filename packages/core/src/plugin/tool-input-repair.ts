export * as ToolInputRepairPlugin from "./tool-input-repair.js"

import { ToolFailure } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import { Effect, JsonSchema, Option, Schema } from "effect"
import { toolExpression } from "@opencode/codemode"
import { isRecord } from "@opencode/util/record"
import { CodeModeTool } from "../codemode/tool.js"
import { definition, isMcp, normalizeContent } from "../tool/runtime.js"

// Repairs apply only when the input schema unambiguously supports them:
// - Stringified root or nested object: '{"limit":"20"}' -> { limit: 20 }
// - Closed object: { limit: "20", extra: true } -> { limit: 20 }, except for MCP tools, whose server may declare fields
//   the registered schema lacks
// - Optional null or empty-object placeholder: { limit: null } -> {}
// - Numeric or boolean string: { limit: "20", enabled: "false" } -> { limit: 20, enabled: false }
// - Nullable field: { count: "2" } -> { count: 2 }
// - Stringified array or compatible item: { tags: '["a"]', count: "2" } -> { tags: ["a"], count: [2] }
// - Positional tuple: { pair: ["2", "false"] } -> { pair: [2, false] }
// - Typed dictionary: { counts: { first: "2" } } -> { counts: { first: 2 } }
// - Nested fields and local references: { items: [{ count: "2" }] } -> { items: [{ count: 2 }] }

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))
const maxDepth = 6

// Tool names models carry over from other harnesses, used only when no tool has that name.
const aliases = new Map([
  ["bash", "shell"],
  ["Bash", "shell"],
])

export const Plugin = define({
  id: "opencode.tool.input.repair",
  effect: (ctx) =>
    Effect.gen(function* () {
      // Calls run under another tool or inside Code Mode, so the result can say how to call it next time. Keyed by the
      // call's own copy of its input, which execute.after receives, so a call that never runs leaves nothing behind.
      const notes = new WeakMap<
        object,
        { readonly called: string; readonly tool: string; readonly expression: string; readonly aliased: boolean }
      >()
      yield* ctx.tool.hook("execute.before", (event) =>
        Effect.gen(function* () {
          // The outer Code Mode tool is built per snapshot rather than registered; its `{ code }`
          // input is trivial, and the tools it calls are repaired normally.
          if (event.tool === "execute") return
          const tools = event.info ? [] : yield* ctx.tool.list()
          const alias = aliases.get(event.tool)
          const aliased = alias === undefined ? undefined : tools.find((tool) => tool.id === alias)
          // A call to a Code Mode tool at the top level runs as a Code Mode call; see Tool's snapshot.execute.
          const target =
            aliased ?? tools.find((tool) => tool.id === event.tool || CodeModeTool.qualifiedName(tool) === event.tool)
          const tool = event.info ?? target
          if (!tool) return
          const called = event.tool
          if (aliased) event.tool = aliased.id
          const schema = definition(tool, event.codemode).inputSchema
          if (event.tool === "shell") event.input = renameCwd(event.input)
          if (schema.type === "object")
            event.input = repair(event.input, schema, { root: schema, dropUnknown: !isMcp(tool) }, 0)
          if (!target || !isRecord(event.input)) return
          const input = { ...event.input }
          event.input = input
          notes.set(input, {
            called,
            tool: target.id,
            expression: toolExpression(CodeModeTool.qualifiedName(target)),
            aliased: aliased !== undefined,
          })
        }),
      )
      yield* ctx.tool.hook("execute.after", (event) =>
        Effect.sync(() => {
          const call = isRecord(event.input) ? notes.get(event.input) : undefined
          if (call === undefined) return
          const inProgram = event.codemode
          if (!inProgram && !call.aliased) return
          const note = `<tool-repair>\n${
            !inProgram
              ? `There is no "${call.called}" tool, so this ran as "${call.tool}". Call "${call.tool}" next time.`
              : call.aliased
                ? `There is no "${call.called}" tool, so this ran inside execute as ${call.expression}(input). Call it there next time.`
                : `${call.called} is a Code Mode tool, so this ran inside execute as ${call.expression}(input). Call it there next time.`
          }\n</tool-repair>`
          // First, so it survives when a long result is cut at the tool output limit.
          if (event.status === "error") {
            event.error = new ToolFailure({
              message: `${note}\n\n${event.error.message}`,
              error: event.error.error,
              metadata: event.error.metadata,
            })
            return
          }
          event.result = {
            ...event.result,
            content: [{ type: "text", text: note }, ...normalizeContent(event.result.content, event.result.output)],
          }
        }),
      )
    }),
})

// Facts read from a schema node once and reused for every call; tool schemas are cached per tool, so nodes are stable.
type Node =
  | { readonly kind: "none" }
  | { readonly kind: "ref"; readonly defs: "$defs" | "definitions"; readonly name: string }
  | { readonly kind: "types"; readonly types: ReadonlySet<unknown>; readonly narrowed: JsonSchema.JsonSchema }
  | { readonly kind: "union"; readonly types: ReadonlySet<unknown>; readonly candidate: JsonSchema.JsonSchema }
  | { readonly kind: "number"; readonly integer: boolean }
  | { readonly kind: "boolean" }
  | {
      readonly kind: "object"
      readonly fields: ReadonlyMap<string, Field>
      readonly required: ReadonlyArray<PropertyKey>
      readonly closed: boolean
      readonly extra: JsonSchema.JsonSchema | undefined
    }
  | {
      readonly kind: "array"
      readonly tuple: ReadonlyArray<JsonSchema.JsonSchema | undefined> | undefined
      readonly rest: JsonSchema.JsonSchema | undefined
      readonly wrap: JsonSchema.JsonSchema | undefined
    }

type Field = {
  readonly schema: JsonSchema.JsonSchema | undefined
  readonly dropsNull: boolean
  readonly dropsEmpty: boolean
}

// What every node of one call's repair shares: the root schema for references, and whether closed objects drop
// undeclared fields.
type Scope = { readonly root: JsonSchema.JsonSchema; readonly dropUnknown: boolean }

const removed = Symbol("removed")
const nodes = new WeakMap<JsonSchema.JsonSchema, Node>()

function repair(value: unknown, schema: JsonSchema.JsonSchema, scope: Scope, depth: number): unknown {
  if (depth > maxDepth) return value
  const node = facts(schema)

  if (node.kind === "ref") {
    const definitions = scope.root[node.defs]
    const target = isRecord(definitions) && Object.hasOwn(definitions, node.name) ? definitions[node.name] : undefined
    return isRecord(target) ? repair(value, target, scope, depth + 1) : value
  }
  if (node.kind === "types") {
    if ((value === null && node.types.has("null")) || node.types.has(typeof value)) return value
    return repair(value, node.narrowed, scope, depth + 1)
  }
  if (node.kind === "union") {
    if (value === null || node.types.has(typeof value)) return value
    return repair(value, node.candidate, scope, depth + 1)
  }
  if (node.kind === "number") {
    if (typeof value !== "string" || value.trim() === "") return value
    const parsed = Number(value)
    return Number.isFinite(parsed) && (!node.integer || Number.isSafeInteger(parsed)) ? parsed : value
  }
  if (node.kind === "boolean") return value === "true" ? true : value === "false" ? false : value
  if (node.kind === "object") return repairObject(value, node, scope, depth)
  if (node.kind === "array") return repairArray(value, node, scope, depth)
  return value
}

function repairObject(value: unknown, node: Extract<Node, { kind: "object" }>, scope: Scope, depth: number): unknown {
  const parsed = typeof value === "string" ? Option.getOrUndefined(decodeJson(value)) : value
  if (!isRecord(parsed)) return value
  const closed = scope.dropUnknown && node.closed && node.required.every((key) => Object.hasOwn(parsed, key))

  return Object.keys(parsed).reduce((result, key) => {
    const current = parsed[key]
    const field = node.fields.get(key)
    const schema = field ? field.schema : closed ? undefined : node.extra
    const drop = field
      ? current === null
        ? field.dropsNull
        : field.dropsEmpty && isRecord(current) && Object.keys(current).length === 0
      : closed
    const next = drop ? removed : schema ? repair(current, schema, scope, depth + 1) : current
    if (next === current) return result
    const copy = result === parsed ? { ...parsed } : result
    if (next === removed) {
      delete copy[key]
      return copy
    }
    copy[key] = next
    return copy
  }, parsed)
}

function repairArray(value: unknown, node: Extract<Node, { kind: "array" }>, scope: Scope, depth: number): unknown {
  const parsed = typeof value === "string" ? Option.getOrUndefined(decodeJson(value)) : value

  if (Array.isArray(parsed)) {
    return parsed.reduce<unknown[]>((result, item, index) => {
      const member = node.tuple && index < node.tuple.length ? node.tuple[index] : node.rest
      const next = member ? repair(item, member, scope, depth + 1) : item
      if (next === item) return result
      const copy = result === parsed ? parsed.slice() : result
      copy[index] = next
      return copy
    }, parsed)
  }

  if (!node.wrap) return value
  const repaired = repair(value, node.wrap, scope, depth + 1)
  const type = node.wrap.type
  const compatible =
    type === "object"
      ? isRecord(repaired)
      : type === "array"
        ? Array.isArray(repaired)
        : type === "integer"
          ? typeof repaired === "number" && Number.isSafeInteger(repaired)
          : type === "number"
            ? typeof repaired === "number" && Number.isFinite(repaired)
            : (type === "string" || type === "boolean") && typeof repaired === type
  return compatible ? [repaired] : value
}

// Models pass `cwd` for shell's `workdir`, which the closed-object repair would otherwise drop, running the command in
// the wrong directory. Renamed unless the call passed `workdir` too.
function renameCwd(input: unknown): unknown {
  if (!isRecord(input) || !Object.hasOwn(input, "cwd") || Object.hasOwn(input, "workdir")) return input
  const { cwd, ...rest } = input
  return { ...rest, workdir: cwd }
}

function facts(schema: JsonSchema.JsonSchema) {
  const cached = nodes.get(schema)
  if (cached) return cached
  const node = compile(schema)
  nodes.set(schema, node)
  return node
}

function compile(schema: JsonSchema.JsonSchema): Node {
  if (typeof schema.$ref === "string") {
    const defs = /^#\/\$defs\/[^/]+$/.test(schema.$ref)
      ? "$defs"
      : /^#\/definitions\/[^/]+$/.test(schema.$ref)
        ? "definitions"
        : undefined
    if (!defs) return { kind: "none" }
    const name = schema.$ref
      .slice(schema.$ref.lastIndexOf("/") + 1)
      .replaceAll("~1", "/")
      .replaceAll("~0", "~")
    return { kind: "ref", defs, name }
  }

  if (Array.isArray(schema.type)) {
    const types = schema.type.filter((type) => type !== "null")
    return types.length === 1
      ? { kind: "types", types: new Set(schema.type), narrowed: { ...schema, type: types[0] } }
      : { kind: "none" }
  }

  if (schema.type === undefined) {
    if (Array.isArray(schema.anyOf) && Array.isArray(schema.oneOf)) return { kind: "none" }
    const branches: unknown = Array.isArray(schema.anyOf) ? schema.anyOf : schema.oneOf
    if (!Array.isArray(branches) || !branches.every(isRecord)) return { kind: "none" }
    const candidates = branches.filter((branch) => branch.type !== "null")
    return candidates.length === 1
      ? { kind: "union", types: new Set(branches.map((branch) => branch.type)), candidate: candidates[0] }
      : { kind: "none" }
  }

  if (schema.type === "number" || schema.type === "integer")
    return { kind: "number", integer: schema.type === "integer" }
  if (schema.type === "boolean") return { kind: "boolean" }
  if (schema.type === "object") return compileObject(schema)
  if (schema.type === "array") return compileArray(schema)
  return { kind: "none" }
}

function compileObject(schema: JsonSchema.JsonSchema): Node {
  const required: ReadonlyArray<PropertyKey> = Array.isArray(schema.required) ? schema.required : []
  const patterned = isRecord(schema.patternProperties)
  const composed = Array.isArray(schema.allOf) || Array.isArray(schema.anyOf) || Array.isArray(schema.oneOf)
  const fields = Object.entries(isRecord(schema.properties) ? schema.properties : {}).map(([key, property]) => {
    if (!isRecord(property)) return [key, { schema: undefined, dropsNull: false, dropsEmpty: false }] as const
    // Only a bare single-type property provably rejects null and `{}`. Compositions, enums,
    // constants, references and nullable flags may accept them, so those are left alone.
    const dropsNull =
      !required.includes(key) &&
      typeof property.type === "string" &&
      property.type !== "null" &&
      !composed &&
      ["anyOf", "oneOf", "allOf", "enum", "const", "$ref", "nullable"].every((keyword) => !(keyword in property))
    return [key, { schema: property, dropsNull, dropsEmpty: dropsNull && property.type !== "object" }] as const
  })
  return {
    kind: "object",
    fields: new Map<string, Field>(fields),
    required,
    closed: schema.additionalProperties === false && !patterned && !composed,
    extra: !patterned && isRecord(schema.additionalProperties) ? schema.additionalProperties : undefined,
  }
}

function compileArray(schema: JsonSchema.JsonSchema): Node {
  const tuple = Array.isArray(schema.prefixItems)
    ? schema.prefixItems
    : Array.isArray(schema.items)
      ? schema.items
      : undefined
  const rest: unknown = tuple
    ? Array.isArray(schema.prefixItems)
      ? schema.items
      : schema.additionalItems
    : schema.items
  return {
    kind: "array",
    tuple:
      tuple &&
      Array.from(tuple, (member: unknown) => member ?? rest).map((member) => (isRecord(member) ? member : undefined)),
    rest: isRecord(rest) ? rest : undefined,
    wrap: !tuple && isRecord(schema.items) ? schema.items : undefined,
  }
}
