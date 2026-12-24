import { Schema } from "effect"

export const Json = Schema.fromJsonString(Schema.Unknown)
export const decodeJson = Schema.decodeUnknownSync(Json)
export const encodeJson = (value: unknown): string => {
  const encoded = JSON.stringify(value)
  if (encoded === undefined) throw new TypeError(`Cannot serialize ${typeof value} as JSON`)
  return encoded
}
