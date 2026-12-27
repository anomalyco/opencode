import { JsonPointer, Schema } from "effect"
import type { Tool, JsonSchema, SchemaType } from "./tool.js"

const isEffectSchema = (schema: SchemaType): schema is Schema.Decoder<unknown> & Schema.Top => Schema.isSchema(schema)

const renderLiteral = (value: unknown): string => JSON.stringify(value) ?? "unknown"

export const identifierSegment = /^[A-Za-z_$][A-Za-z0-9_$]*$/

const renderKey = (name: string): string => (identifierSegment.test(name) ? name : JSON.stringify(name))

const definitionName = (ref: string): string | undefined => {
  const tokens = JsonPointer.parseUriFragment(ref)
  return tokens?.length === 2 && (tokens[0] === "$defs" || tokens[0] === "definitions") ? tokens[1] : undefined
}

// Effect encodes an unchecked `number` as `number | "Infinity" | "-Infinity" | "NaN"`, and older generators emit one
// singleton enum per value. Rendering them as plain `number` only narrows what the model is told to send.
const effectNumberSentinel = (schema: JsonSchema) =>
  schema.type === "string" &&
  Array.isArray(schema.enum) &&
  schema.enum.length > 0 &&
  schema.enum.every((value) => value === "NaN" || value === "Infinity" || value === "-Infinity")

// Effect emits `{ not: { type: "null" } }` only for a struct with no properties or index signatures. With nothing but
// annotations beside it, it is TypeScript's `{}`. Mirrors `emptyInputJsonSchema` in `@opencode/ai`, which this
// standalone package cannot import.
const annotationKeywords = new Set(["title", "description", "default", "examples", "readOnly", "writeOnly"])
const isEffectEmptyStruct = (schema: JsonSchema) =>
  schema.not?.type === "null" &&
  Object.keys(schema.not).length === 1 &&
  Object.keys(schema).every((key) => key === "not" || annotationKeywords.has(key))

const intersection = (members: ReadonlyArray<string>): string => {
  const concrete = members.filter((member) => member !== "unknown")
  if (concrete.length === 0) return "unknown"
  if (concrete.length === 1) return concrete[0]
  return concrete.map((member) => (member.includes(" | ") ? `(${member})` : member)).join(" & ")
}

const MAX_RENDER_DEPTH = 8

type RenderContext = {
  readonly definitions: Readonly<Record<string, JsonSchema>>
  readonly pretty: boolean
}

const scopedDefinitions = (schema: JsonSchema, inherited: RenderContext["definitions"]) =>
  schema.definitions === undefined && schema.$defs === undefined
    ? inherited
    : { ...inherited, ...schema.definitions, ...schema.$defs }

const hasUnresolvedRef = (schema: JsonSchema, definitions: Readonly<Record<string, JsonSchema>>): boolean => {
  // A node that resolved without reaching a node already on its path reaches no cycle, so it resolves on every path.
  const clean = new Set<JsonSchema>()
  let cycles = 0
  const visit = (schema: JsonSchema, seen: ReadonlySet<string>, visited: ReadonlySet<JsonSchema>): boolean => {
    if (visited.has(schema)) {
      cycles++
      return false
    }
    if (clean.has(schema)) return false
    const before = cycles
    const nextVisited = new Set([...visited, schema])
    if (schema.$ref !== undefined) {
      const name = definitionName(schema.$ref)
      if (name === undefined || definitions[name] === undefined || seen.has(name)) return true
      if (visit(definitions[name], new Set([...seen, name]), nextVisited)) return true
    }
    const unresolved = [
      ...(schema.anyOf ?? []),
      ...(schema.oneOf ?? []),
      ...(schema.allOf ?? []),
      ...Object.values(schema.properties ?? {}),
      ...(schema.items === undefined ? [] : [schema.items]),
      ...(typeof schema.additionalProperties === "object" ? [schema.additionalProperties] : []),
    ].some((item) => visit(item, seen, nextVisited))
    if (!unresolved && cycles === before) clean.add(schema)
    return unresolved
  }
  return visit(schema, new Set(), new Set())
}

