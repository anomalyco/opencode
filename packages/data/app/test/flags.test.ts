import { afterEach, describe, expect, test } from "bun:test"
import { enabledDataFlags } from "../src/lib/flags"

const saved = { flags: process.env.DATA_FLAGS, stage: process.env.STAGE }

afterEach(() => {
  if (saved.flags === undefined) delete process.env.DATA_FLAGS
  else process.env.DATA_FLAGS = saved.flags
  if (saved.stage === undefined) delete process.env.STAGE
  else process.env.STAGE = saved.stage
})

describe("data flags", () => {
  test("DATA_FLAGS ignores names that aren't flags", () => {
    delete process.env.STAGE
    process.env.DATA_FLAGS = "unknown,-other"
    expect(enabledDataFlags()).toEqual([])
  })
})
