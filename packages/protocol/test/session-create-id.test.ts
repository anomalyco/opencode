import { expect, test } from "bun:test"
import { Schema } from "effect"
import { ClientApi } from "../src/client.js"

type PayloadEntry = { readonly schemas: readonly [Schema.Codec<unknown, unknown, never, never>] }
const endpoints = (
  ClientApi.groups as unknown as Record<string, { endpoints: Record<string, { payload: Map<string, PayloadEntry> }> }>
)["server.session"].endpoints
const decodeCreate = Schema.decodeUnknownSync(endpoints["session.create"].payload.get("application/json")!.schemas[0])

test("session.create accepts well-formed client-supplied session IDs", () => {
  for (const id of ["ses_valid01", "ses_A-b_2"]) {
    expect(() => decodeCreate({ id })).not.toThrow()
  }
})

test("session.create rejects session IDs containing whitespace or control characters", () => {
  for (const id of ["ses_A\nses_A", "ses_a ses_a", "ses_a\tses_a", "ses_a\rses_a", "ses_"]) {
    expect(() => decodeCreate({ id })).toThrow()
  }
})
