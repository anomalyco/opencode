import { expect, test } from "bun:test"
import { CliRenderEvents, InputRenderable } from "@opentui/core"
import { once } from "node:events"
import { DialogSkill } from "../../src/component/dialog-skill"
import { renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"
import { until } from "../fixture/turn"

const longDescription =
  "Review pull requests\n  for subtle regressions, missing edge cases, and style issues across every affected package in this repository."
const shortDescription = "Quick summary."

const skills = [
  { id: "review", name: "review", description: longDescription, path: "/tmp/review/SKILL.md", content: "" },
  { id: "brief", name: "brief", description: shortDescription, path: "/tmp/brief/SKILL.md", content: "" },
]

test("shows wrapped detail only for clipped skill descriptions and bounds tiny terminals", async () => {
  const picked: string[] = []
  await using setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    fetch: (url) => (url.pathname === "/api/skill" ? json({ location: { directory }, data: skills }) : undefined),
  })
  setup.dialog.replace(() => <DialogSkill onSelect={(id) => picked.push(id)} />)
  await until(() => (setup.data.location.skill.list()?.length ?? 0) === skills.length)
  if (!(setup.renderer.currentFocusedRenderable instanceof InputRenderable))
    await once(setup.renderer, CliRenderEvents.FOCUSED_RENDERABLE)
  await setup.renderOnce()

  // Long multi-line description overflows the row and wraps completely in the detail area.
  const wide = setup.captureCharFrame()
  expect(wide).toContain("affected package")
  expect(wide).toContain("in this repository.")

  // Narrow, short terminal where one list row fits clamps the detail cleanly within the dialog height.
  setup.resize(20, 14)
  await setup.renderOnce()
  const compact = setup.captureCharFrame()
  expect(compact).toContain("Skills")
  expect(compact).toContain("review")
  expect(compact).toContain("Review")
  expect(compact).toContain("…")
  expect(compact.split("\n")[13].trim()).toBe("")

  // Tiny terminals suppress the detail area while keeping the picker chrome intact.
  setup.resize(40, 12)
  await setup.renderOnce()
  const shortTerm = setup.captureCharFrame()
  expect(shortTerm).toContain("Skills")
  expect(shortTerm).not.toContain("Review pull requests")
  setup.resize(16, 20)
  await setup.renderOnce()
  const narrowTerm = setup.captureCharFrame()
  expect(narrowTerm).toContain("review")
  expect(narrowTerm).not.toContain("Review")

  // Moving to a short description clears the prior detail and does not duplicate the row text.
  setup.resize(100, 30)
  setup.mockInput.pressArrow("down")
  await setup.renderOnce()
  const onShort = setup.captureCharFrame()
  expect(onShort.split(shortDescription).length - 1).toBe(1)
  expect(onShort).not.toContain("in this repository.")

  // Resizing narrow clips the short description on its row, so it appears below the list instead.
  setup.resize(26, 20)
  await setup.renderOnce()
  const narrow = setup.captureCharFrame().split("\n")
  expect(narrow.find((line) => line.includes("brief"))).not.toContain("summary.")
  expect(narrow.some((line) => line.includes(shortDescription))).toBe(true)

  // Filtering and selecting still work unchanged.
  setup.resize(100, 30)
  await setup.mockInput.typeText("rev")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await setup.renderOnce()
  expect(picked).toEqual(["review"])
  expect(setup.dialog.stack.length).toBe(0)
})
