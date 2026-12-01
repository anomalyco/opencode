import { expect, sourceURL, test } from "../../lab/playwright/test"

const toastModule = sourceURL(new URL("../../ui/src/feedback/toast/toast.tsx", import.meta.url))

test.beforeEach(async ({ mount }) => {
  await mount("ui-toast--all-examples")
})

test("keeps toasts hidden behind the stack out of reach of the keyboard", async ({ page }) => {
  await page.evaluate(async (toastModule) => {
    const { showToast } = await import(toastModule)
    const titles = ["First", "Second", "Third", "Fourth"]

    titles.forEach((title) => showToast({ title, persistent: true }))
  }, toastModule)
  await expect(page.locator(".toast-v2-region .toast-v2")).toHaveCount(4)

  const hidden = page.locator('.toast-v2-region .toast-v2[data-visible="false"]')
  await expect(hidden).toHaveCount(1)
  await expect(hidden).toHaveJSProperty("inert", true)
  await expect(hidden).toHaveAttribute("tabindex", "-1")
  await expect(page.locator('.toast-v2-region .toast-v2[data-visible="true"][tabindex="0"]')).toHaveCount(3)
})

test("lets users drag-select multi-line error toast text without swiping it away", async ({ page }) => {
  await page.evaluate(async (toastModule) => {
    const { showToast } = await import(toastModule)

    showToast({
      variant: "error",
      title: "Request failed",
      description:
        "Failed to connect to MCP server at http://127.0.0.1:8765 because the socket closed unexpectedly during handshake",
      persistent: true,
    })
  }, toastModule)

  const toast = page.locator(".toast-v2-region .toast-v2--error")
  const description = toast.locator("[data-description]")

  await expect(toast).toHaveAttribute("data-mounted", "true")
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  // Wait for the slide-in transition to settle before reading layout coordinates.
  await toast.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)))

  const box = await description.boundingBox()

  expect(box).not.toBeNull()
  await page.mouse.move(box!.x + 4, box!.y + 6)
  await page.mouse.down()
  await page.mouse.move(box!.x + box!.width - 4, box!.y + box!.height - 6, { steps: 10 })
  await page.mouse.up()

  await expect(toast).toHaveCount(1)
  await expect(toast).toHaveAttribute("data-swiped", "false")

  const selected = await page.evaluate(() => window.getSelection()?.toString() ?? "")

  expect(selected).toContain("127.0.0.1:8765")
})

test("keeps swipe-to-dismiss working on non-error toasts", async ({ page }) => {
  await page.evaluate(async (toastModule) => {
    const { showToast } = await import(toastModule)

    showToast({
      title: "Saved",
      description: "Your changes are stored",
      persistent: true,
    })
  }, toastModule)

  const toast = page.locator(".toast-v2-region .toast-v2--default")
  const description = toast.locator("[data-description]")

  await expect(toast).toHaveAttribute("data-mounted", "true")
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  await toast.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)))

  const box = await description.boundingBox()

  expect(box).not.toBeNull()
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2)
  await page.mouse.down()
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2 + 80, { steps: 6 })
  await page.mouse.up()

  await expect(toast).toHaveCount(0)
})

test("keeps an auto-closing toast open while text is selected and dismisses once cleared", async ({ page }) => {
  await page.clock.install()

  await page.evaluate(async (toastModule) => {
    const { showToast } = await import(toastModule)

    showToast({
      variant: "error",
      title: "Request failed",
      description: "ECONNREFUSED 127.0.0.1:4096",
      duration: 2000,
    })
  }, toastModule)

  const toast = page.locator(".toast-v2-region .toast-v2--error")
  const description = toast.locator("[data-description]")

  await expect(toast).toHaveAttribute("data-mounted", "true")
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  await toast.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)))

  const box = await description.boundingBox()

  expect(box).not.toBeNull()
  await page.mouse.move(box!.x + 4, box!.y + box!.height / 2)
  await page.mouse.down()
  await page.mouse.move(box!.x + box!.width - 4, box!.y + box!.height / 2, { steps: 5 })
  await page.mouse.up()

  // Moving the pointer away while text stays selected keeps the toast expanded and pauses auto-close past its lifetime.
  await page.mouse.move(10, 10)
  await page.clock.runFor(2500)
  await expect(toast).toHaveCount(1)
  await expect(toast).toHaveAttribute("data-expanded", "true")

  // Clearing the selection replays mouseleave and lets the toast auto-dismiss.
  await page.mouse.click(10, 10)
  await page.clock.runFor(2500)
  await expect(toast).toHaveCount(0)
})

test("copies error toast text, preserves tab order, announces copied, and still dismisses", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"])

  await page.evaluate(async (toastModule) => {
    const { showToast } = await import(toastModule)

    showToast({ title: "Saved", description: "Your changes are stored", persistent: true })
    showToast({
      variant: "error",
      title: "Request failed",
      description: "ECONNREFUSED 127.0.0.1:4096",
      persistent: true,
    })
  }, toastModule)

  const errorToast = page.locator(".toast-v2-region .toast-v2--error")
  const defaultToast = page.locator(".toast-v2-region .toast-v2--default")
  const copyButton = errorToast.locator('[data-slot="toast-v2-copy-button"]')
  const closeButton = errorToast.locator("[data-close-button]")

  await expect(copyButton).toBeVisible()
  await expect(copyButton).toHaveAttribute("aria-label", "Copy error message")
  await expect(defaultToast.locator('[data-slot="toast-v2-copy-button"]')).toHaveCount(0)

  // Keyboard tab order matches visual order: copy comes before dismiss.
  await errorToast.focus()
  await page.keyboard.press("Tab")
  await expect(copyButton).toBeFocused()
  await page.keyboard.press("Tab")
  await expect(closeButton).toBeFocused()

  await copyButton.click()

  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("Request failed\nECONNREFUSED 127.0.0.1:4096")
  await expect(copyButton).toHaveAttribute("aria-label", "Copied")
  await expect(errorToast.getByRole("status")).toHaveText("Copied")
  await expect(page.getByRole("tooltip", { name: "Copied" })).toBeVisible()
  await expect(errorToast).toHaveCount(1)

  await closeButton.click()
  await expect(errorToast).toHaveCount(0)
})
