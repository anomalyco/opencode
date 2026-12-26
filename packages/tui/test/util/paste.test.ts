import { expect, test } from "bun:test"
import { stripPasteSequences } from "../../src/util/paste"

test("keeps text after a C1 control character", () => {
  expect(stripPasteSequences("Файл «Ð\u009fÐ»Ð°Ð½")).toBe("Файл «Ð\u009fÐ»Ð°Ð½")
  expect(stripPasteSequences("a\u0090b\u0098c\u009bd\u009de\u009ef")).toBe("a\u0090b\u0098c\u009bd\u009de\u009ef")
})

test("still strips 7-bit escape sequences", () => {
  expect(stripPasteSequences("\x1b[31mred\x1b[0m \x1b]0;title\x07done")).toBe("red done")
  expect(stripPasteSequences("\x1b[1mÐ\u009f\x1b[0mx")).toBe("Ð\u009fx")
})