const docTags = (schema: JsonSchema): Array<string> => {
  const tags: Array<string> = []
  if (schema.deprecated === true) tags.push("@deprecated")
  if (schema.default !== undefined) {
    try {
      const rendered = JSON.stringify(schema.default)
      if (rendered !== undefined) tags.push(`@default ${rendered}`)
    } catch {}
  }
  if (typeof schema.format === "string") tags.push(`@format ${schema.format}`)
  if (schema.type === "integer") tags.push("@integer")
  const integer = schema.type === "integer"
  if (typeof schema.minimum === "number" && !(integer && schema.minimum === Number.MIN_SAFE_INTEGER))
    tags.push(`@minimum ${schema.minimum}`)
  if (typeof schema.maximum === "number" && !(integer && schema.maximum === Number.MAX_SAFE_INTEGER))
    tags.push(`@maximum ${schema.maximum}`)
  if (typeof schema.exclusiveMinimum === "number") tags.push(`@exclusiveMinimum ${schema.exclusiveMinimum}`)
  if (typeof schema.exclusiveMaximum === "number") tags.push(`@exclusiveMaximum ${schema.exclusiveMaximum}`)
  if (typeof schema.multipleOf === "number") tags.push(`@multipleOf ${schema.multipleOf}`)
  if (typeof schema.minLength === "number") tags.push(`@minLength ${schema.minLength}`)
  if (typeof schema.maxLength === "number") tags.push(`@maxLength ${schema.maxLength}`)
  if (typeof schema.pattern === "string") tags.push(`@pattern ${schema.pattern}`)
  if (typeof schema.minItems === "number") tags.push(`@minItems ${schema.minItems}`)
  if (typeof schema.maxItems === "number") tags.push(`@maxItems ${schema.maxItems}`)
  if (schema.uniqueItems === true) tags.push("@uniqueItems true")
  return tags
}

const docLines = (schema: JsonSchema, width: number, tags = docTags(schema)): Array<string> => {
  const summary = tags.join(" ")
  const lines = (schema.description ?? "").split("\n").map((line) => line.replace(/\s+$/, ""))
  while (lines.length > 0 && lines[0]!.trim() === "") lines.shift()
  while (lines.length > 0 && lines[lines.length - 1]!.trim() === "") lines.pop()
  const inline = lines.length === 1 ? `${lines[0]}${lines[0].endsWith(".") ? "" : "."} ${summary}` : summary
  return summary && lines.length === 1 && !summary.includes("\n") && width + inline.length + 7 <= 120
    ? [inline]
    : [...lines, ...(summary ? summary.split("\n") : [])]
}

// Generators such as Effect and Pydantic describe a nullable field on its one non-null `anyOf`/`oneOf` member, not on
// the field itself. Document that member's metadata, letting the field's own annotations take precedence.
const documented = (schema: JsonSchema): JsonSchema => {
  const members = (schema.anyOf ?? schema.oneOf ?? []).filter(
    (item) => item.type !== "null" && !effectNumberSentinel(item),
  )
  if (members.length !== 1) return schema
  return { ...members[0], ...schema, anyOf: undefined, oneOf: undefined }
}

