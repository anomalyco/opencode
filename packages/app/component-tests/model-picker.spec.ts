import type { Locator } from "@playwright/test"
import { expect, test } from "../../lab/playwright/test"

// The list's scroll position, read from its scrolling viewport.
const scrollTop = (list: Locator) =>
  list.evaluate((element) => element.closest<HTMLElement>('[data-slot="search-list-scroll"]')?.scrollTop ?? NaN)

const frames = (list: Locator) =>
  list.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))

test("sizes the variant flyout from its longest label", async ({ mount, page }) => {
  await mount("app-dialog-model-selector--variant-labels")
  const search = page.getByRole("combobox", { name: "Search models" })
  await search.fill("Variant Labels")

  const row = page.getByRole("option", { name: /Variant Labels/ })
  await search.press("ArrowDown")
  await expect(row).toHaveAttribute("aria-selected", "true")

  const flyout = page.locator('[data-slot="model-dialog-flyout"]')
  await expect(flyout).toBeVisible()

  const content = flyout
    .locator('[data-component="menu-v2-item"]')
    .filter({ hasText: "No thinking medium" })
    .locator('[data-slot="menu-v2-item-content"]')

  await expect(content).toHaveCSS("white-space", "nowrap")
  await expect(content).toHaveCSS("overflow", "hidden")
  await expect(content).toHaveCSS("text-overflow", "ellipsis")

  const width = await flyout.evaluate((element) => element.getBoundingClientRect().width)
  expect(width).toBeGreaterThan(160)
  expect(width).toBeLessThanOrEqual(240)
})

test("unfavoriting a model from its flyout keeps the list where it is", async ({ mount, page }) => {
  await mount("app-dialog-model-selector--long-list")
  const list = page.getByRole("dialog").getByRole("listbox")
  // The second favorite, so the pointer has to take the highlight. Its own group is far below the fold.
  const favorite = list.getByRole("group", { name: "Favorites" }).getByRole("option", { name: /Zeta Model 24/ })

  await expect(favorite).toBeVisible()
  expect(await scrollTop(list)).toBe(0)

  await favorite.hover({ position: { x: 24, y: 6 } })
  await favorite.hover({ position: { x: 40, y: 10 } })
  await page.getByRole("menuitem", { name: /Unfavorite/ }).click()

  await expect(list.getByRole("group", { name: "Favorites" }).getByRole("option")).toHaveCount(1)
  // A reveal would run on the next frame.
  await frames(list)
  expect(await scrollTop(list)).toBe(0)
})

test("unfavoriting from the keyboard follows the model to its group", async ({ mount, page }) => {
  await mount("app-dialog-model-selector--long-list")
  const list = page.getByRole("dialog").getByRole("listbox")
  const search = page.getByRole("combobox", { name: "Search models" })

  await expect(list.getByRole("group", { name: "Favorites" }).getByRole("option")).toHaveCount(2)
  await search.press("ArrowDown")
  await expect(list.getByRole("option", { name: /Zeta Model 24/, selected: true })).toBeVisible()
  await search.press("ControlOrMeta+f")

  await expect(list.getByRole("group", { name: "Favorites" }).getByRole("option")).toHaveCount(1)
  await expect(
    list.getByRole("group", { name: "Zeta" }).getByRole("option", { name: /Zeta Model 24/ }),
  ).toBeInViewport()
  expect(await scrollTop(list)).toBeGreaterThan(0)
})
