import type { Locator } from "@playwright/test"
import { expect, test } from "../../lab/playwright/test"

const row = (root: Locator, title: string) => root.locator("[data-sidebar-select-key]", { hasText: title })

const selected = (root: Locator) => root.locator('[data-sidebar-select-key][data-selected="true"]')

test("selects sidebar rows with shift and cmd/ctrl, acts on them in bulk and clears on Escape", async ({ mount, page }) => {
  const root = await mount("app-desktop-project-sidebar--multi-select")
  const bar = root.locator('[data-slot="sidebar-selection-bar"]')

  await expect(row(root, "Restore workspace tabs")).toHaveAttribute("data-active", "true")

  // Shift-click selects the range from the active row: two open tabs, the draft and a recent session.
  await row(root, "Check badge contrast").click({ modifiers: ["Shift"] })
  await expect(selected(root)).toHaveCount(4)
  await expect(bar).toContainText("4 selected")

  // Cmd/Ctrl-click toggles one row out of the selection.
  await row(root, "Sidebar focus order").click({ modifiers: ["ControlOrMeta"] })
  await expect(selected(root)).toHaveCount(3)
  await expect(row(root, "Sidebar focus order")).not.toHaveAttribute("data-selected", "true")

  // A bulk action: close the two selected tabs, which drops the draft from the list.
  const draft = root.getByText("Session", { exact: true })
  await expect(draft).toHaveCount(1)
  await bar.getByRole("button", { name: "More actions" }).click()
  await page.getByRole("menuitem", { name: "Close 2 tabs" }).click()
  await expect(draft).toHaveCount(0)
  await expect(bar).toHaveCount(0)

  // Escape clears a selection.
  await row(root, "Project icons").click({ modifiers: ["ControlOrMeta"] })
  await row(root, "Update examples").click({ modifiers: ["ControlOrMeta"] })
  await expect(selected(root)).toHaveCount(2)
  await page.keyboard.press("Escape")
  await expect(selected(root)).toHaveCount(0)
  await expect(bar).toHaveCount(0)
})