// Neutralize `*\/` so model-provided schema text cannot terminate generated documentation.
const jsdoc = (field: JsonSchema, pad: string, tags?: string[]): string => {
  const schema = documented(field)
  const content = docLines(schema, pad.length, tags)
  const types = typeof schema.type === "string" ? [schema.type] : (schema.type ?? [])

  const append = (label: string, child: JsonSchema) => {
    docLines(child, pad.length + label.length + 2).forEach((line, index) => {
      if (index === 0) {
        content.push(`${label}: ${line}`)
        return
      }
      content.push(line ? `  ${line}` : "")
    })
  }

  // Document only the immediate contents; recursive labels obscure which level a constraint belongs to.
  if (types.includes("array") && schema.items) append("Each item", schema.items)
  if ((types.includes("object") || schema.properties) && typeof schema.additionalProperties === "object") {
    const label = Object.keys(schema.properties ?? {}).length > 0 ? "Each additional value" : "Each value"
    append(label, schema.additionalProperties)
  }

  if (content.length === 0) return ""
  const escaped = content.map((line) => line.replaceAll("*/", "* /"))
  if (escaped.length === 1 && pad.length + escaped[0].length + 7 <= 120) return `${pad}/** ${escaped[0]} */\n`
  const body = escaped.map((line) => `${pad} *${line === "" ? "" : ` ${line}`}`).join("\n")
  return `${pad}/**\n${body}\n${pad} */\n`
}

const renderSchema = (
  schema: JsonSchema,
  ctx: RenderContext,
  depth = 0,
  seen: ReadonlySet<string> = new Set(),
): string => {
  if (depth > MAX_RENDER_DEPTH) return "unknown"
  const definitions = scopedDefinitions(schema, ctx.definitions)
  const nested = definitions === ctx.definitions ? ctx : { ...ctx, definitions }
  if (schema.$ref) {
    const name = definitionName(schema.$ref)
    if (!name || !nested.definitions[name] || seen.has(name)) return "unknown"
    return intersection([
      renderSchema(nested.definitions[name], nested, depth, new Set([...seen, name])),
      renderSchema({ ...schema, $ref: undefined }, nested, depth + 1, seen),
    ])
  }
  if (schema.const !== undefined) return renderLiteral(schema.const)
  // No value matches an empty enum, and an empty union would leave the signature without a type.
  if (schema.enum) return schema.enum.length === 0 ? "never" : schema.enum.map(renderLiteral).join(" | ")
  const listed = schema.anyOf ?? schema.oneOf
  const alternatives = listed?.some((item) => item.type === "number")
    ? listed.filter((item) => !effectNumberSentinel(item))
    : listed
  if (alternatives) {
    if (alternatives.some((item) => item.type === "number") && alternatives.every((item) => item.type === "number"))
      return "number"
    // Older Effect releases emitted this pair for an empty struct, and raw schemas from their generators still can.
    if (
      alternatives.length === 2 &&
      alternatives[0]?.type === "object" &&
      alternatives[0].properties === undefined &&
      alternatives[1]?.type === "array" &&
      alternatives[1].items === undefined
    ) {
      return "{}"
    }
    const members = alternatives.map((item) => renderSchema(item, nested, depth + 1, seen))
    if (members.some((member) => member === "unknown")) return "unknown"
    return intersection([
      members.join(" | "),
      renderSchema({ ...schema, anyOf: undefined, oneOf: undefined }, nested, depth + 1, seen),
    ])
  }
  if (schema.allOf) {
    if (schema.allOf.some((item) => hasUnresolvedRef(item, nested.definitions))) return "unknown"
    const members = schema.allOf.map((item) => renderSchema(item, nested, depth + 1, seen))
    return intersection([renderSchema({ ...schema, allOf: undefined }, nested, depth + 1, seen), ...members])
  }
  if (Array.isArray(schema.type)) {
    return schema.type.map((item) => renderSchema({ ...schema, type: item }, nested, depth + 1, seen)).join(" | ")
  }
  if (schema.type === "string") return "string"
  if (schema.type === "number" || schema.type === "integer") return "number"
  if (schema.type === "boolean") return "boolean"
  if (schema.type === "null") return "null"
  if (schema.type === "array") return `Array<${renderSchema(schema.items ?? {}, nested, depth + 1, seen)}>`
  if (schema.type === "object" || schema.properties) {
    const required = new Set(schema.required ?? [])
    const properties = Object.entries(schema.properties ?? {})
    const additional = schema.additionalProperties
    const indexType =
      additional && typeof additional === "object" ? renderSchema(additional, nested, depth + 1, seen) : undefined
    const field = ([name, value]: readonly [string, JsonSchema]) =>
      `${renderKey(name)}${required.has(name) ? "" : "?"}: ${renderSchema(value, nested, depth + 1, seen)}`

    if (!ctx.pretty) {
      const fields = properties.map(field)
      if (indexType !== undefined) fields.push(`[key: string]: ${indexType}`)
      return fields.length === 0 ? "{}" : `{ ${fields.join("; ")} }`
    }

    if (properties.length === 0 && indexType === undefined) return "{}"
    const pad = "  ".repeat(depth + 1)
    const lines = properties.map((entry) => `${jsdoc(entry[1], pad)}${pad}${field(entry)},`)
    if (indexType !== undefined) lines.push(`${pad}[key: string]: ${indexType},`)
    return `{\n${lines.join("\n")}\n${"  ".repeat(depth)}}`
  }
  if (isEffectEmptyStruct(schema)) return "{}"
  return "unknown"
}

