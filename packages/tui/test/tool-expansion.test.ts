import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { Info, resolve } from "../src/config"
import { defaultToolExpansion, executeCalls } from "../src/util/tool-display"

describe("session.tool_expansion", () => {
  test("defaults to auto, accepts always, rejects invalid values", () => {
    const decode = Schema.decodeUnknownSync(Info)
    expect(resolve(decode({}), { terminalSuspend: false }).session.tool_expansion).toBe("auto")
    expect(
      resolve(decode({ session: { tool_expansion: "auto" } }), { terminalSuspend: false }).session.tool_expansion,
    ).toBe("auto")
    expect(
      resolve(decode({ session: { tool_expansion: "always", verbosity: "low", grouping: "none" } }), {
        terminalSuspend: false,
      }).session,
    ).toMatchObject({ tool_expansion: "always", verbosity: "low", grouping: "none" })
    expect(() => decode({ session: { tool_expansion: "never" } })).toThrow()
  })

  test("explicit collapse overrides always and explicit open overrides auto", () => {
    expect(defaultToolExpansion(undefined, undefined)).toBe(false)
    expect(defaultToolExpansion(undefined, "auto")).toBe(false)
    expect(defaultToolExpansion(undefined, "always")).toBe(true)
    expect(defaultToolExpansion(false, "always")).toBe(false)
    expect(defaultToolExpansion(true, "auto")).toBe(true)
  })

  test("child output survives decoding without breaking historical rows", () => {
    expect(
      executeCalls([
        { tool: "mcp.echo", status: "completed", input: { text: "hi" }, output: "hi" },
        { tool: "mcp.empty", status: "completed", output: "" },
        { tool: "mcp.fail", status: "error", output: "failed", outputTruncated: true },
        { tool: "mcp.old", status: "interrupted" },
        { tool: "mcp.bad", status: "completed", output: { unexpected: true } },
      ]),
    ).toEqual([
      { tool: "mcp.echo", status: "completed", input: { text: "hi" }, output: "hi" },
      { tool: "mcp.empty", status: "completed", input: undefined, output: "" },
      { tool: "mcp.fail", status: "error", input: undefined, output: "failed", outputTruncated: true },
      { tool: "mcp.old", status: "interrupted", input: undefined },
      { tool: "mcp.bad", status: "completed", input: undefined },
    ])
  })
})
