import { expect, test } from "../../lab/playwright/test"

// A view moved to the side panel keeps running there while the timeline shows a placeholder, and comes back from it.
test("an MCP App view moves to the side panel and back", async ({ mount, page }) => {
  const root = await mount("app-mcp-app-side-panel--move-to-side-panel")
  const timeline = root.locator('[data-slot="lab-timeline"]')
  const side = root.locator("aside")

  await timeline.getByRole("button", { name: "Move to side panel" }).first().click()

  const moved = timeline.locator('[data-slot="mcp-app-moved"]')
  await expect(moved).toHaveText(/weather app is in the side panel/)
  await expect(side.frameLocator('[data-slot="mcp-app-frame"]').locator("#city")).toHaveText("Oslo")
  await expect(timeline.locator('[data-slot="mcp-app-frame"]')).toHaveCount(1)

  await moved.getByRole("button", { name: "Bring back" }).click()

  await expect(moved).toHaveCount(0)
  await expect(side).toHaveCount(0)
  await expect(timeline.locator('[data-slot="mcp-app-frame"]')).toHaveCount(2)
  await expect(page.frameLocator('[data-slot="mcp-app-frame"] >> nth=0').locator("#city")).toHaveText("Oslo")
})