export const toTypeScript = (schema: Schema.Top, decoded = false, pretty = false): string => {
  try {
    const document = Schema.toJsonSchemaDocument(decoded ? Schema.toType(schema) : schema, {
      onExcessProperty: "error",
    }) as {
      readonly schema: JsonSchema
      readonly definitions: Readonly<Record<string, JsonSchema>>
    }
    return renderSchema(document.schema, { definitions: document.definitions, pretty })
  } catch {
    return "unknown"
  }
}

export const jsonSchemaToTypeScript = (schema: JsonSchema, pretty = false): string => {
  try {
    return renderSchema(schema, { definitions: {}, pretty })
  } catch {
    return "unknown"
  }
}

export type InputProperty = {
  readonly name: string
  readonly description: string | undefined
  readonly required: boolean
}

export const inputProperties = <R>(tool: Tool<R>): Array<InputProperty> => {
  try {
    const document = inputDocument(tool)
    if (!document) return []
    return Array.from(document.fields, ([name, parts]) => {
      const description = documented(annotations(parts)).description
      return {
        name,
        description: typeof description === "string" ? description : undefined,
        required: document.required.has(name),
      }
    })
  } catch {
    return []
  }
}

/** A freeform tool whose input is one required string field takes that string directly: `tools.patch(patchText: string)`. */
export const stringParameter = <R>(tool: Tool<R>) => {
  if (!tool.freeform) return undefined
  try {
    const document = inputDocument(tool)
    if (!document || document.unresolved || document.fields.size !== 1 || document.required.size !== 1) return undefined
    const [name] = document.required
    const parts = document.fields.get(name)
    if (!parts) return undefined
    const types = parts.map(({ schema }) => schema.type).filter((type) => type !== undefined)
    if (!types.includes("string")) return undefined
    if (!types.every((type) => type === "string" || (Array.isArray(type) && type.includes("string")))) return undefined
    const label = identifierSegment.test(name) ? name : "input"
    const type = intersection(
      parts.map(({ schema, definitions }) => renderSchema(schema, { definitions, pretty: false })),
    )
    return { name, signature: `(${stringDocs(parts).replace(/\n$/, " ")}${label}: ${type})` }
  } catch {
    return undefined
  }
}

type ScopedSchema = { schema: JsonSchema; definitions: RenderContext["definitions"] }

const annotations = (parts: ScopedSchema[]) =>
  parts.map((part) => part.schema).reduce((base, local) => ({ ...base, ...local }))

