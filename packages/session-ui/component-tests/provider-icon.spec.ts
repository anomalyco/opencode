import { expect, story } from "../../stories/playwright/story"

story("renders a validated custom provider icon and keeps the sprite fallback", async ({ mount }) => {
  const custom = await mount("components-provider-icon--custom-source")
  await expect(custom.locator('[data-component="provider-icon"] image')).toHaveAttribute(
    "href",
    /^data:image\/svg\+xml;base64,/,
  )
  await expect(custom.locator('[data-component="provider-icon"] use')).toHaveCount(0)

  const fallback = await mount("components-provider-icon--fallback")
  await expect(fallback.locator('[data-component="provider-icon"] image')).toHaveCount(0)
  await expect(fallback.locator('[data-component="provider-icon"] use')).toHaveAttribute("href", /#synthetic$/)
})
