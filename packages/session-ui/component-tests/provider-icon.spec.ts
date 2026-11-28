import { expect, story } from "../../stories/playwright/story"

story("renders a validated custom provider icon and keeps the sprite fallback", async ({ mount }) => {
  const custom = await mount("components-provider-icon--custom-source")
  await expect(custom.locator('[data-component="provider-icon"] image')).toHaveAttribute(
    "href",
    "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PGNpcmNsZSBjeD0iOCIgY3k9IjgiIHI9IjciIGZpbGw9IiNmMDAiLz48L3N2Zz4=",
  )
  await expect(custom.locator('[data-component="provider-icon"] use')).toHaveCount(0)

  const fallback = await mount("components-provider-icon--fallback")
  await expect(fallback.locator('[data-component="provider-icon"] image')).toHaveCount(0)
  await expect(fallback.locator('[data-component="provider-icon"] use')).toHaveAttribute("href", /#synthetic$/)
})
