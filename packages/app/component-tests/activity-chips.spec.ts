import { expect, test } from "../../lab/playwright/test"

test("shows how long each background item has been running, ticking while open", async ({ mount, page }) => {
  // Time moves only when the test advances it, so waiting for fonts cannot add a tick.
  await page.clock.install({ time: new Date("2026-10-19T12:00:00Z") })
  await page.clock.pauseAt(new Date("2026-10-19T12:00:00Z"))
  await mount("session-activity-chips--subagents-and-shells")

  await page.locator('[data-slot="session-activity-chip"]').click()
  const elapsed = page.locator('[data-slot="session-activity-panel"] [data-slot="session-activity-elapsed"]')

  // The page starts its subagents 12 s and 65 s ago, and its shells 62 min and 341 s ago.
  await expect(elapsed).toHaveText(["12s", "1m 05s", "1h 02m", "5m 41s"])
  // A late Inter swap widens the panel; measure after fonts settle.
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const width = await page.locator('[data-slot="session-activity-panel"]').evaluate((node) => node.clientWidth)

  await page.clock.runFor(1_000)
  await expect(elapsed).toHaveText(["13s", "1m 06s", "1h 02m", "5m 42s"])
  expect(await page.locator('[data-slot="session-activity-panel"]').evaluate((node) => node.clientWidth)).toBe(width)
})

test("opens a background shell's output in the menu and returns focus on the way out", async ({ mount, page }) => {
  await mount("session-activity-chips--subagents-and-shells")

  const chip = page.locator('[data-slot="session-activity-chip"]')
  const panel = page.locator('[data-slot="session-activity-panel"]')
  await chip.click()
  await panel.getByRole("menuitem", { name: /bun test --watch/ }).click()

  // The page's shells print `$ <id>` and `Ready.`.
  await expect(panel.locator('[data-slot="session-activity-shell-output"]')).toHaveText(/\$ shl_test\s+Ready\./)
  await expect(panel.locator('[data-slot="session-activity-back"]')).toBeFocused()

  await page.keyboard.press("Enter")
  await expect(panel.getByRole("menuitem", { name: /bun test --watch/ })).toBeFocused()

  await panel.getByRole("menuitem", { name: /bun test --watch/ }).click()
  await expect(panel.locator('[data-slot="session-activity-back"]')).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(panel).toBeHidden()
  await expect(chip).toBeFocused()

  // Closing forgets the shell, so the menu opens on the list again.
  await chip.click()
  await expect(panel).toHaveAttribute("data-view", "list")
})

test("leads each subagent with its provider logo and names the exact model and effort for the whole row", async ({
  mount,
  page,
}) => {
  await mount("session-activity-chips--two-subagents", { args: { stage: "2", subagents: "3", shells: "0" } })

  await page.locator('[data-slot="session-activity-chip"]').click()
  const panel = page.locator('[data-slot="session-activity-panel"]')
  const icons = panel.locator('[data-slot="session-activity-model-icon"]')

  await expect(icons).toHaveCount(3)
  await expect(icons.nth(0)).toHaveAccessibleName("Claude Opus 4.6 high")
  await expect(icons.nth(1)).toHaveAccessibleName("GPT-5.4 xhigh")
  // The default effort is left out.
  await expect(icons.nth(2)).toHaveAccessibleName("DeepSeek R1")

  // A closing tooltip fades out while the next one opens.
  const tooltip = page.locator(
    '[data-component="tooltip-v2"][data-expanded] [data-slot="session-activity-model-tooltip"]',
  )

  const row = panel.getByRole("menuitem").nth(1)

  // Anywhere on the row opens it, not only the logo.
  await row.getByText("Audit the timeline projection").hover()
  await expect(tooltip).toHaveText("GPT-5.4 xhigh")

  // The row's end still swaps the run time for its stop button, which the tooltip leaves uncovered.
  const stop = row.locator('[data-slot="session-activity-stop"]')
  await stop.hover()
  await expect(stop).toBeVisible()
  const box = (await stop.boundingBox())!
  expect(
    await page.evaluate(
      ([x, y]) => document.elementFromPoint(x, y)?.closest('[data-slot="session-activity-stop"]') !== null,
      [box.x + box.width / 2, box.y + box.height / 2],
    ),
  ).toBe(true)

  // A row the keyboard highlights shows its tooltip at once.
  await page.mouse.move(0, 0)
  await expect(tooltip).toHaveCount(0)
  await page.keyboard.press("ArrowDown")
  await expect(panel.getByRole("menuitem").first()).toBeFocused()
  await expect(tooltip).toHaveText("Claude Opus 4.6 high")
  await page.keyboard.press("ArrowDown")
  await expect(tooltip).toHaveText("GPT-5.4 xhigh")
})

