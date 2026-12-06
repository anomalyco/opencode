import { expect, test } from "bun:test"
import { parseClientSlashCommand } from "./client-slash-command"

const options = [
  { id: "btw.ask", trigger: "btw", arguments: true, type: "builtin" as const },
  { id: "custom.btw", trigger: "custom", type: "custom" as const },
  { id: "model.choose", trigger: "model", type: "builtin" as const },
]

test.each([
  { text: "/btw why this approach?", result: { id: "btw.ask", input: "why this approach?" } },
  { text: "/btw\nwhy this approach?", result: { id: "btw.ask", input: "why this approach?" } },
  { text: "/btw", result: { id: "btw.ask", input: "" } },
  { text: "/btwx nope", result: undefined },
  { text: "/custom nope", result: undefined },
  { text: "/model opus", result: undefined },
  { text: "ask /btw later", result: undefined },
])("parses $text as a client argument command", (row) => {
  expect(parseClientSlashCommand(options, row.text)).toEqual(row.result)
})

test("keeps attached quotes and their comments in the order they were attached to /btw", () => {
  const context = [
    { type: "quote", commentID: "a", text: "First line\nSecond line", comment: "  Does this apply here?  " },
    { type: "file", path: "not-for-btw.md" },
    { type: "quote", commentID: "b", text: "Another passage", comment: "  " },
  ] as const

  expect(parseClientSlashCommand(options, "/btw Explain the difference", context)).toEqual({
    id: "btw.ask",
    input:
      "Explain the difference\n\n> First line\n> Second line\n\nQuote comment: Does this apply here?\n\n> Another passage",
  })
  expect(parseClientSlashCommand(options, "/btw", context)).toEqual({ id: "btw.ask", input: "" })
})

test("does not forward composer context to a different built-in command", () => {
  const other = [{ id: "other.command", trigger: "other", arguments: true, type: "builtin" }] as const
  expect(
    parseClientSlashCommand(other, "/other an argument", [{ type: "quote", commentID: "a", text: "Only for /btw" }]),
  ).toEqual({ id: "other.command", input: "an argument" })
})
