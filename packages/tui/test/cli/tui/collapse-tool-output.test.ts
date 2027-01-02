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

test("labels character-clipped single-line shell output without counting an earlier line", () => {
  const output = `${"x".repeat(400)}END-OF-LINE`
  const collapsed = collapseShellOutput("cmd", output, 6, 120)

  expect(collapsed.overflow).toBe(true)
  expect(collapsed.output.split("\n")[0]).toBe("(earlier output omitted)")
  expect(collapsed.output).toEndWith("END-OF-LINE")
  expect(collapsed.output).not.toContain("earlier line")
})
