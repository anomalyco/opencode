import { expect, spyOn, test } from "bun:test"
import { EOL } from "node:os"
import { UI } from "../../src/run/ui"

test("empty separates every block but collapses consecutive blank lines", () => {
  const stderr: string[] = []
  const write = spyOn(process.stderr, "write").mockImplementation((chunk) => {
    stderr.push(String(chunk))
    return true
  })
  try {
    UI.empty()
    UI.println("first")
    UI.empty()
    UI.empty()
    UI.println("second")
    UI.empty()
  } finally {
    write.mockRestore()
  }
  const blank = UI.Style.TEXT_NORMAL + EOL
  expect(stderr).toEqual([blank, "first" + EOL, blank, "second" + EOL, blank])
})
