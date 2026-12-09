import { TextareaRenderable } from "@opentui/core"
import { expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"

test("the cell under the prompt cursor keeps the text colour", async () => {
  takeDraft(undefined)
  await using setup = await createAppFixture({
    config: { animations: false, theme: { name: "github", mode: "light" } },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  await setup.mockInput.typeText("abc")
  await setup.renderOnce()
  const prompt = setup.renderer.currentFocusedEditor
  if (!(prompt instanceof TextareaRenderable)) throw new Error("expected the focused prompt textarea")

  // Terminal IMEs paint the preedit/composition text with the attributes of the cell at the
  // cursor, so that cell must not keep the renderer's default foreground. The captured cursor
  // is one-based; spans are zero-based.
  const { cursor, lines } = setup.captureSpans()
  const cells = lines[cursor[1] - 1]!.spans.flatMap((span) => Array.from({ length: span.width }, () => span))
  expect(cells[cursor[0] - 1]?.fg.equals(prompt.textColor)).toBe(true)
})

test("the prompt keeps a cursor style set on its textarea when the theme changes", async () => {
  // Other app tests can leave a home draft in the process-wide stash.
  takeDraft(undefined)
  await using setup = await createAppFixture({
    config: { animations: false, keybinds: { "theme.switch_mode": "f6" } },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  const prompt = setup.renderer.currentFocusedEditor
  if (!(prompt instanceof TextareaRenderable)) throw new Error("expected the focused prompt textarea")
  const color = prompt.cursorColor

  // A plugin such as a modal editing mode restyles the prompt cursor directly.
  prompt.cursorStyle = { style: "line", blinking: false }
  setup.mockInput.pressKey("F6")
  await setup.renderOnce()
  await Bun.sleep(10)
  await setup.renderOnce()

  expect(prompt.cursorColor).not.toEqual(color)
  expect(prompt.cursorStyle).toMatchObject({ style: "line", blinking: false })
})
