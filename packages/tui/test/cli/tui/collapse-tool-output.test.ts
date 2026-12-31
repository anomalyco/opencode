import { expect, test } from "bun:test"
import {
  collapseShellOutput,
  collapseToolOutput,
  createShellOutputCollapser,
  createToolOutputCollapser,
} from "../../../src/util/collapse-tool-output"

test("limits command input and output to the same line budget", () => {
  const command = Array.from({ length: 8 }, (_, index) => `command ${index + 1}`).join("\n")
  const output = Array.from({ length: 4 }, (_, index) => `output ${index + 1}`).join("\n")
  const collapsed = collapseToolOutput(`$ ${command}\n\n${output}`, 10, 1_000)

  expect(collapsed.overflow).toBe(true)
  expect(collapsed.output.split("\n")).toHaveLength(10)
  expect(collapsed.output).toContain("$ command 1")
  expect(collapsed.output).toContain("command 8\n\noutput 1…")
  expect(collapsed.output).not.toContain("output 2")
})

test("keeps empty input and exact line and character boundaries", () => {
  expect(collapseToolOutput("", 4, 20)).toEqual({ output: "", overflow: false })
  expect(collapseToolOutput("a\nb\nc\nd", 4, 1_000)).toEqual({ output: "a\nb\nc\nd", overflow: false })
  expect(collapseToolOutput("a\nb\nc\nd\ne", 4, 1_000)).toEqual({ output: "a\nb\nc\nd…", overflow: true })
  expect(collapseToolOutput("a\nb\n", 2, 1_000)).toEqual({ output: "a\nb…", overflow: true })
  expect(collapseToolOutput("a\nb\n", 3, 1_000)).toEqual({ output: "a\nb\n", overflow: false })
  expect(collapseToolOutput("\n\n", 2, 1_000)).toEqual({ output: "\n…", overflow: true })
  expect(collapseToolOutput("😀😀", 1, 2)).toEqual({ output: "😀😀", overflow: false })
  expect(collapseToolOutput("😀😀", 1, 1)).toEqual({ output: "…", overflow: true })
  expect(collapseToolOutput("a😀b", 1, 2)).toEqual({ output: "a…", overflow: true })
  expect(collapseToolOutput("a😀b", 1, 3)).toEqual({ output: "a😀b", overflow: false })
})

test("preserves CRLF and truncates only displayed content", () => {
  expect(collapseToolOutput("a\r\nb\r\nc\r\nd\r\ne", 4, 1_000)).toEqual({
    output: "a\r\nb\r\nc\r\nd\r…",
    overflow: true,
  })
  const long = "x".repeat(5_000_000)
  expect(collapseToolOutput(long, 10, 40)).toEqual({ output: `${"x".repeat(39)}…`, overflow: true })
})

test("matches the original behavior for non-standard budgets", () => {
  expect(collapseToolOutput("abc", 1, -1)).toEqual({ output: "…", overflow: true })
  expect(collapseToolOutput("abc", 0, 10)).toEqual({ output: "", overflow: true })
  expect(collapseToolOutput("abc", 0.5, 10)).toEqual({ output: "", overflow: true })
  expect(collapseToolOutput("abc", 1, Number.NaN)).toEqual({ output: "abc", overflow: true })
  expect(collapseToolOutput("", 10, Number.NaN)).toEqual({ output: "", overflow: true })
})

test("tail-collapses shell output while keeping a bounded preview", () => {
  const output = Array.from({ length: 20 }, (_, index) => `line ${index + 1}`).join("\n")
  const collapsed = collapseShellOutput("$ echo", output, 4, 200)
  expect(collapsed.input).toBe("$ echo")
  expect(collapsed.overflow).toBe(true)
  expect(collapsed.output).toBe("(19 earlier lines)\nline 20")
  expect(collapseShellOutput("$ echo", "", 10, 100)).toEqual({
    input: "$ echo",
    output: "",
    overflow: false,
  })
})

test("streaming tool collapse matches one-shot output across chunk boundaries", () => {
  const chunks = ["", "😀", "a\r", "\nx", "x", "x", "x".repeat(120), "\n", "e", "nd", "ignored"]
  const collapser = createToolOutputCollapser(4, 50)
  let accumulated = ""
  let overflow: ReturnType<typeof collapseToolOutput> | undefined
  for (const chunk of chunks) {
    accumulated += chunk
    const result = collapser.append(chunk)
    expect(result).toEqual(collapseToolOutput(accumulated, 4, 50))
    if (result.overflow && overflow) expect(result).toEqual(overflow)
    if (result.overflow) overflow = result
  }
  expect(collapser.append("more")).toEqual(overflow!)
})

test("streaming splits surrogate pairs and survives buffer resets", () => {
  const high = "\ud83d"
  const low = "\ude00"
  const collapser = createToolOutputCollapser(2, 3)
  expect(collapser.append(`${high}`)).toEqual(collapseToolOutput(high, 2, 3))
  expect(collapser.append(`${low}x`)).toEqual(collapseToolOutput(`${high}${low}x`, 2, 3))
  expect(collapser.append("y")).toEqual(collapseToolOutput(`${high}${low}xy`, 2, 3))
})

test("streaming shell collapse matches one-shot for command and output chunks", () => {
  const output = Array.from({ length: 30 }, (_, index) => `out ${index + 1}`).join("\n")
  const collapser = createShellOutputCollapser("$ echo", 5, 120)
  let accumulated = ""
  let index = 0
  while (index < output.length) {
    const size = (index % 7) + 1
    const chunk = output.slice(index, index + size)
    accumulated += chunk
    const result = collapser.append(chunk)
    expect(result).toEqual(collapseShellOutput("$ echo", accumulated, 5, 120))
    index += size
  }
  expect(collapser.append("ignored")).toEqual(collapseShellOutput("$ echo", `${output}ignored`, 5, 120))
})

test("streaming shell collapse with empty output and long commands stays in sync", () => {
  const input = `$ ${"a".repeat(300)}`
  const collapser = createShellOutputCollapser(input, 4, 80)
  expect(collapser.append("")).toEqual(collapseShellOutput(input, "", 4, 80))
  const result = collapser.append("first\nsecond\nthird\nfourth\nfifth\nsixth")
  expect(result).toEqual(collapseShellOutput(input, "first\nsecond\nthird\nfourth\nfifth\nsixth", 4, 80))
  expect(result.output).toContain("earlier line")
})
