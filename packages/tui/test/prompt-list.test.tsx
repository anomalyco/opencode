import { expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"

test("the newline key continues and ends a Markdown list in the prompt", async () => {
  // Other app tests can leave a home draft in the process-wide stash.
  takeDraft(undefined)
  await using setup = await createAppFixture()
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  const text = () => setup.renderer.currentFocusedEditor?.plainText

  await setup.mockInput.typeText("1. first")
  await setup.waitFor(() => text() === "1. first")
  setup.mockInput.pressEnter({ shift: true })
  await setup.waitFor(() => text() === "1. first\n2. ")

  await setup.mockInput.typeText("second")
  setup.mockInput.pressEnter({ shift: true })
  await setup.waitFor(() => text() === "1. first\n2. second\n3. ")

  // A newline on the empty item removes its marker and ends the list.
  setup.mockInput.pressEnter({ shift: true })
  await setup.waitFor(() => text() === "1. first\n2. second\n")

  // Off a list item, the key falls through to a plain newline.
  await setup.mockInput.typeText("plain")
  setup.mockInput.pressEnter({ shift: true })
  await setup.waitFor(() => text() === "1. first\n2. second\nplain\n")
  expect(text()).toBe("1. first\n2. second\nplain\n")
})
