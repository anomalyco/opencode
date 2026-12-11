import { Effect, Schema, type SchemaAST, Stream } from "effect"
import type { NonEmptyReadonlyArray } from "effect/Array"
import type { HttpClientError, HttpClientResponse } from "effect/http"

export interface FastDecodeResult<Event> {
  readonly value: Event
}

export type FastDecoder<Event> = (frame: unknown) => FastDecodeResult<Event> | undefined

const NO_MATCH = Symbol("NO_MATCH")
type Compiled = (value: unknown) => unknown

const nullishTransformations = new WeakSet<object>()
const compiledCache = new WeakMap<object, FastDecoder<unknown> | null>()

/** Marks a `SchemaTransformation` created by `ProviderShared.optionalNullish` (`null` -> omitted). */
export const registerNullishTransformation = (transformation: object): void => {
  nullishTransformations.add(transformation)
}

export const isNonEmpty = <T>(items: ReadonlyArray<T>): items is NonEmptyReadonlyArray<T> => items.length > 0

export const asNonEmpty = <T>(items: ReadonlyArray<T>): NonEmptyReadonlyArray<T> =>
  items as unknown as NonEmptyReadonlyArray<T>

const isPlainObject = (value: unknown): value is Record<string, unknown> => {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false
  const proto = Object.getPrototypeOf(value)
  return proto === Object.prototype || proto === null
}

/**
 * Parse a JSON string expecting a plain JSON object. Returns `undefined` on
 * syntax error or non-object JSON so callers can fall back to Effect Schema.
 */
export const parseJsonObject = (input: unknown): Record<string, unknown> | undefined => {
  if (typeof input !== "string") return undefined
  let parsed: unknown
  try {
    parsed = JSON.parse(input)
  } catch {
    return undefined
  }
  return isPlainObject(parsed) ? parsed : undefined
}

const isJsonTransformation = (transformation: unknown): boolean => {
  if (typeof transformation !== "object" || transformation === null) return false
  const encode = (transformation as { readonly encode?: unknown }).encode
  if (typeof encode !== "object" || encode === null) return false
  for (const sym of Object.getOwnPropertySymbols(encode)) {
    const meta = (encode as Record<symbol, unknown>)[sym]
    if (typeof meta === "object" && meta !== null && (meta as { readonly mediaType?: unknown }).mediaType === "application/json")
      return true
  }
  return false
}

interface AstNode {
  readonly _tag: string
  readonly literal?: unknown
  readonly checks?: ReadonlyArray<unknown>
  readonly encodingChecks?: ReadonlyArray<unknown>
  readonly encoding?: ReadonlyArray<{ readonly to?: AstNode; readonly transformation?: unknown }>
  readonly options?: { readonly mode?: string; readonly onExcessProperty?: string }
  readonly elements?: ReadonlyArray<AstNode>
  readonly rest?: ReadonlyArray<AstNode>
  readonly types?: ReadonlyArray<AstNode>
  readonly propertySignatures?: ReadonlyArray<{ readonly name: PropertyKey; readonly type: AstNode }>
  readonly indexSignatures?: ReadonlyArray<{ readonly parameter: AstNode; readonly type: AstNode }>
  readonly context?: { readonly isOptional?: boolean; readonly defaultValue?: unknown }
}

const findDiscriminatorKey = (members: ReadonlyArray<AstNode>): string | undefined => {
  if (
    !members.every(
      (member) =>
        member._tag === "Objects" &&
        (member.encoding?.length ?? 0) === 0 &&
        (member.checks?.length ?? 0) === 0 &&
        Array.isArray(member.propertySignatures),
    )
  )
    return undefined
  const firstLits = (members[0]!.propertySignatures ?? []).filter(
    (prop) => typeof prop.name === "string" && prop.type._tag === "Literal" && prop.type.context?.isOptional !== true,
  )
  for (const candidate of firstLits) {
    const seen = new Set<unknown>()
    let ok = true
    for (const member of members) {
      const prop = member.propertySignatures?.find((sig) => sig.name === candidate.name)
      if (!prop || prop.type._tag !== "Literal" || prop.type.context?.isOptional === true || seen.has(prop.type.literal)) {
        ok = false
        break
      }
      seen.add(prop.type.literal)
    }
    if (ok) return candidate.name as string
  }
  return undefined
}

const compileAst = (ast: AstNode | undefined, cache: Map<object, Compiled | null>): Compiled | null => {
  if (!ast || typeof ast !== "object") return null
  if (cache.has(ast)) return cache.get(ast)!
  // Break recursive cycles conservatively by bailing out to canonical Schema.
  cache.set(ast, null)
  const compiled = compileAstUncached(ast, cache)
  cache.set(ast, compiled)
  return compiled
}

