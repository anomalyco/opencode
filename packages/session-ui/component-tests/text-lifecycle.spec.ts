import { expect, sourceURL, test } from "../../lab/playwright/test"

const fixture = sourceURL(new URL("./text-lifecycle.fixture.tsx", import.meta.url))

test("the typewriter shows no cursor without text and clears when its text is cleared", async ({ mount, page }) => {
  await mount("ui-text-shimmer--inactive")

  const controls = await page.evaluateHandle(async (fixture) => {
    const { mountTextLifecycle } = await import(fixture)

    return mountTextLifecycle()
  }, fixture)

  const typewriter = page.getByTestId("text-lifecycle-fixture").locator("p")

  // Before the machine, an empty typewriter showed a blinking cursor forever.
  await expect(typewriter).toHaveText("")

  await controls.evaluate((text) => text.setText("Hello world"))
  await expect(typewriter).toHaveText(/^Hel.*│$/)
  await controls.evaluate((text) => text.setText(""))

  // Before the machine, the partial text and a solid cursor stayed on screen forever.
  await expect(typewriter).toHaveText("")
})

test("a shimmer keeps sweeping while active under reduced motion and stops at once when deactivated", async ({
  mount,
  page,
}) => {
  await mount("ui-text-shimmer--inactive")

  const result = await page.evaluate(async (fixture) => {
    const { mountTextLifecycle } = await import(fixture)
    document.documentElement.setAttribute("data-motion", "reduce")
    const shimmer = mountTextLifecycle()
    const sweep = document.querySelector<HTMLElement>('[data-testid="text-lifecycle-fixture"] [data-slot="text-shimmer-sweep"]')!
    const sweepDisplay = getComputedStyle(sweep).display
    const active = shimmer.run()
    shimmer.setActive(false)

    return { sweepDisplay, active, after: shimmer.run() }
  }, fixture)

  expect(result).toEqual({ sweepDisplay: "block", active: "true", after: "false" })
})

test("spinner and loader stay animated under reduced motion", async ({ mount, page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" })
  await mount("components-spinner--soft-radar")
  await expect(page.locator("html")).toHaveAttribute("data-motion", "reduce")

  const spinnerMask = await page
    .locator('[data-slot="spinner-dots"]')
    .evaluate((el) => getComputedStyle(el, "::before").maskImage)

  expect(spinnerMask).toContain("data:image/png;base64,")

  await mount("ui-loader--basic")
  await expect(page.locator("html")).toHaveAttribute("data-motion", "reduce")
  await expect(page.locator('[data-component="loader-v2"]')).toHaveCSS("animation-name", "loader-v2-spin")
})