const stringDocs = (parts: ScopedSchema[]) => {
  if (parts.length === 1) return jsdoc(parts[0].schema, "")
  const schemas = parts.map(({ schema }) => documented(schema))
  const min = schemas.flatMap((schema) => schema.minLength ?? [])
  const max = schemas.flatMap((schema) => schema.maxLength ?? [])
  const patterns = new Set(schemas.flatMap((schema) => schema.pattern ?? []))
  const field = documented(annotations(parts))
  const tags = docTags({
    ...field,
    minLength: min.length ? Math.max(...min) : undefined,
    maxLength: max.length ? Math.min(...max) : undefined,
    pattern: undefined,
  })
  for (const pattern of patterns) tags.push(`@pattern ${pattern}`)
  return jsdoc(field, "", tags)
}

const inputDocument = <R>(tool: Tool<R>) => {
  const document = isEffectSchema(tool.input)
    ? (Schema.toJsonSchemaDocument(tool.input, { onExcessProperty: "error" }) as {
        readonly schema: JsonSchema
        readonly definitions: Readonly<Record<string, JsonSchema>>
      })
    : { schema: tool.input, definitions: {} }
  const roots = inputSchemas(document.schema, document.definitions)
  if (!roots) return undefined
  const fields = new Map<string, ScopedSchema[]>()
  const required = new Set<string>()
  let unresolved = false
  for (const { schema, definitions } of roots) {
    for (const key of schema.required ?? []) required.add(key)
    for (const [name, value] of Object.entries(schema.properties ?? {})) {
      const parts = inputSchemas(value, definitions)
      if (!parts) unresolved = true
      const field = parts ?? [{ schema: value, definitions }]
      const inherited = fields.get(name)
      fields.set(name, inherited ? inherited.concat(field) : field)
    }
  }
  return { fields, required, unresolved }
}

const inputSchemas = (schema: JsonSchema, definitions: RenderContext["definitions"]) => {
  definitions = scopedDefinitions(schema, definitions)
  if (schema.$ref === undefined) return [{ schema, definitions }]
  const parts: ScopedSchema[] = []
  const seen = new Set<JsonSchema>()
  while (schema.$ref !== undefined) {
    const name = definitionName(schema.$ref)
    if (name === undefined || seen.has(schema) || !Object.hasOwn(definitions, name)) return undefined
    seen.add(schema)
    parts.push({ schema: { ...schema, $ref: undefined }, definitions })
    schema = definitions[name]
    definitions = scopedDefinitions(schema, definitions)
  }
  parts.push({ schema, definitions })
  return parts.reverse()
}

export const inputTypeScript = <R>(tool: Tool<R>, pretty = false): string =>
  isEffectSchema(tool.input) ? toTypeScript(tool.input, false, pretty) : jsonSchemaToTypeScript(tool.input, pretty)

// Effect inputs are empty only when their encoded root is Effect's empty-struct marker, which records and checked
// structs never are. Raw JSON Schema inputs keep the `{}` rendering check, which treats `{ type: "object" }` as empty.
export const isEmptyInput = <R>(tool: Tool<R>): boolean =>
  isEffectSchema(tool.input)
    ? isEffectEmptyStruct(
        Schema.toJsonSchemaDocument(tool.input, { referencePolicy: () => undefined }).schema as JsonSchema,
      )
    : inputTypeScript(tool) === "{}"

export const outputTypeScript = <R>(tool: Tool<R>, pretty = false): string =>
  tool.output === undefined
    ? "void"
    : isEffectSchema(tool.output)
      ? toTypeScript(tool.output, true, pretty)
      : jsonSchemaToTypeScript(tool.output, pretty)

export const decodeInput = <R>(tool: Tool<R>, value: unknown): unknown =>
  isEffectSchema(tool.input) ? Schema.decodeUnknownSync(tool.input)(value) : value

export const decodeOutput = <R>(tool: Tool<R>, value: unknown): unknown =>
  tool.output === undefined
    ? undefined
    : isEffectSchema(tool.output)
      ? Schema.decodeUnknownSync(tool.output)(value)
      : value
