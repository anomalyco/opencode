import { Schema } from "effect"

export const Json = Schema.fromJsonString(Schema.Unknown)
export const decodeJson = Schema.decodeUnknownSync(Json)

/**
 * Serializes with `JSON.stringify` directly so its own errors (BigInt, cyclic structures, a throwing `toJSON`)
 * propagate unchanged instead of being masked by a generic `SchemaError`.
 */
export const encodeJson = (value: unknown) => {
  const text = JSON.stringify(value)
  if (text === undefined) throw new TypeError(`Expected a JSON-serializable value, got ${typeof value}`)
  return text
}
