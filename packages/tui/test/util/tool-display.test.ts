import { describe, expect, test } from "bun:test"
import { stringWidth } from "../../src/util/string-width"
import {
  canonicalToolName,
  finiteNumber,
  fitExecuteCallSummary,
  primitiveInputSummary,
  toolDisplayMetadata,
  webSearchProviderLabel,
} from "../../src/util/tool-display"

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

test("fitExecuteCallSummary prioritizes HTTP(S) hostnames within cell width", () => {
  const host = "https://raw.githubusercontent.com"
  const raw = `${host}/opencode-ai/opencode/v1.0.0/code/lib/cli/src/generate.ts`
  const auth = "https://very-long-username:very-long-password@example.com/v1/items/report.json"
  const wide = "https://例え.jp/ディレクトリ/サブ/ファイル.txt"
  const body = "x".repeat(40)
  const cases: ReadonlyArray<[Record<string, unknown>, number, string, string?]> = [
    [{ method: "GET", url: raw }, 120, `fetch [method=GET, url=${raw}]`],
    [{ method: "GET", url: raw }, 71, `fetch [method=GET, url=${host}/…/generate.ts]`],
    [{ method: "GET", url: raw }, 59, `fetch [method=GET, url=${host}/…]`],
    [{ method: "GET", url: raw }, 45, "fetch [method=GET, url=https://raw.githubus…]"],
    [{ command: `echo ${body}` }, 30, `sh [command=echo ${body}]`, "sh"],
    [{ url: "ftp://files.example.com/a/b/c.tgz" }, 30, "dl [url=ftp://files.example.com/a/b/c.tgz]", "dl"],
    [{ url: "https:///a/b/c/d/e/f/g/h/i/j" }, 25, "fetch [url=https:///a/b/c/d/e/f/g/h/i/j]"],
    [{ method: "GET", url: raw }, Number.NaN, `fetch [method=GET, url=${raw}]`],
    [{ url: auth }, 100, `fetch [url=${auth}]`],
    [{ url: auth }, 48, "fetch [url=https://…@example.com/…/report.json]"],
    [{ url: "http://[::1]:8080/api/v1/nodes/status" }, 42, "fetch [url=http://[::1]:8080/…/status]"],
    [{ url: `  ${raw}  ` }, 60, `fetch [url=${host}/…/generate.ts]`],
    [{ url: "https://example.com/r?next=https://o.co/a/b" }, 36, "fetch [url=https://example.com/r?n…]"],
    [{ url: "https://docs.example.com/en/latest/options/" }, 49, "fetch [url=https://docs.example.com/…/options/]"],
    [{ url: wide }, 42, "fetch [url=https://例え.jp/…/ファイル.txt]"],
    [{ url: wide }, 34, "fetch [url=https://例え.jp/ディ…]"],
    [{ url: "https://example.com/a/b/c/f.ts", body }, 65, `fetch [url=https://example.com/…, body=${"x".repeat(24)}…]`],
    [{ method: "POST", body: body + body, url: raw }, 71, `fetch [method=POST, body=xxx…, url=${host}/…]`],
    [{ from: "https://a.io/a/b/c/d/e/f.ts", to: raw }, 79, `f [from=https://a.io/…, to=${host}/…/generate.ts]`, "f"],
    [{ method: "GET", url: raw }, 15, `fetch [method=GET, url=${host}/…]`],
  ]

  for (const [input, width, expected, tool = "fetch"] of cases) {
    expect(fitExecuteCallSummary({ tool, status: "completed", input }, width)).toBe(expected)
  }
  expect(stringWidth(fitExecuteCallSummary({ tool: "fetch", status: "completed", input: { url: wide } }, 34))).toBe(33)
})
