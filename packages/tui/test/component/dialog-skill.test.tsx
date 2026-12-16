import { expect, test } from "bun:test"
import { DialogSkill } from "../../src/component/dialog-skill"
import { renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"
import { until } from "../fixture/turn"

const longSkill = {
  id: "review",
  name: "review",
  description:
    "Review pull requests\n  for subtle regressions, missing edge cases, and style issues across every affected package in this repository.",
  path: "/tmp/review/SKILL.md",
  content: "",
}
const shortSkill = {
  id: "brief",
  name: "brief",
  description: "Quick summary.",
  path: "/tmp/brief/SKILL.md",
  content: "",
}

async function openSkills(list: (typeof longSkill)[]) {
  const setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    fetch: (url) => (url.pathname === "/api/skill" ? json({ location: { directory }, data: list }) : undefined),
  })
  setup.dialog.replace(() => <DialogSkill onSelect={() => {}} />)
  await until(() => (setup.data.location.skill.list()?.length ?? 0) === list.length)
  await setup.renderOnce()
  return setup
}

test("shows full wrapped detail for a clipped skill description", async () => {
  await using setup = await openSkills([longSkill, shortSkill])
  const frame = setup.captureCharFrame()
  expect(frame).toContain("affected package")
  expect(frame).toContain("in this repository.")
})

test("omits detail when skill descriptions fit on their rows", async () => {
  await using setup = await openSkills([shortSkill])
  expect(setup.captureCharFrame().split(shortSkill.description).length - 1).toBe(1)
})

test("clamps detail inside a small terminal and omits it when no list rows fit", async () => {
  await using setup = await openSkills([longSkill])
  setup.resize(20, 14)
  await setup.renderOnce()
  const compact = setup.captureCharFrame()
  expect(compact).toContain("Skills")
  expect(compact).toContain("review")
  expect(compact).toContain("…")
  expect(compact.split("\n")[13].trim()).toBe("")

  setup.resize(40, 12)
  await setup.renderOnce()
  const tiny = setup.captureCharFrame()
  expect(tiny).toContain("Skills")
  expect(tiny).not.toContain("Review pull requests")
})