const compileAstUncached = (ast: AstNode, cache: Map<object, Compiled | null>): Compiled | null => {
  if ((ast.checks?.length ?? 0) > 0 || (ast.encodingChecks?.length ?? 0) > 0) return null
  if (ast.context?.defaultValue !== undefined) return null

  if ((ast.encoding?.length ?? 0) > 0) {
    const link = ast.encoding![0]
    if (ast.encoding!.length === 1 && link?.to?._tag === "String" && isJsonTransformation(link.transformation)) {
      const inner = compileAst({ ...ast, encoding: undefined }, cache)
      if (inner === null) return null
      return (value) => {
        if (typeof value !== "string") return NO_MATCH
        let parsed: unknown
        try {
          parsed = JSON.parse(value)
        } catch {
          return NO_MATCH
        }
        return inner(parsed)
      }
    }
    if (
      ast.encoding!.length === 1 &&
      typeof link?.transformation === "object" &&
      link.transformation !== null &&
      nullishTransformations.has(link.transformation)
    ) {
      const inner = compileAst({ ...ast, encoding: undefined }, cache)
      if (inner === null) return null
      // `optionalNullish` drops explicit `null` keys; bail out on `null` so canonical Schema omits it identically.
      return (value) => (value === null ? NO_MATCH : inner(value))
    }
    return null
  }

  switch (ast._tag) {
    case "Unknown":
    case "Any":
      return (value) => value
    case "String":
      return (value) => (typeof value === "string" ? value : NO_MATCH)
    case "Number":
      return (value) => (typeof value === "number" ? value : NO_MATCH)
    case "Boolean":
      return (value) => (typeof value === "boolean" ? value : NO_MATCH)
    case "Null":
      return (value) => (value === null ? value : NO_MATCH)
    case "Undefined":
      return (value) => (value === undefined ? value : NO_MATCH)
    case "Literal": {
      const literal = ast.literal
      return (value) => (value === literal ? value : NO_MATCH)
    }
    case "Declaration": {
      const guard = Schema.is(Schema.make(ast as unknown as SchemaAST.AST))
      return (value) => (guard(value) ? value : NO_MATCH)
    }
    case "Arrays": {
      if ((ast.elements?.length ?? 0) > 0 || ast.rest?.length !== 1) return null
      const elemFn = compileAst(ast.rest[0], cache)
      if (elemFn === null) return null
      return (value) => {
        if (!Array.isArray(value)) return NO_MATCH
        let copied: unknown[] | undefined
        for (let i = 0; i < value.length; i++) {
          const item = value[i]
          const decoded = elemFn(item)
          if (decoded === NO_MATCH) return NO_MATCH
          if (copied !== undefined) copied[i] = decoded
          else if (decoded !== item) {
            copied = value.slice(0, i)
            copied.push(decoded)
          }
        }
        return copied ?? value
      }
    }
    case "Objects": {
      if (ast.options?.onExcessProperty !== undefined && ast.options.onExcessProperty !== "ignore") return null
      const indices = ast.indexSignatures ?? []
      const hasOpenUnknownRest =
        indices.length === 1 &&
        indices[0]!.parameter._tag === "String" &&
        (indices[0]!.type._tag === "Unknown" || indices[0]!.type._tag === "Any") &&
        (indices[0]!.type.encoding?.length ?? 0) === 0 &&
        (indices[0]!.type.checks?.length ?? 0) === 0
      if (indices.length > 0 && !hasOpenUnknownRest) return null

      const props: Array<{ readonly key: string; readonly optional: boolean; readonly fn: Compiled | null }> = []
      for (const sig of ast.propertySignatures ?? []) {
        if (typeof sig.name !== "string") return null
        const optional = sig.type.context?.isOptional === true
        const fn = compileAst(sig.type, cache)
        // A required uncompilable field cannot be fast-checked; an optional one only bails out when present.
        if (fn === null && !optional) return null
        props.push({ key: sig.name, optional, fn })
      }

      if (hasOpenUnknownRest) {
        return (value) => {
          if (!isPlainObject(value)) return NO_MATCH
          let copied: Record<string, unknown> | undefined
          for (let i = 0; i < props.length; i++) {
            const prop = props[i]!
            if (!(prop.key in value)) {
              if (!prop.optional) return NO_MATCH
              continue
            }
            if (prop.fn === null) return NO_MATCH
            const raw = value[prop.key]
            const decoded = prop.fn(raw)
            if (decoded === NO_MATCH) return NO_MATCH
            if (copied !== undefined) copied[prop.key] = decoded
            else if (decoded !== raw) copied = { ...value, [prop.key]: decoded }
          }
          return copied ?? value
        }
      }

      // Closed `Schema.Struct`: copy only declared present keys so excess properties are stripped identically.
      return (value) => {
        if (!isPlainObject(value)) return NO_MATCH
        const out: Record<string, unknown> = {}
        for (let i = 0; i < props.length; i++) {
          const prop = props[i]!
          if (!(prop.key in value)) {
            if (!prop.optional) return NO_MATCH
            continue
          }
          if (prop.fn === null) return NO_MATCH
          const decoded = prop.fn(value[prop.key])
          if (decoded === NO_MATCH) return NO_MATCH
          out[prop.key] = decoded
        }
        return out
      }
    }
    case "Union": {
      if (ast.options?.mode !== undefined && ast.options.mode !== "anyOf") return null
      const members = ast.types ?? []
      if (members.length === 0) return null
      const compiled: Array<Compiled> = []
      for (let i = 0; i < members.length; i++) {
        const fn = compileAst(members[i], cache)
        // Preserve union member precedence: stop before the first uncompilable member so earlier matches remain exact.
        if (fn === null) break
        compiled.push(fn)
      }
      if (compiled.length === 0) return null

      if (compiled.length >= 3) {
        const discKey = findDiscriminatorKey(members.slice(0, compiled.length))
        if (discKey !== undefined) {
          const table = new Map<unknown, Compiled>()
          for (let i = 0; i < compiled.length; i++) {
            const litProp = members[i]!.propertySignatures!.find((prop) => prop.name === discKey)!
            table.set(litProp.type.literal, compiled[i]!)
          }
          return (value) => {
            if (!isPlainObject(value)) return NO_MATCH
            const fn = table.get(value[discKey])
            if (fn === undefined) return NO_MATCH
            return fn(value)
          }
        }
      }

      return (value) => {
        for (let i = 0; i < compiled.length; i++) {
          const result = compiled[i]!(value)
          if (result !== NO_MATCH) return result
        }
        return NO_MATCH
      }
    }
    default:
      return null
  }
}

