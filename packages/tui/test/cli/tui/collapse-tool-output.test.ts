import { expect, test } from "bun:test"
import { collapseShellOutput, collapseToolOutput } from "../../../src/util/collapse-tool-output"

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

test("truncates by code point without splitting surrogate pairs", () => {
  const collapsed = collapseToolOutput("😀".repeat(10), 4, 5)
  expect(collapsed).toEqual({ output: "😀😀😀😀…", overflow: true })
})

test("collapses shell output to the command, earlier-line count, and tail", () => {
  const collapsed = collapseShellOutput("$ ls", "1\n2\n3\n4\n5", 4, 100)
  expect(collapsed).toEqual({ input: "$ ls", output: "(4 earlier lines)\n5", overflow: true })
})

test("keeps negative line limits aligned with Array#slice", () => {
  expect(collapseToolOutput("a\nb", -1, 20)).toEqual({ output: "a…", overflow: true })
  expect(collapseToolOutput("a\nb\nc", -1, 20)).toEqual({ output: "a\nb…", overflow: true })
  expect(collapseToolOutput("a\nb", -5, 20)).toEqual({ output: "", overflow: true })
})

test("truncates fractional limits like Array#slice", () => {
  expect(collapseToolOutput("abc", 2, 2.5)).toEqual({ output: "a…", overflow: true })
  expect(collapseToolOutput("a\nb\nc", 2.5, 20)).toEqual({ output: "a\nb…", overflow: true })
})

test("does not repeatedly match a leading newline when scanning the tail", () => {
  const collapsed = collapseShellOutput("", `\n${"a".repeat(30)}`, Infinity, 20)
  expect(collapsed).toEqual({ input: "", output: "(1 earlier line)\naaa", overflow: true })
})

test("treats NaN character limit as overflow", () => {
  expect(collapseToolOutput("a", 1, Number.NaN)).toEqual({ output: "a", overflow: true })
})