test("puts a subagent's model tooltip beside its row, clear of the other rows, and above it in a narrow window", async ({
  mount,
  page,
}) => {
  for (const viewport of [
    { width: 1280, side: "left" },
    { width: 720, side: "right" },
    { width: 420, side: "above" },
  ]) {
    await page.setViewportSize({ width: viewport.width, height: 720 })
    await mount("session-activity-chips--two-subagents", { args: { stage: "2", subagents: "3", shells: "0" } })
    await page.locator('[data-slot="session-activity-chip"]').click()

    const panel = page.locator('[data-slot="session-activity-panel"]')
    const row = panel.getByRole("menuitem").nth(1)
    await row.getByText("Audit the timeline projection").hover()

    const tooltip = page.locator('[data-component="tooltip-v2"][data-expanded]')
    await expect(tooltip).toBeVisible()

    const tip = (await tooltip.boundingBox())!
    const box = (await panel.boundingBox())!
    const line = (await row.boundingBox())!
    const side = tip.x + tip.width <= box.x ? "left" : tip.x >= box.x + box.width ? "right" : "above"

    expect(side, `at ${viewport.width}px`).toBe(viewport.side)

    // Beside the row, it stays within the row's height, so it covers neither neighbour; above it, it clears the row.
    const top = side === "above" ? 0 : line.y
    const bottom = side === "above" ? line.y : line.y + line.height

    expect(tip.y).toBeGreaterThanOrEqual(top)
    expect(tip.y + tip.height).toBeLessThanOrEqual(bottom)
    expect(tip.x).toBeGreaterThanOrEqual(0)
    expect(tip.x + tip.width).toBeLessThanOrEqual(viewport.width)
  }
})

test("scrolling the list under a still pointer leaves no model tooltip behind", async ({ mount, page }) => {
  await mount("session-activity-chips--many-subagents")
  await page.locator('[data-slot="session-activity-chip"]').click()

  const panel = page.locator('[data-slot="session-activity-panel"]')
  const tooltip = page.locator('[data-component="tooltip-v2"][data-expanded]')
  const row = (await panel.getByRole("menuitem").nth(1).boundingBox())!
  const point = { x: row.x + row.width / 2, y: row.y + row.height / 2 }

  await page.mouse.move(point.x - 40, point.y)
  await page.mouse.move(point.x, point.y, { steps: 4 })
  await expect(tooltip).toHaveCount(1)

  // Counts the tooltips on screen each frame, a closing one included, while the rows slide under the pointer.
  await page.evaluate(() => {
    const count = (most: number) => {
      const shown = [...document.querySelectorAll<HTMLElement>('[data-component="tooltip-v2"]')].filter(
        (element) => Number(getComputedStyle(element).opacity) > 0.05,
      )

      document.body.dataset.mostTooltips = String(Math.max(most, shown.length))

      if (!document.body.dataset.stopCounting)
        requestAnimationFrame(() => count(Number(document.body.dataset.mostTooltips)))
    }

    requestAnimationFrame(() => count(0))
  })

  for (const direction of [1, -1, 1]) {
    for (let step = 0; step < 20; step++) await page.mouse.wheel(0, direction * 40)
  }

  // A row that slid under the pointer opens its tooltip only once the pointer moves over it.
  await expect(tooltip).toHaveCount(0)

  const most = await page.evaluate(() => {
    document.body.dataset.stopCounting = "true"

    return Number(document.body.dataset.mostTooltips)
  })

  expect(most).toBe(1)

  await page.mouse.move(point.x + 20, point.y, { steps: 2 })
  await expect(tooltip).toHaveCount(1)
})