/**
 * Compile a synchronous fast-path decoder directly from an Effect Schema's AST.
 *
 * The Effect Schema remains the single source of truth: any AST node with
 * checks, custom encodings, or validation failures returns `undefined` so the
 * caller falls back to the canonical Effect Schema decoder.
 */
export const compileSchemaFast = <Event, Frame>(
  schema: Schema.Codec<Event, Frame>,
): FastDecoder<Event> | undefined => {
  const ast = schema.ast as unknown as AstNode
  if (compiledCache.has(ast)) return (compiledCache.get(ast) ?? undefined) as FastDecoder<Event> | undefined
  const fn = compileAst(ast, new Map())
  if (fn === null) {
    compiledCache.set(ast, null)
    return undefined
  }
  const decoder: FastDecoder<unknown> = (frame) => {
    const result = fn(frame)
    return result === NO_MATCH ? undefined : { value: result }
  }
  compiledCache.set(ast, decoder)
  return decoder as FastDecoder<Event>
}

const timedStreams = new WeakMap<
  HttpClientResponse.HttpClientResponse,
  Stream.Stream<Uint8Array, HttpClientError.HttpClientError>
>()

export const registerTimedStream = (
  response: HttpClientResponse.HttpClientResponse,
  stream: Stream.Stream<Uint8Array, HttpClientError.HttpClientError>,
): void => {
  timedStreams.set(response, stream)
}

export const lookupTimedStream = (
  response: HttpClientResponse.HttpClientResponse,
): Stream.Stream<Uint8Array, HttpClientError.HttpClientError> | undefined => timedStreams.get(response)

export const concatBytes = (chunks: ReadonlyArray<Uint8Array>): Uint8Array => {
  if (chunks.length === 0) return new Uint8Array(0)
  if (chunks.length === 1) return chunks[0]!
  let total = 0
  for (let i = 0; i < chunks.length; i++) total += chunks[i]!.byteLength
  const out = new Uint8Array(total)
  let offset = 0
  for (let i = 0; i < chunks.length; i++) {
    out.set(chunks[i]!, offset)
    offset += chunks[i]!.byteLength
  }
  return out
}

export const rawResponseText = (
  response: HttpClientResponse.HttpClientResponse,
): Effect.Effect<string, HttpClientError.HttpClientError> => {
  const stream = timedStreams.get(response)
  if (stream === undefined) return response.text
  return Stream.runCollect(stream).pipe(Effect.map((chunks) => new TextDecoder().decode(concatBytes(chunks))))
}