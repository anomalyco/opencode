import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { WorkspaceID } from "../src/workspace-id.js"

describe("WorkspaceID", () => {
  const isWorkspaceID = Schema.is(WorkspaceID)

  test("accepts well-formed wrk_ identifiers", () => {
    expect(isWorkspaceID(WorkspaceID.create())).toBe(true)
    expect(isWorkspaceID("wrk_abc123")).toBe(true)
    expect(isWorkspaceID("wrk_01Test-Upper_Case")).toBe(true)
  })

  test("rejects malformed wrk prefixes that would slip past idle tracking", () => {
    for (const invalid of ["wrk", "wrk_", "wrk_a.b", "wrk_a/b", "wrk_a:b", "wrk a", "local", "gpu"]) {
      expect(isWorkspaceID(invalid)).toBe(false)
      expect(() => Schema.decodeUnknownSync(WorkspaceID)(invalid)).toThrow()
    }
  })
})
