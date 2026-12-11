import type { JsonSchema } from "../../schema/index.js"
import { isRecord } from "../../utils/record.js"

const OPENAI_UNSUPPORTED_STRICT = new Set([
  "oneOf",
  "allOf",
  "not",
  "if",
  "then",
  "else",
  "propertyNames",
  "patternProperties",
  "dependentSchemas",
  "unevaluatedProperties",
  "unevaluatedItems",
  "prefixItems",
  "contains",
])

const ANTHROPIC_UNSUPPORTED = new Set([
  "minimum",
  "maximum",
  "exclusiveMinimum",
  "exclusiveMaximum",
  "multipleOf",
  "minLength",
  "maxLength",
  "maxItems",
  "minProperties",
  "maxProperties",
  "propertyNames",
  "uniqueItems",
  "default",
  "not",
  "if",
  "then",
  "else",
  "dependentSchemas",
  "oneOf",
  "allOf",
  "prefixItems",
  "contains",
  "unevaluatedProperties",
  "unevaluatedItems",
])

const ANTHROPIC_MAX_OPTIONAL = 10
const SUBSCHEMA_KEYS = ["additionalProperties", "items", "contains", "not", "if", "then", "else"] as const
const SUBSCHEMA_LIST_KEYS = ["anyOf", "oneOf", "allOf", "prefixItems"] as const
const SUBSCHEMA_MAP_KEYS = ["properties", "patternProperties", "dependentSchemas", "$defs", "definitions"] as const
const LOOKAROUND = /\(\?(?:[=!]|<[=!])/

const resolvePointer = (root: JsonSchema, pointer: string): unknown => {
  if (!pointer.startsWith("#/")) return undefined
  return pointer
    .slice(2)
    .split("/")
    .map((segment) => segment.replaceAll("~1", "/").replaceAll("~0", "~"))
    .reduce<unknown>((current, key) => (isRecord(current) ? current[key] : undefined), root)
}

const resolveRoot = (schema: JsonSchema): JsonSchema | undefined => {
  if (typeof schema.$ref !== "string") return schema
  const target = resolvePointer(schema, schema.$ref)
  return isRecord(target) ? target : undefined
}

const isObjectType = (node: Record<string, unknown>) =>
  node.type === "object" || (Array.isArray(node.type) && node.type.includes("object"))

/** Whether `schema` describes a JSON object at its root, as native JSON Schema response formats require. */
export const isObjectSchema = (schema: JsonSchema): boolean => {
  const root = resolveRoot(schema)
  if (root === undefined) return false
  return root.type === "object" && !Array.isArray(root.anyOf) && !Array.isArray(root.oneOf)
}

const isOpenAIStrictNode = (node: unknown, seen: Set<unknown>): boolean => {
  if (!isRecord(node)) return true
  if (seen.has(node)) return true
  seen.add(node)
  for (const key of Object.keys(node)) {
    if (OPENAI_UNSUPPORTED_STRICT.has(key)) return false
  }
  if (typeof node.pattern === "string" && LOOKAROUND.test(node.pattern)) return false
  if (isObjectType(node) || isRecord(node.properties)) {
    if (node.additionalProperties !== false) return false
    if (isRecord(node.properties)) {
      const required = new Set(Array.isArray(node.required) ? node.required : [])
      for (const key of Object.keys(node.properties)) {
        if (!required.has(key)) return false
      }
    }
  }
  for (const key of SUBSCHEMA_KEYS) {
    if (!isOpenAIStrictNode(node[key], seen)) return false
  }
  for (const key of SUBSCHEMA_LIST_KEYS) {
    const list = node[key]
    if (Array.isArray(list) && list.some((item) => !isOpenAIStrictNode(item, seen))) return false
  }
  for (const key of SUBSCHEMA_MAP_KEYS) {
    const map = node[key]
    if (isRecord(map) && Object.values(map).some((item) => !isOpenAIStrictNode(item, seen))) return false
  }
  return true
}

/** Whether `schema` already satisfies OpenAI's `strict: true` JSON Schema rules without rewriting the decoder. */
export const isOpenAIStrictSchema = (schema: JsonSchema): boolean =>
  isObjectSchema(schema) && isOpenAIStrictNode(schema, new Set())

const isOpenObject = (node: Record<string, unknown>): boolean => {
  if (node.additionalProperties === true || isRecord(node.additionalProperties)) return true
  if (isRecord(node.patternProperties) && Object.keys(node.patternProperties).length > 0) return true
  return isObjectType(node) && !isRecord(node.properties) && node.additionalProperties !== false
}

const countAnthropicNode = (
  node: unknown,
  root: JsonSchema,
  stack: Set<string>,
  cache: Map<string, number>,
): number | undefined => {
  if (!isRecord(node)) return 0
  if (typeof node.$ref === "string") {
    if (!node.$ref.startsWith("#/")) return undefined
    if (stack.has(node.$ref)) return undefined
    const cached = cache.get(node.$ref)
    if (cached !== undefined) return cached
    const target = resolvePointer(root, node.$ref)
    if (!isRecord(target)) return undefined
    stack.add(node.$ref)
    const count = countAnthropicNode(target, root, stack, cache)
    stack.delete(node.$ref)
    if (count === undefined) return undefined
    cache.set(node.$ref, count)
    return count
  }
  for (const key of Object.keys(node)) {
    if (ANTHROPIC_UNSUPPORTED.has(key)) return undefined
  }
  if (typeof node.minItems === "number" && node.minItems > 1) return undefined
  if (typeof node.pattern === "string" && LOOKAROUND.test(node.pattern)) return undefined
  if (isOpenObject(node)) return undefined

  let optional = 0
  if (isRecord(node.properties)) {
    const required = new Set(Array.isArray(node.required) ? node.required : [])
    optional += Object.keys(node.properties).filter((key) => !required.has(key)).length
  }
  if (optional > ANTHROPIC_MAX_OPTIONAL) return undefined

  for (const key of SUBSCHEMA_KEYS) {
    const child = countAnthropicNode(node[key], root, stack, cache)
    if (child === undefined) return undefined
    optional += child
    if (optional > ANTHROPIC_MAX_OPTIONAL) return undefined
  }
  for (const key of SUBSCHEMA_LIST_KEYS) {
    const list = node[key]
    if (!Array.isArray(list)) continue
    for (const item of list) {
      const child = countAnthropicNode(item, root, stack, cache)
      if (child === undefined) return undefined
      optional += child
      if (optional > ANTHROPIC_MAX_OPTIONAL) return undefined
    }
  }
  for (const key of ["properties", "patternProperties", "dependentSchemas"] as const) {
    const map = node[key]
    if (!isRecord(map)) continue
    for (const item of Object.values(map)) {
      const child = countAnthropicNode(item, root, stack, cache)
      if (child === undefined) return undefined
      optional += child
      if (optional > ANTHROPIC_MAX_OPTIONAL) return undefined
    }
  }
  return optional
}

/**
 * Whether Anthropic's native `output_config.format` can enforce `schema` without rejecting it or dropping keys:
 * object root, no cycles, no open objects, no unsupported constraints, and at most 10 optional properties.
 */
export const supportsAnthropicNativeSchema = (schema: JsonSchema): boolean =>
  isObjectSchema(schema) && countAnthropicNode(schema, schema, new Set(), new Map()) !== undefined

const closeAnthropicNode = (node: unknown): unknown => {
  if (Array.isArray(node)) return node.map(closeAnthropicNode)
  if (!isRecord(node)) return node
  const entries = Object.entries(node).flatMap(([key, value]) => {
    if (key === "$schema") return []
    if (key === "properties" || key === "$defs" || key === "definitions") {
      if (!isRecord(value)) return [[key, value]]
      return [[key, Object.fromEntries(Object.entries(value).map(([k, v]) => [k, closeAnthropicNode(v)]))]]
    }
    if (key === "anyOf" || key === "oneOf" || key === "allOf") {
      return [[key, Array.isArray(value) ? value.map(closeAnthropicNode) : value]]
    }
    if (key === "items") return [[key, closeAnthropicNode(value)]]
    return [[key, value]]
  })
  const closed = Object.fromEntries(entries)
  if ((isObjectType(closed) || isRecord(closed.properties)) && closed.additionalProperties === undefined) {
    return { ...closed, additionalProperties: false }
  }
  return closed
}

/** Returns a copy of `schema` with `additionalProperties: false` on closed objects and `$schema` stripped. */
export const prepareAnthropicSchema = (schema: JsonSchema): JsonSchema => closeAnthropicNode(schema) as JsonSchema

export * as StructuredOutput from "./structured-output.js"