import { describe, expect, test } from "bun:test"
import { MarkdownList } from "./markdown-list.js"

// The cursor sits at the end of the text unless the case marks it with a "|".
function newline(input: string) {
  const cursor = input.includes("|") ? input.indexOf("|") : input.length

  return MarkdownList.newline(input.replace("|", ""), cursor)
}

describe("MarkdownList.newline", () => {
  test.each([
    ["1. first", "2. "],
    ["9) ninth", "10) "],
    ["- item", "- "],
    ["* item", "* "],
    ["+ item", "+ "],
    ["- [ ] todo", "- [ ] "],
    ["- [x] done", "- [ ] "],
    ["  - nested", "  - "],
    ["\t3. tabbed", "\t4. "],
    ["1.  two spaces", "2.  "],
    ["intro\n1. first\n2. second", "3. "],
  ])("continues %j with %j", (input, marker) => {
    expect(newline(input)).toEqual({ type: "continue", marker })
  })

  test("continues from the middle of an item", () => {
    expect(newline("1. split| here")).toEqual({ type: "continue", marker: "2. " })
  })

  test.each([
    ["1. first\n2. ", 3],
    ["- a\n- ", 2],
    ["- a\n  - ", 4],
    ["- [ ] a\n- [ ] ", 6],
    ["1. a\n2.", 2],
  ])("ends the list on the empty item in %j", (input, length) => {
    expect(newline(input)).toEqual({ type: "end", length })
  })

  test.each([
    "plain text",
    "",
    "1.5 is a number",
    "-not a bullet",
    "---",
    "1. |text after the marker",
    "```\n1. inside a fence",
    "~~~ts\n- inside a fence",
  ])("leaves %j alone", (input) => {
    expect(newline(input)).toBeUndefined()
  })

  test("continues after a closed fence", () => {
    expect(newline("```\ncode\n```\n1. after")).toEqual({ type: "continue", marker: "2. " })
  })

  test("reads only the cursor's line", () => {
    expect(newline("1. first|\nplain")).toEqual({ type: "continue", marker: "2. " })
    expect(newline("plain|\n1. first")).toBeUndefined()
  })
})
