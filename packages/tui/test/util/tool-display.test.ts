import { describe, expect, test } from "bun:test"
import { stringWidth } from "../../src/util/string-width"
import {
  canonicalToolName,
  executeCalls,
  finiteNumber,
  fitExecuteCallSummary,
  mcpProgress,
  primitiveInputSummary,
  toolDisplayMetadata,
  webSearchProviderLabel,
} from "../../src/util/tool-display"

test("formats MCP progress and shows it only on running nested calls", () => {
  expect(mcpProgress({ progress: 0, total: 4, message: "Indexing" })).toEqual({ label: "0/4 Indexing", fraction: 0 })
  expect(mcpProgress({ progress: 2, message: "Indexing" })).toEqual({ label: "2 Indexing" })
  expect(mcpProgress({ progress: 2 })).toEqual({ label: "2" })
  expect(mcpProgress({ progress: 2, total: 0 })).toEqual({ label: "2/0" })
  expect(mcpProgress({ progress: 5, total: 4 })).toEqual({ label: "5/4", fraction: 1 })
  const row = { tool: "mcp.index", metadata: { mcpProgress: { progress: 2, total: 4 } } }
  expect(executeCalls([{ ...row, status: "running" }])[0]?.progress).toEqual({ label: "2/4", fraction: 0.5 })
  for (const status of ["completed", "error", "interrupted"])
    expect(executeCalls([{ ...row, status }])[0]?.progress).toBeUndefined()
})

test("normalizes shared tool primitives", () => {
  expect(["bash", "task", "apply_patch", "plugin_tool"].map(canonicalToolName)).toEqual([
    "shell",
    "subagent",
    "patch",
    "plugin_tool",
  ])
  expect([finiteNumber(-1.5), finiteNumber(Number.NaN), finiteNumber("1")]).toEqual([-1.5, undefined, undefined])
  expect(primitiveInputSummary({ command: "pwd", count: 2, nested: {} })).toBe("[command=pwd, count=2]")
  expect(primitiveInputSummary({ path: "src/a.ts", line: 2 }, ["path"])).toBe("[line=2]")
})

describe("webSearchProviderLabel", () => {
  test("labels known providers", () => {
    expect(webSearchProviderLabel("parallel")).toBe("Web Search via Parallel")
    expect(webSearchProviderLabel("exa")).toBe("Web Search via Exa")
    expect(webSearchProviderLabel("firecrawl")).toBe("Web Search via Firecrawl")
    expect(webSearchProviderLabel("tavily")).toBe("Web Search via Tavily")
    expect(webSearchProviderLabel("opencode")).toBe("Web Search via OpenCode")
  })

  test("labels providers dynamically", () => {
    expect(webSearchProviderLabel("other")).toBe("Web Search via Other")
  })

  for (const [name, provider] of [
    ["undefined", undefined],
    ["null", null],
    ["an object", {}],
    ["an array", []],
    ["a number", 1],
    ["an empty string", ""],
  ] as const) {
    test(`uses the generic label for ${name}`, () => {
      expect(webSearchProviderLabel(provider)).toBe("Web Search")
    })
  }
})

describe("toolDisplayMetadata", () => {
  test("returns tool metadata for non-pending states", () => {
    const metadata = { provider: "parallel", numResults: 3 }

    expect(toolDisplayMetadata({ status: "running", metadata })).toBe(metadata)
    expect(toolDisplayMetadata({ status: "completed", metadata })).toBe(metadata)
    expect(toolDisplayMetadata({ status: "error", metadata })).toBe(metadata)
  })

  test("does not expose pending or malformed metadata", () => {
    expect(toolDisplayMetadata({ status: "streaming", metadata: { provider: "exa" } })).toEqual({})
    expect(toolDisplayMetadata({ status: "completed" })).toEqual({})
    expect(toolDisplayMetadata({ status: "completed", metadata: null })).toEqual({})
    expect(toolDisplayMetadata({ status: "completed", metadata: [] })).toEqual({})
    expect(toolDisplayMetadata(undefined)).toEqual({})
  })
})

describe("fitExecuteCallSummary", () => {
  const host = "https://raw.githubusercontent.com"
  const raw = `${host}/opencode-ai/opencode/v1.0.0/code/lib/cli/src/generate.ts`

  test.each([
    ["fits unchanged", { method: "GET", url: raw }, 120, `fetch [method=GET, url=${raw}]`],
    ["keeps host and final segment", { method: "GET", url: raw }, 71, `fetch [method=GET, url=${host}/…/generate.ts]`],
    ["keeps host when path segment does not fit", { method: "GET", url: raw }, 59, `fetch [method=GET, url=${host}/…]`],
    [
      "leaves non-HTTP schemes unchanged",
      { url: "ftp://files.example.com/a/b/c.tgz" },
      30,
      "fetch [url=ftp://files.example.com/a/b/c.tgz]",
    ],
    [
      "elides userinfo to keep the hostname",
      { url: "https://very-long-username:very-long-password@example.com/v1/items/report.json" },
      48,
      "fetch [url=https://…@example.com/…/report.json]",
    ],
    [
      "truncates competing sibling args before the hostname",
      { method: "POST", body: "x".repeat(80), url: raw },
      71,
      `fetch [method=POST, body=xxx…, url=${host}/…]`,
    ],
  ] as const)("%s", (_name, input, width, expected) => {
    expect(fitExecuteCallSummary({ tool: "fetch", status: "completed", input }, width)).toBe(expected)
  })

  test("respects terminal cell width for wide characters", () => {
    const actual = fitExecuteCallSummary(
      { tool: "fetch", status: "completed", input: { url: "https://例え.jp/ディレクトリ/サブ/ファイル.txt" } },
      34,
    )
    expect(actual).toBe("fetch [url=https://例え.jp/ディ…]")
    expect(stringWidth(actual)).toBeLessThanOrEqual(34)
  })
})
