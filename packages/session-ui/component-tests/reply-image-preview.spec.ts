import { expect, test } from "../../lab/playwright/test"

test("steps through one agent reply's images with the arrow keys", async ({ mount, page }) => {
  await page.setViewportSize({ width: 1280, height: 860 })
  const root = await mount("current-session-timeline-rows--reply-images")
  const preview = page.locator('[data-component="image-preview"]')
  const image = preview.locator('[data-slot="image-preview-image"]')
  // The open preview hides the page from the accessibility tree, so thumbnails are found by their markup.
  const thumbnail = (name: string) => root.locator(`img[alt="${name}"]`)

  await thumbnail("Layout two").click()
  await expect(preview).toHaveAttribute("data-stage", "rest")
  await expect(image).toHaveAttribute("alt", "Layout two")
  await expect(thumbnail("Layout two")).toHaveAttribute("data-image-preview-origin", "")

  // The reply's images span two of its messages; the next turn's image is not one of them.
  await page.keyboard.press("ArrowRight")
  await expect(image).toHaveAttribute("alt", "Layout three")
  await expect(thumbnail("Layout three")).toHaveAttribute("data-image-preview-origin", "")
  await expect(thumbnail("Layout two")).not.toHaveAttribute("data-image-preview-origin", "")
  await page.keyboard.press("ArrowRight")
  await expect(image).toHaveAttribute("alt", "Layout three")

  await page.keyboard.press("ArrowLeft")
  await page.keyboard.press("ArrowLeft")
  await expect(image).toHaveAttribute("alt", "Layout one")
  await page.keyboard.press("ArrowLeft")
  await expect(image).toHaveAttribute("alt", "Layout one")

  // Zoomed in, the arrows leave the image alone.
  await preview.getByRole("button", { name: "Zoom in" }).click()
  await page.keyboard.press("ArrowRight")
  await expect(image).toHaveAttribute("alt", "Layout one")

  await page.keyboard.press("Escape")
  await page.keyboard.press("Escape")
  await expect(preview).toHaveCount(0)
  await expect(thumbnail("Layout one")).not.toHaveAttribute("data-image-preview-origin", "")
})

test("previews a lone image in a reply without stepping", async ({ mount, page }) => {
  await page.setViewportSize({ width: 1280, height: 860 })
  const root = await mount("current-session-timeline-rows--reply-images")
  const preview = page.locator('[data-component="image-preview"]')
  const image = preview.locator('[data-slot="image-preview-image"]')

  await root.getByRole("button", { name: "Old layout", exact: true }).click()
  await expect(preview).toHaveAttribute("data-stage", "rest")
  await page.keyboard.press("ArrowLeft")
  await expect(image).toHaveAttribute("alt", "Old layout")
})
